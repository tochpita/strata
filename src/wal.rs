//! The write-ahead log (`-wal` file): a 32-byte header, then frames of (24-byte header, page image).
//! See <https://www.sqlite.org/fileformat2.html#walformat>.
//!
//! A frame is valid when its salts match the header's and the running checksum matches; SQLite uses
//! frames up to the last valid commit frame. Frames past that point are kept too, for forensics:
//! uncommitted ones, and stale ones left over from before the last checkpoint (the WAL is rewritten from
//! the start after a checkpoint, so its tail can hold page images from earlier transactions).

use crate::format::{be32, err, Result};

pub const MAGIC_LE: u32 = 0x377f_0682;
pub const MAGIC_BE: u32 = 0x377f_0683;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameState {
    /// Part of a committed transaction: SQLite sees it.
    Committed,
    /// Valid, but after the last commit frame: a transaction that never committed.
    Uncommitted,
    /// From an earlier generation of the log (before a checkpoint reset it), or failing its checksum.
    Stale,
}
impl FrameState {
    pub fn name(self) -> &'static str {
        match self {
            FrameState::Committed => "committed",
            FrameState::Uncommitted => "uncommitted",
            FrameState::Stale => "stale",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Frame {
    /// 0-based position in the file.
    pub index: usize,
    pub page: u32,
    /// For commit frames, the database size in pages after the commit; 0 otherwise.
    pub commit_size: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub state: FrameState,
    /// For committed frames, which transaction (0-based) it belongs to.
    pub txn: Option<usize>,
    data_offset: usize,
}

#[derive(Debug, Clone)]
pub struct Wal {
    pub bytes: Vec<u8>,
    pub page_size: usize,
    pub big_endian_checksums: bool,
    pub format_version: u32,
    pub checkpoint_seq: u32,
    pub salt1: u32,
    pub salt2: u32,
    pub frames: Vec<Frame>,
    /// Number of committed transactions.
    pub transactions: usize,
    /// Database size in pages after the last commit.
    pub db_size: u32,
}

fn checksum(data: &[u8], big_endian: bool, mut s0: u32, mut s1: u32) -> (u32, u32) {
    for w in data.chunks_exact(8) {
        let (x0, x1) = if big_endian {
            (u32::from_be_bytes([w[0], w[1], w[2], w[3]]), u32::from_be_bytes([w[4], w[5], w[6], w[7]]))
        } else {
            (u32::from_le_bytes([w[0], w[1], w[2], w[3]]), u32::from_le_bytes([w[4], w[5], w[6], w[7]]))
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    (s0, s1)
}

impl Wal {
    pub fn parse(bytes: Vec<u8>, db_page_size: usize) -> Result<Wal> {
        if bytes.len() < 32 {
            return err("The WAL file is too short to have a header.");
        }
        let u = |o: usize| be32(&bytes, o).unwrap_or(0);
        let magic = u(0);
        if magic != MAGIC_LE && magic != MAGIC_BE {
            return err("Not a SQLite WAL file (bad magic number).");
        }
        let big = magic == MAGIC_BE;
        let page_size = u(8) as usize;
        if page_size != db_page_size {
            return err(format!("The WAL's page size ({page_size}) doesn't match the database's ({db_page_size}); is it from another database?"));
        }
        let (salt1, salt2) = (u(16), u(20));
        let (mut s0, mut s1) = checksum(&bytes[0..24], big, 0, 0);
        let header_ok = (s0, s1) == (u(24), u(28));
        let frame_size = 24 + page_size;
        let mut frames = Vec::new();
        let mut chain_ok = header_ok;
        let mut txn = 0usize;
        let mut pending: Vec<usize> = Vec::new();
        let mut last_commit_size = 0u32;
        let mut off = 32;
        while off + frame_size <= bytes.len() {
            let index = frames.len();
            let page = u(off);
            let commit_size = u(off + 4);
            let (f1, f2) = (u(off + 8), u(off + 12));
            let mut state = FrameState::Stale;
            if chain_ok && f1 == salt1 && f2 == salt2 && page != 0 {
                let (a, b) = checksum(&bytes[off..off + 8], big, s0, s1);
                let (a, b) = checksum(&bytes[off + 24..off + frame_size], big, a, b);
                if (a, b) == (u(off + 16), u(off + 20)) {
                    s0 = a;
                    s1 = b;
                    state = FrameState::Uncommitted;
                } else {
                    chain_ok = false;
                }
            } else {
                chain_ok = false;
            }
            frames.push(Frame { index, page, commit_size, salt1: f1, salt2: f2, state, txn: None, data_offset: off + 24 });
            if state == FrameState::Uncommitted {
                pending.push(index);
                if commit_size != 0 {
                    for &i in &pending {
                        frames[i].state = FrameState::Committed;
                        frames[i].txn = Some(txn);
                    }
                    pending.clear();
                    txn += 1;
                    last_commit_size = commit_size;
                }
            }
            off += frame_size;
        }
        Ok(Wal {
            page_size,
            big_endian_checksums: big,
            format_version: u(4),
            checkpoint_seq: u(12),
            salt1,
            salt2,
            frames,
            transactions: txn,
            db_size: last_commit_size,
            bytes,
        })
    }

    pub fn frame_data(&self, f: &Frame) -> Option<&[u8]> {
        self.bytes.get(f.data_offset..f.data_offset + self.page_size)
    }

    /// The database as SQLite would see it: the main file with every committed frame applied.
    pub fn apply(&self, main: &[u8], page_size: usize) -> Vec<u8> {
        let mut out = main.to_vec();
        if self.transactions == 0 {
            return out;
        }
        for f in &self.frames {
            if f.state != FrameState::Committed {
                continue;
            }
            let start = (f.page as usize - 1) * page_size;
            if out.len() < start + page_size {
                out.resize(start + page_size, 0);
            }
            if let Some(d) = self.frame_data(f) {
                out[start..start + page_size].copy_from_slice(d);
            }
        }
        out.resize(self.db_size as usize * page_size, 0);
        out
    }

    pub fn count(&self, state: FrameState) -> usize {
        self.frames.iter().filter(|f| f.state == state).count()
    }
}
