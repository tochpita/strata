//! The SQLite 3 file format, read directly: header, b-tree pages, cells, overflow chains and records.
//! See <https://www.sqlite.org/fileformat2.html>. Every read is bounds-checked: a corrupt file gives an
//! error message, never a panic or a hang.

use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}

/// A value stored in a record.
#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Real(a), Value::Real(b)) => a.to_bits() == b.to_bits(),
            (Value::Text(a), Value::Text(b)) => a == b,
            (Value::Blob(a), Value::Blob(b)) => a == b,
            _ => false,
        }
    }
}
impl Value {
    pub fn as_text(&self) -> Option<&str> {
        if let Value::Text(s) = self { Some(s) } else { None }
    }
    pub fn as_int(&self) -> Option<i64> {
        if let Value::Int(i) = self { Some(*i) } else { None }
    }
}

/// Varint: 1 to 9 bytes, big-endian, 7 bits per byte with the high bit meaning "more"; the 9th byte
/// contributes all 8 bits. Returns the value and the number of bytes, or None past the end of `b`.
pub fn varint(b: &[u8], off: usize) -> Option<(i64, usize)> {
    let mut v: u64 = 0;
    for i in 0..8 {
        let x = *b.get(off + i)?;
        v = (v << 7) | (x & 0x7f) as u64;
        if x & 0x80 == 0 {
            return Some((v as i64, i + 1));
        }
    }
    let x = *b.get(off + 8)?;
    Some((((v << 8) | x as u64) as i64, 9))
}

/// Bytes taken by a value of serial type `t` (t ≥ 0).
pub fn serial_size(t: i64) -> usize {
    if t >= 12 {
        ((t - 12) >> 1) as usize
    } else {
        [0, 1, 2, 3, 4, 6, 8, 8, 0, 0, 0, 0][t.clamp(0, 11) as usize]
    }
}

/// Big-endian two's complement integer of n bytes (n ≤ 8).
pub fn read_int(b: &[u8], off: usize, n: usize) -> i64 {
    let mut v: i64 = 0;
    for i in 0..n {
        v = (v << 8) | b[off + i] as i64;
    }
    if n > 0 && n < 8 {
        let shift = 64 - 8 * n as u32;
        v = (v << shift) >> shift;
    }
    v
}

pub(crate) fn be16(b: &[u8], o: usize) -> Option<usize> {
    Some(((*b.get(o)? as usize) << 8) | *b.get(o + 1)? as usize)
}
pub(crate) fn be32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16le,
    Utf16be,
}
impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16le => "UTF-16le",
            Encoding::Utf16be => "UTF-16be",
        }
    }
    pub fn decode(self, b: &[u8]) -> String {
        match self {
            Encoding::Utf8 => String::from_utf8_lossy(b).into_owned(),
            Encoding::Utf16le | Encoding::Utf16be => {
                let units: Vec<u16> = b
                    .chunks_exact(2)
                    .map(|c| if self == Encoding::Utf16le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
                    .collect();
                let mut s = String::from_utf16_lossy(&units);
                if b.len() % 2 == 1 {
                    s.push('\u{FFFD}');
                }
                s
            }
        }
    }
}

/// The 100-byte database header.
#[derive(Debug, Clone)]
pub struct Header {
    pub page_size: usize,
    pub reserved: usize,
    pub usable: usize,
    pub encoding: Encoding,
    pub page_count: u32,
    pub write_version: u8,
    pub read_version: u8,
    pub file_change_counter: u32,
    pub freelist_trunk: u32,
    pub freelist_count: u32,
    pub schema_cookie: u32,
    pub schema_format: u32,
    pub default_cache_size: i32,
    pub largest_root_page: u32,
    pub incremental_vacuum: u32,
    pub user_version: i32,
    pub application_id: i32,
    pub version_valid_for: u32,
    pub sqlite_version: String,
    pub auto_vacuum: bool,
    pub wal_mode: bool,
    pub file_size: usize,
}

pub fn parse_header(bytes: &[u8]) -> Result<Header> {
    if bytes.len() < 100 {
        return err("File is too small to be a SQLite database.");
    }
    if &bytes[0..15] != b"SQLite format 3" {
        return err("Not a SQLite 3 database (the file doesn't start with \"SQLite format 3\").");
    }
    let u32_ = |o: usize| be32(bytes, o).unwrap_or(0);
    let mut page_size = be16(bytes, 16).unwrap_or(0);
    if page_size == 1 {
        page_size = 65536;
    }
    if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
        return err(format!("Invalid page size {page_size}."));
    }
    let reserved = bytes[20] as usize;
    if reserved >= page_size - 480 {
        return err(format!("Invalid reserved space ({reserved} bytes per page)."));
    }
    let encoding = match u32_(56) {
        2 => Encoding::Utf16le,
        3 => Encoding::Utf16be,
        _ => Encoding::Utf8,
    };
    let header_pages = u32_(28);
    let file_change = u32_(24);
    let valid_for = u32_(92);
    let in_file = (bytes.len() / page_size) as u32;
    // The in-header page count is only trusted when written by a version that maintains it.
    let page_count = if header_pages != 0 && file_change == valid_for { header_pages.min(in_file) } else { in_file };
    let v = u32_(96);
    Ok(Header {
        page_size,
        reserved,
        usable: page_size - reserved,
        encoding,
        page_count,
        write_version: bytes[18],
        read_version: bytes[19],
        file_change_counter: file_change,
        freelist_trunk: u32_(32),
        freelist_count: u32_(36),
        schema_cookie: u32_(40),
        schema_format: u32_(44),
        default_cache_size: u32_(48) as i32,
        largest_root_page: u32_(52),
        incremental_vacuum: u32_(64),
        user_version: u32_(60) as i32,
        application_id: u32_(68) as i32,
        version_valid_for: valid_for,
        sqlite_version: format!("{}.{}.{}", v / 1_000_000, (v / 1000) % 1000, v % 1000),
        auto_vacuum: u32_(52) != 0,
        wal_mode: bytes[18] == 2 && bytes[19] == 2,
        file_size: bytes.len(),
    })
}

/// Page types of b-tree pages.
pub fn page_kind(t: u8) -> Option<&'static str> {
    match t {
        2 => Some("index interior"),
        5 => Some("table interior"),
        10 => Some("index leaf"),
        13 => Some("table leaf"),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct BtreeHeader {
    pub page: u32,
    pub typ: u8,
    pub leaf: bool,
    pub table: bool,
    /// Where the b-tree header starts in the page (100 on page 1, else 0).
    pub offset: usize,
    pub first_freeblock: usize,
    pub cells: usize,
    pub content_start: usize,
    pub fragmented: usize,
    pub right_child: u32,
    pub header_size: usize,
    pub pointers: Vec<usize>,
}
impl BtreeHeader {
    pub fn kind(&self) -> &'static str {
        page_kind(self.typ).unwrap_or("?")
    }
    /// First byte after the cell pointer array.
    pub fn pointers_end(&self) -> usize {
        self.offset + self.header_size + 2 * self.cells
    }
}

#[derive(Debug, Clone, Default)]
pub struct Cell {
    pub offset: usize,
    /// Left child page (interior pages), 0 otherwise.
    pub left: u32,
    pub rowid: Option<i64>,
    pub payload_size: Option<usize>,
    pub payload_offset: usize,
    /// Payload bytes stored on this page.
    pub local: usize,
    /// First overflow page, 0 if none.
    pub overflow: u32,
    pub size: usize,
}

/// A decoded record with the position of every value, for the byte inspector.
#[derive(Debug, Clone)]
pub struct RecordInfo {
    pub values: Vec<Value>,
    pub types: Vec<i64>,
    /// (offset, size, serial type) of each value within the payload.
    pub spans: Vec<(usize, usize, i64)>,
    pub header_size: usize,
}

#[derive(Debug, Clone)]
pub struct RawRow {
    pub rowid: Option<i64>,
    pub values: Vec<Value>,
    pub page: u32,
    pub offset: usize,
}

/// A view of a database's pages: the file itself, optionally overlaid with newer page images
/// (from a write-ahead log).
#[derive(Clone)]
pub struct Pages<'a> {
    pub bytes: &'a [u8],
    pub overlay: Option<&'a HashMap<u32, &'a [u8]>>,
    pub page_size: usize,
    pub usable: usize,
    pub reserved: usize,
    pub page_count: u32,
    pub encoding: Encoding,
}

impl<'a> Pages<'a> {
    pub fn page(&self, n: u32) -> Result<&'a [u8]> {
        if n < 1 || n > self.page_count {
            return err(format!("Page {n} is outside the file (1…{}).", self.page_count));
        }
        if let Some(o) = self.overlay {
            if let Some(p) = o.get(&n) {
                return Ok(p);
            }
        }
        let s = (n as usize - 1) * self.page_size;
        match self.bytes.get(s..s + self.page_size) {
            Some(p) => Ok(p),
            None => err(format!("Page {n} is missing from the file.")),
        }
    }

    /// Payload bytes kept on the b-tree page; the rest goes to overflow pages.
    pub fn local_size(&self, p: i64, is_table: bool) -> i64 {
        let u = self.usable as i64;
        let x = if is_table { u - 35 } else { ((u - 12) * 64) / 255 - 23 };
        if p <= x {
            return p;
        }
        let m = ((u - 12) * 32) / 255 - 23;
        let k = m + ((p - m) % (u - 4));
        if k <= x { k } else { m }
    }

    pub fn btree_header(&self, n: u32) -> Result<Option<BtreeHeader>> {
        let p = self.page(n)?;
        let h = if n == 1 { 100 } else { 0 };
        let typ = p[h];
        if page_kind(typ).is_none() {
            return Ok(None);
        }
        let leaf = typ == 10 || typ == 13;
        let cells = be16(p, h + 3).unwrap_or(0);
        let content = be16(p, h + 5).unwrap_or(0);
        let header_size = if leaf { 8 } else { 12 };
        let mut hdr = BtreeHeader {
            page: n,
            typ,
            leaf,
            table: typ == 5 || typ == 13,
            offset: h,
            first_freeblock: be16(p, h + 1).unwrap_or(0),
            cells,
            content_start: if content == 0 { 65536 } else { content },
            fragmented: p[h + 7] as usize,
            right_child: if leaf { 0 } else { be32(p, h + 8).unwrap_or(0) },
            header_size,
            pointers: Vec::with_capacity(cells),
        };
        if hdr.pointers_end() > self.usable {
            return err(format!("Page {n}: its {cells} cell pointers run past the end of the page."));
        }
        for i in 0..cells {
            hdr.pointers.push(be16(p, h + header_size + 2 * i).unwrap_or(0));
        }
        Ok(Some(hdr))
    }

    /// Decode the cell at offset `off`.
    pub fn cell(&self, h: &BtreeHeader, off: usize) -> Result<Cell> {
        let p = self.page(h.page)?;
        let bad = || Error(format!("Page {}: the cell at offset {off} is corrupt.", h.page));
        if off < h.pointers_end() || off >= self.usable {
            return Err(bad());
        }
        let mut o = off;
        let mut c = Cell { offset: off, ..Default::default() };
        if !h.leaf {
            c.left = be32(p, o).ok_or_else(bad)?;
            o += 4;
        }
        if h.table && !h.leaf {
            let (rowid, n) = varint(p, o).ok_or_else(bad)?;
            c.rowid = Some(rowid);
            o += n;
            c.size = o - off;
            return Ok(c);
        }
        let (size, n1) = varint(p, o).ok_or_else(bad)?;
        if !(0..=i32::MAX as i64).contains(&size) {
            return Err(bad());
        }
        o += n1;
        c.payload_size = Some(size as usize);
        if h.table {
            let (rowid, n2) = varint(p, o).ok_or_else(bad)?;
            c.rowid = Some(rowid);
            o += n2;
        }
        let local = self.local_size(size, h.table) as usize;
        c.payload_offset = o;
        c.local = local;
        o += local;
        if o > self.usable {
            return Err(Error(format!("Page {}: the cell at offset {off} runs past the end of the page.", h.page)));
        }
        if local < size as usize {
            c.overflow = be32(p, o).ok_or_else(bad)?;
            o += 4;
        }
        c.size = o - off;
        Ok(c)
    }

    /// The full payload of a cell, following its overflow chain. `chain` receives overflow page numbers.
    pub fn payload(&self, h: &BtreeHeader, c: &Cell, mut chain: Option<&mut Vec<u32>>) -> Result<Vec<u8>> {
        let p = self.page(h.page)?;
        let size = c.payload_size.unwrap_or(0);
        if c.overflow == 0 {
            return match p.get(c.payload_offset..c.payload_offset + size) {
                Some(s) => Ok(s.to_vec()),
                None => err(format!("Page {}: a payload runs past the end of the page.", h.page)),
            };
        }
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(&p[c.payload_offset..c.payload_offset + c.local]);
        let mut next = c.overflow;
        let mut guard = 0u32;
        while out.len() < size && next != 0 {
            guard += 1;
            if guard > self.page_count {
                return err(format!("Overflow chain loops (page {}).", h.page));
            }
            let op = self.page(next)?;
            if let Some(ch) = chain.as_deref_mut() {
                ch.push(next);
            }
            let take = (self.usable - 4).min(size - out.len());
            out.extend_from_slice(&op[4..4 + take]);
            next = be32(op, 0).unwrap_or(0);
        }
        if out.len() < size {
            return err(format!("Overflow chain ends early (page {}).", h.page));
        }
        Ok(out)
    }

    pub fn record(&self, b: &[u8]) -> Result<Vec<Value>> {
        decode_record(b, self.encoding, false).map(|r| r.values)
    }
    pub fn record_info(&self, b: &[u8]) -> Result<RecordInfo> {
        decode_record(b, self.encoding, true)
    }

    /// Visit every page and cell of a b-tree, in page order (used for accounting).
    /// `visit(header, None, depth)` for each page, then `visit(header, Some(cell), depth)` for each cell.
    pub fn walk(&self, root: u32, visit: &mut dyn FnMut(&BtreeHeader, Option<&Cell>, usize)) -> Result<()> {
        let mut seen = HashSet::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((n, depth)) = stack.pop() {
            if !seen.insert(n) {
                return err(format!("B-tree loop at page {n}."));
            }
            let h = match self.btree_header(n)? {
                Some(h) => h,
                None => {
                    let p = self.page(n)?;
                    return err(format!("Page {n} should be a b-tree page but has type byte {}.", p[if n == 1 { 100 } else { 0 }]));
                }
            };
            visit(&h, None, depth);
            for &ptr in &h.pointers {
                let c = self.cell(&h, ptr)?;
                visit(&h, Some(&c), depth);
                if !h.leaf {
                    stack.push((c.left, depth + 1));
                }
            }
            if !h.leaf {
                stack.push((h.right_child, depth + 1));
            }
        }
        Ok(())
    }

    /// Rows of a table b-tree in rowid order, or of an index b-tree in key order.
    pub fn for_each_row(&self, root: u32, is_table: bool, f: &mut dyn FnMut(RawRow)) -> Result<()> {
        let mut seen = HashSet::new();
        if is_table {
            // Only leaves hold rows; a depth-first walk in pointer order gives rowid order.
            let mut stack = vec![root];
            while let Some(n) = stack.pop() {
                if !seen.insert(n) {
                    return err(format!("B-tree loop at page {n}."));
                }
                let h = match self.btree_header(n)? {
                    Some(h) if h.table => h,
                    _ => return err(format!("Page {n} should be a table b-tree page.")),
                };
                if h.leaf {
                    for &ptr in &h.pointers {
                        let c = self.cell(&h, ptr)?;
                        let values = self.record(&self.payload(&h, &c, None)?)?;
                        f(RawRow { rowid: c.rowid, values, page: n, offset: ptr });
                    }
                } else {
                    stack.push(h.right_child);
                    for &ptr in h.pointers.iter().rev() {
                        stack.push(self.cell(&h, ptr)?.left);
                    }
                }
            }
            return Ok(());
        }
        // Index b-trees: in-order; separator keys sit between subtrees.
        self.index_visit(root, &mut seen, f, 0)
    }
    fn index_visit(&self, n: u32, seen: &mut HashSet<u32>, f: &mut dyn FnMut(RawRow), depth: usize) -> Result<()> {
        if !seen.insert(n) || depth > 64 {
            return err(format!("B-tree loop at page {n}."));
        }
        let h = match self.btree_header(n)? {
            Some(h) if !h.table => h,
            _ => return err(format!("Page {n} should be an index b-tree page.")),
        };
        for &ptr in &h.pointers {
            let c = self.cell(&h, ptr)?;
            if !h.leaf {
                self.index_visit(c.left, seen, f, depth + 1)?;
            }
            let values = self.record(&self.payload(&h, &c, None)?)?;
            f(RawRow { rowid: None, values, page: n, offset: ptr });
        }
        if !h.leaf {
            self.index_visit(h.right_child, seen, f, depth + 1)?;
        }
        Ok(())
    }
}

/// Record format: a header-size varint, serial types, then the values.
pub fn decode_record(b: &[u8], enc: Encoding, spans: bool) -> Result<RecordInfo> {
    let (hsize, n0) = match varint(b, 0) {
        Some(x) => x,
        None => return err("Empty record."),
    };
    if hsize < 1 || hsize as usize > b.len() {
        return err("Record header runs past the end of its payload.");
    }
    let hsize = hsize as usize;
    let mut o = n0;
    let mut types = Vec::new();
    while o < hsize {
        let (t, n) = varint(b, o).filter(|&(t, _)| t >= 0).ok_or_else(|| Error("Corrupt record header.".into()))?;
        types.push(t);
        o += n;
    }
    let mut d = hsize;
    let mut values = Vec::with_capacity(types.len());
    let mut sp = Vec::new();
    for &t in &types {
        let sz = serial_size(t);
        if spans {
            sp.push((d, sz, t));
        }
        if d + sz > b.len() {
            return err("Record runs past the end of its payload.");
        }
        let v = match t {
            0 => Value::Null,
            1..=6 => Value::Int(read_int(b, d, sz)),
            7 => Value::Real(f64::from_be_bytes(b[d..d + 8].try_into().unwrap())),
            8 => Value::Int(0),
            9 => Value::Int(1),
            10 | 11 => return err(format!("Reserved serial type {t}.")),
            _ if t & 1 == 1 => Value::Text(enc.decode(&b[d..d + sz])),
            _ => Value::Blob(b[d..d + sz].to_vec()),
        };
        values.push(v);
        d += sz;
    }
    Ok(RecordInfo { values, types, spans: sp, header_size: hsize })
}
