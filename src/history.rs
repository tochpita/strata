//! Replay the write-ahead log transaction by transaction and report what changed at the row level.
//!
//! Each committed transaction in the WAL is a set of page images. Starting from the main database file,
//! we apply one transaction at a time; for every table whose pages it touched, we read the table in the
//! snapshot before and after, and compare rows by rowid (by primary key for WITHOUT ROWID tables). Rows
//! that only moved between pages (a b-tree rebalance) cancel out. The result is a list of INSERTs,
//! UPDATEs (with the old and new values) and DELETEs per transaction, including rows of tables that were
//! dropped later and rows that were deleted before you ever looked.

use std::collections::{HashMap, HashSet};

use crate::format::{parse_header, Pages, Result, Value};
use crate::wal::FrameState;
use crate::{read_schema, rows_by_key, Db, SchemaObject};

#[derive(Debug, Clone)]
pub struct Change {
    pub table: String,
    /// "insert", "update" or "delete".
    pub op: &'static str,
    pub rowid: Option<i64>,
    pub old: Option<Vec<Value>>,
    pub new: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Default)]
pub struct Transaction {
    /// 1-based, in commit order.
    pub number: usize,
    pub frames: usize,
    pub pages: Vec<u32>,
    pub db_size: u32,
    pub tables: Vec<String>,
    pub created: Vec<String>,
    pub dropped: Vec<String>,
    pub changes: Vec<Change>,
    /// Changes beyond the per-transaction limit, not listed.
    pub more: usize,
}

#[derive(Debug, Clone, Default)]
pub struct History {
    pub transactions: Vec<Transaction>,
    pub uncommitted_frames: usize,
    pub stale_frames: usize,
    pub problems: Vec<String>,
}

/// Most changes listed per transaction (the rest are counted).
pub const LIMIT: usize = 20_000;

type RowMap = HashMap<String, (Option<i64>, Vec<Value>)>;

struct TableState {
    obj: SchemaObject,
    pages: HashSet<u32>,
    rows: Option<RowMap>,
}

/// Pages of a b-tree, including overflow pages.
fn btree_pages(pages: &Pages, root: u32) -> Result<HashSet<u32>> {
    let mut set = HashSet::new();
    let mut overflow_err = None;
    pages.walk(root, &mut |h, cell, _| match cell {
        None => {
            set.insert(h.page);
        }
        Some(c) if c.overflow != 0 => {
            let mut chain = Vec::new();
            if let Err(e) = pages.payload(h, c, Some(&mut chain)) {
                overflow_err.get_or_insert(e);
            }
            set.extend(chain);
        }
        _ => {}
    })?;
    match overflow_err {
        Some(e) => Err(e),
        None => Ok(set),
    }
}

fn tracked(o: &SchemaObject) -> bool {
    o.typ == "table" && o.rootpage > 0 && !o.is_virtual
}

pub(crate) fn history(db: &Db) -> Result<History> {
    let wal = match &db.wal {
        Some(w) => w,
        None => return Ok(History::default()),
    };
    let mut out = History { uncommitted_frames: wal.count(FrameState::Uncommitted), stale_frames: wal.count(FrameState::Stale), ..Default::default() };
    if wal.transactions == 0 {
        return Ok(out);
    }
    let main = db.main_bytes();
    let h0 = parse_header(main)?;
    let mut overlay: HashMap<u32, &[u8]> = HashMap::new();
    let mut count = h0.page_count;

    // Initial state: page sets of every table (rows are read lazily, the first time a table is touched).
    let mut tables: HashMap<String, TableState> = HashMap::new();
    let mut schema_pages: HashSet<u32>;
    {
        let pg = pages_of(main, &overlay, &h0, count);
        schema_pages = btree_pages(&pg, 1)?;
        for o in read_schema(&pg)?.into_iter().filter(tracked) {
            match btree_pages(&pg, o.rootpage) {
                Ok(p) => {
                    tables.insert(o.name.clone(), TableState { obj: o, pages: p, rows: None });
                }
                Err(e) => out.problems.push(format!("{}: {e}", o.name)),
            }
        }
    }

    for t in 0..wal.transactions {
        let frames: Vec<_> = wal.frames.iter().filter(|f| f.txn == Some(t)).collect();
        let touched_pages: HashSet<u32> = frames.iter().map(|f| f.page).collect();
        let schema_touched = touched_pages.iter().any(|p| schema_pages.contains(p));
        let mut touched: Vec<String> = tables.iter().filter(|(_, s)| s.pages.iter().any(|p| touched_pages.contains(p))).map(|(n, _)| n.clone()).collect();
        touched.sort();

        // Read the "before" rows of touched tables (and, if the schema changes, of every table, so a
        // DROP TABLE can list what it dropped).
        {
            let pg = pages_of(main, &overlay, &h0, count);
            for (name, st) in tables.iter_mut() {
                if st.rows.is_none() && (schema_touched || touched.contains(name)) {
                    match rows_by_key(&pg, &st.obj) {
                        Ok(r) => st.rows = Some(r),
                        Err(e) => out.problems.push(format!("transaction {}: {name} before: {e}", t + 1)),
                    }
                }
            }
        }

        // Apply the transaction.
        for f in &frames {
            if let Some(d) = wal.frame_data(f) {
                overlay.insert(f.page, d);
            }
        }
        count = frames.iter().rev().find(|f| f.commit_size != 0).map_or(count, |f| f.commit_size);
        let mut tx = Transaction { number: t + 1, frames: frames.len(), db_size: count, ..Default::default() };
        tx.pages = {
            let mut v: Vec<u32> = touched_pages.iter().copied().collect();
            v.sort_unstable();
            v
        };

        let pg = pages_of(main, &overlay, &h0, count);
        if schema_touched {
            schema_pages = btree_pages(&pg, 1).unwrap_or_default();
            let new_schema: Vec<SchemaObject> = match read_schema(&pg) {
                Ok(s) => s.into_iter().filter(tracked).collect(),
                Err(e) => {
                    out.problems.push(format!("transaction {}: schema: {e}", t + 1));
                    Vec::new()
                }
            };
            let names: HashSet<String> = new_schema.iter().map(|o| o.name.clone()).collect();
            let mut gone: Vec<String> = tables.keys().filter(|n| !names.contains(*n)).cloned().collect();
            gone.sort();
            for name in gone {
                let st = tables.remove(&name).unwrap();
                for (_, (rowid, v)) in sorted(st.rows.unwrap_or_default()) {
                    push(&mut tx, Change { table: name.clone(), op: "delete", rowid, old: Some(v), new: None });
                }
                tx.dropped.push(name);
            }
            for o in new_schema {
                match tables.get_mut(&o.name) {
                    Some(st) => {
                        if st.obj.rootpage != o.rootpage || st.obj.sql != o.sql {
                            if !touched.contains(&o.name) {
                                touched.push(o.name.clone());
                            }
                        }
                        st.obj = o;
                    }
                    None => {
                        tx.created.push(o.name.clone());
                        touched.push(o.name.clone());
                        tables.insert(o.name.clone(), TableState { obj: o, pages: HashSet::new(), rows: Some(HashMap::new()) });
                    }
                }
            }
        }

        // Compare touched tables before and after.
        for name in &touched {
            let st = match tables.get_mut(name) {
                Some(s) => s,
                None => continue,
            };
            let after = match rows_by_key(&pg, &st.obj) {
                Ok(r) => r,
                Err(e) => {
                    out.problems.push(format!("transaction {}: {name}: {e}", t + 1));
                    continue;
                }
            };
            st.pages = btree_pages(&pg, st.obj.rootpage).unwrap_or_default();
            let before = st.rows.take().unwrap_or_default();
            let mut changed = false;
            let mut keys: Vec<&String> = before.keys().chain(after.keys().filter(|k| !before.contains_key(*k))).collect();
            keys.sort_by(|a, b| key_order(a, b));
            for k in keys {
                match (before.get(k), after.get(k)) {
                    (Some((rowid, old)), None) => {
                        changed = true;
                        push(&mut tx, Change { table: name.clone(), op: "delete", rowid: *rowid, old: Some(old.clone()), new: None });
                    }
                    (None, Some((rowid, new))) => {
                        changed = true;
                        push(&mut tx, Change { table: name.clone(), op: "insert", rowid: *rowid, old: None, new: Some(new.clone()) });
                    }
                    (Some((rowid, old)), Some((_, new))) if old != new => {
                        changed = true;
                        push(&mut tx, Change { table: name.clone(), op: "update", rowid: *rowid, old: Some(old.clone()), new: Some(new.clone()) });
                    }
                    _ => {}
                }
            }
            if changed {
                tx.tables.push(name.clone());
            }
            st.rows = Some(after);
        }
        out.transactions.push(tx);
    }
    Ok(out)
}

fn push(tx: &mut Transaction, c: Change) {
    if tx.changes.len() < LIMIT {
        tx.changes.push(c);
    } else {
        tx.more += 1;
    }
}

/// Rowid keys sort numerically, other keys as text.
fn key_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<i64>(), b.parse::<i64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        _ => a.cmp(b),
    }
}

fn sorted(m: RowMap) -> Vec<(String, (Option<i64>, Vec<Value>))> {
    let mut v: Vec<_> = m.into_iter().collect();
    v.sort_by(|a, b| key_order(&a.0, &b.0));
    v
}

fn pages_of<'a>(main: &'a [u8], overlay: &'a HashMap<u32, &'a [u8]>, h: &crate::Header, count: u32) -> Pages<'a> {
    Pages { bytes: main, overlay: Some(overlay), page_size: h.page_size, usable: h.usable, reserved: h.reserved, page_count: count, encoding: h.encoding }
}
