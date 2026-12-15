//! Forensics: carve deleted records out of free space.
//!
//! When SQLite deletes a row it marks the cell's bytes free and links them into the page's freeblock list;
//! unless `secure_delete` is on, it doesn't erase them. The freeblock's 4-byte header overwrites the start
//! of the cell (payload length, rowid, record-header size, sometimes the first serial type), but the rest
//! of the record survives until the space is reused. We scan freeblocks, unallocated space, free pages,
//! the unused tail of freelist trunk pages, and old page images in the WAL, trying two readings at every
//! byte offset: an intact record, and a record whose first bytes were overwritten (rebuilt from each
//! table's definition). Every table is scored and the best match wins.

use std::collections::HashSet;

use crate::format::{be16, be32, decode_record, serial_size, varint, Encoding, Value};
use crate::map::Role;
use crate::schema::{affinity, parse_columns, Affinity, Column};
use crate::{json, Db};

#[derive(Debug, Clone)]
pub struct Found {
    /// Table name; "<name> (dropped)" for dropped tables, "(unknown table, N columns)" when no table fits.
    pub table: String,
    pub unknown: bool,
    pub dropped: bool,
    pub page: u32,
    pub offset: usize,
    /// Where it was found, e.g. "freeblock", "free page", "unallocated (header rebuilt)", "WAL frame 12, freeblock".
    pub location: String,
    pub rowid: Option<i64>,
    pub values: Vec<Value>,
    pub length: usize,
    pub rebuilt: bool,
}

#[derive(Debug, Clone)]
pub struct DroppedTable {
    pub name: String,
    pub original_name: String,
    pub sql: String,
    pub columns: Vec<Column>,
    pub ipk: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct Carved {
    pub found: Vec<Found>,
    pub dropped_tables: Vec<DroppedTable>,
}

struct Shape {
    name: String,
    n: usize,
    ipk: Option<usize>,
    aff: Vec<Affinity>,
    dropped: bool,
}
impl Shape {
    fn new(name: &str, cols: &[Column], ipk: Option<usize>, dropped: bool) -> Shape {
        Shape { name: name.to_string(), n: cols.len(), ipk, aff: cols.iter().map(|c| affinity(&c.typ)).collect(), dropped }
    }
}

/// Serial types a column of this affinity can hold, strictly (as SQLite stores them).
fn strict_fits(t: i64, a: Affinity) -> bool {
    if t == 0 {
        return true;
    }
    match a {
        Affinity::Integer => (1..=6).contains(&t) || t == 8 || t == 9,
        Affinity::Text => t >= 13 && t & 1 == 1,
        Affinity::Real => t == 7 || (1..=6).contains(&t) || t == 8 || t == 9,
        Affinity::Numeric => t <= 9,
        Affinity::Blob => true,
    }
}
/// ...and loosely (values that don't convert keep their own type).
fn fits(t: i64, a: Affinity) -> bool {
    if t == 0 {
        return true;
    }
    match a {
        Affinity::Integer => t <= 9 || (t >= 13 && t & 1 == 1),
        Affinity::Text => t >= 13 && t & 1 == 1,
        Affinity::Real => t <= 9,
        _ => true,
    }
}

fn ok_type(t: i64) -> bool {
    (0..=2_000_000).contains(&t) && t != 10 && t != 11
}

struct Carver<'a> {
    enc: Encoding,
    shapes: Vec<Shape>,
    found: Vec<Found>,
    seen: HashSet<String>,
    _db: &'a Db,
}

impl Carver<'_> {
    /// Exact type matches score, NULLs and missing columns cost.
    fn score(types: &[i64], s: &Shape) -> i64 {
        let mut sc = 0;
        for (i, &t) in types.iter().enumerate() {
            if Some(i) == s.ipk {
                continue;
            }
            if t == 0 {
                sc -= 3;
            } else if strict_fits(t, s.aff[i]) {
                sc += 2;
            }
        }
        sc - 2 * (s.n as i64 - types.len() as i64)
    }

    /// Every column holds its declared kind of value, few NULLs, and real text where text is expected.
    fn plausible(types: &[i64], s: &Shape) -> bool {
        if !types.iter().enumerate().all(|(i, &t)| Some(i) == s.ipk || strict_fits(t, s.aff[i])) {
            return false;
        }
        let nulls = types.iter().enumerate().filter(|&(i, &t)| Some(i) != s.ipk && t == 0).count();
        if nulls > (s.n - usize::from(s.ipk.is_some())) / 4 {
            return false;
        }
        if s.aff.contains(&Affinity::Text) && !types.iter().enumerate().any(|(i, &t)| s.aff.get(i) == Some(&Affinity::Text) && t >= 15 && t & 1 == 1) {
            return false;
        }
        true
    }

    fn clean(values: &[Value]) -> bool {
        !values.iter().any(|v| match v {
            Value::Text(s) => s.chars().any(|c| matches!(c, '\u{0}'..='\u{8}' | '\u{e}'..='\u{1f}' | '\u{fffd}')),
            _ => false,
        })
    }

    fn remember(&mut self, table: &str, values: &[Value]) -> bool {
        self.seen.insert(format!("{table}|{}", json::values(values)))
    }

    /// An intact record at `o`. Returns the bytes consumed, or 0.
    fn try_at(&mut self, pg: u32, b: &[u8], o: usize, end: usize, location: &str) -> usize {
        let hs = b[o] as usize;
        if !(2..=100).contains(&hs) {
            return 0;
        }
        let mut types = Vec::new();
        let mut q = o + 1;
        while q < o + hs {
            if q >= end {
                return 0;
            }
            match varint(b, q) {
                Some((t, n)) if ok_type(t) => {
                    types.push(t);
                    q += n;
                }
                _ => return 0,
            }
        }
        if q != o + hs {
            return 0;
        }
        let len: usize = types.iter().map(|&t| serial_size(t)).sum();
        if o + hs + len > end || types.iter().all(|&t| t == 0) {
            return 0;
        }
        let mut best: Option<(usize, i64)> = None;
        for (k, s) in self.shapes.iter().enumerate() {
            if types.len() > s.n || types.len() < s.n.saturating_sub(2).max(1) {
                continue;
            }
            if let Some(ipk) = s.ipk {
                if types.get(ipk) != Some(&0) {
                    continue; // the INTEGER PRIMARY KEY column is stored as NULL
                }
            }
            if !types.iter().enumerate().all(|(i, &t)| fits(t, s.aff[i])) {
                continue;
            }
            let sc = Self::score(&types, s);
            if best.map_or(true, |(_, b)| sc > b) {
                best = Some((k, sc));
            }
        }
        let mut values = match decode_record(&b[o..o + hs + len], self.enc, false) {
            Ok(r) => r.values,
            Err(_) => return 0,
        };
        if !Self::clean(&values) {
            return 0;
        }
        // The payload length and rowid survive just before the record when nothing overwrote them.
        let mut rowid = None;
        for back in 1..=9 {
            if o < back + 1 {
                break;
            }
            if let Some((rv, n)) = varint(b, o - back) {
                if n == back && rv > 0 && rv <= 1 << 53 {
                    if let Some((plen, 1)) = varint(b, o - back - 1) {
                        if plen == (hs + len) as i64 {
                            rowid = Some(rv);
                            break;
                        }
                    }
                }
            }
        }
        // Claim a table only when the column count matches exactly, or the cell's own length and rowid
        // confirm it (rows written before ALTER TABLE ADD COLUMN are shorter). Otherwise, if the cell
        // structure checks out, it's a row of a table that isn't in the schema, e.g. a dropped one.
        let shape = best.filter(|&(k, _)| types.len() == self.shapes[k].n || rowid.is_some()).map(|(k, _)| k);
        if let Some(k) = shape {
            if rowid.is_none() && !Self::plausible(&types, &self.shapes[k]) {
                return 0;
            }
        }
        let table = match shape {
            Some(k) => self.shapes[k].name.clone(),
            None => {
                let texty = values.iter().any(|v| matches!(v, Value::Text(s) if s.encode_utf16().count() >= 3));
                if rowid.is_none() || types.len() < 2 || !texty {
                    return 0;
                }
                format!("(unknown table, {} columns)", types.len())
            }
        };
        if !self.remember(&table, &values) {
            return hs + len;
        }
        match shape {
            Some(k) => {
                if let Some(ipk) = self.shapes[k].ipk {
                    values[ipk] = rowid.map_or(Value::Null, Value::Int);
                }
            }
            None => {
                // Most tables start with an INTEGER PRIMARY KEY.
                if let (Some(Value::Null), Some(id)) = (values.first(), rowid) {
                    values[0] = Value::Int(id);
                }
            }
        }
        let dropped = shape.map_or(false, |k| self.shapes[k].dropped);
        self.found.push(Found { table, unknown: shape.is_none(), dropped, page: pg, offset: o, location: location.to_string(), rowid, values, length: hs + len, rebuilt: false });
        hs + len
    }

    /// A cell whose first 4 bytes were overwritten by a freeblock header: rebuild the record header from
    /// each table's definition (an INTEGER PRIMARY KEY column is always NULL) and keep the best fit.
    fn try_lost(&mut self, pg: u32, b: &[u8], fb: usize, end: usize, location: &str) -> usize {
        let mut best: Option<(usize, i64, Vec<i64>, usize, usize)> = None;
        for (k, s) in self.shapes.iter().enumerate() {
            let variants: &[bool] = if s.ipk == Some(0) { &[false, true] } else { &[false] };
            for &lost in variants {
                let mut types: Vec<i64> = if lost { vec![0] } else { Vec::new() };
                let mut q = fb + 4;
                let mut ok = true;
                while types.len() < s.n {
                    if q >= end {
                        ok = false;
                        break;
                    }
                    match varint(b, q) {
                        Some((t, n)) if ok_type(t) => {
                            types.push(t);
                            q += n;
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    continue;
                }
                if let Some(ipk) = s.ipk {
                    if types[ipk] != 0 {
                        continue;
                    }
                }
                // A rebuilt header is weak evidence: the values must look exactly like this table's rows.
                if !Self::plausible(&types, s) {
                    continue;
                }
                let len: usize = types.iter().map(|&t| serial_size(t)).sum();
                if q + len > end {
                    continue;
                }
                let sc = Self::score(&types, s);
                if best.as_ref().map_or(true, |b| sc > b.1) {
                    best = Some((k, sc, types, q, len));
                }
            }
        }
        let (k, _, types, q, len) = match best {
            Some(b) => b,
            None => return 0,
        };
        let mut hs = 1;
        for &t in &types {
            hs += if t < 128 { 1 } else if t < 16384 { 2 } else { 3 };
        }
        if hs >= 128 {
            return 0;
        }
        let mut rec = Vec::with_capacity(hs + len);
        rec.push(hs as u8);
        for &t in &types {
            push_varint(&mut rec, t as u64);
        }
        rec.extend_from_slice(&b[q..q + len]);
        let values = match decode_record(&rec, self.enc, false) {
            Ok(r) => r.values,
            Err(_) => return 0,
        };
        if !Self::clean(&values) {
            return 0;
        }
        let name = self.shapes[k].name.clone();
        let used = q + len - fb;
        if !self.remember(&name, &values) {
            return used;
        }
        let dropped = self.shapes[k].dropped;
        self.found.push(Found { table: name, unknown: false, dropped, page: pg, offset: fb, location: format!("{location} (header rebuilt)"), rowid: None, values, length: used, rebuilt: true });
        used
    }

    /// Scan a region byte by byte: intact records first, then cells that lost their first 4 bytes.
    fn scan_range(&mut self, pg: u32, b: &[u8], from: usize, to: usize, location: &str) {
        let to = to.min(b.len());
        let mut o = from;
        while o + 2 < to {
            let mut used = self.try_at(pg, b, o, to, location);
            if used == 0 && o + 4 < to {
                used = self.try_lost(pg, b, o, to, location);
            }
            o += used.max(1);
        }
    }

    /// Unallocated space and freeblocks of a table leaf page image.
    fn scan_leaf(&mut self, pg: u32, p: &[u8], usable: usize, prefix: &str) {
        let h = if pg == 1 { 100 } else { 0 };
        if p.get(h) != Some(&13) {
            return;
        }
        let cells = be16(p, h + 3).unwrap_or(0);
        let content = match be16(p, h + 5).unwrap_or(0) {
            0 => 65536,
            c => c,
        };
        let ptr_end = h + 8 + 2 * cells;
        if ptr_end > usable {
            return;
        }
        self.scan_range(pg, p, ptr_end, content.min(usable), &format!("{prefix}unallocated"));
        let mut fb = be16(p, h + 1).unwrap_or(0);
        let mut guard = 0;
        while fb != 0 && guard < 10000 && fb + 4 <= usable {
            guard += 1;
            let size = be16(p, fb + 2).unwrap_or(0);
            let end = usable.min(fb + size);
            let loc = format!("{prefix}freeblock");
            let first = self.try_lost(pg, p, fb, end, &loc);
            self.scan_range(pg, p, fb + if first > 0 { first } else { 4 }, end, &loc);
            fb = be16(p, fb).unwrap_or(0);
        }
    }

    fn scan_all(&mut self, db: &Db) {
        let map = db.page_map();
        let pages = db.pages();
        let usable = db.header.usable;
        for n in 1..=db.header.page_count {
            let p = match pages.page(n) {
                Ok(p) => p,
                Err(_) => continue,
            };
            match map.role.get(n as usize).copied().flatten() {
                Some(Role::FreelistLeaf) => self.scan_range(n, p, 0, usable, "free page"),
                Some(Role::Unreferenced) => self.scan_range(n, p, 0, usable, "unreferenced page"),
                Some(Role::FreelistTrunk) => {
                    // A trunk page only uses its first 8 + 4k bytes; the rest is what the page held before.
                    let k = (be32(p, 4).unwrap_or(0) as usize).min((usable - 8) >> 2);
                    self.scan_range(n, p, 8 + 4 * k, usable, "free page");
                }
                Some(Role::TableLeaf) => self.scan_leaf(n, p, usable, ""),
                _ => {}
            }
        }
        // Old page images in the write-ahead log: superseded versions, uncommitted frames, and frames left
        // over from before the last checkpoint.
        if let Some(wal) = &db.wal {
            for f in &wal.frames {
                if let Some(p) = wal.frame_data(f) {
                    self.scan_leaf(f.page, p, usable, &format!("WAL frame {}, ", f.index + 1));
                }
            }
        }
    }
}

pub(crate) fn push_varint(out: &mut Vec<u8>, mut v: u64) {
    let mut tmp = Vec::new();
    loop {
        tmp.push((v & 0x7f) as u8);
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    tmp.reverse();
    let last = tmp.len() - 1;
    for (i, x) in tmp.iter_mut().enumerate() {
        if i < last {
            *x |= 0x80;
        }
    }
    out.extend_from_slice(&tmp);
}

pub(crate) fn carve(db: &Db) -> Carved {
    let mut shapes: Vec<Shape> = db
        .tables()
        .filter(|t| t.def.is_some() && !t.without_rowid() && !t.is_virtual && t.rootpage > 0)
        .map(|t| Shape::new(&t.name, t.columns(), t.ipk(), false))
        .collect();
    // sqlite_schema rows are carved too: a dropped table leaves its CREATE TABLE statement behind.
    let schema_cols: Vec<Column> = [("type", "text"), ("name", "text"), ("tbl_name", "text"), ("rootpage", "integer"), ("sql", "text")]
        .iter()
        .map(|(n, t)| Column { name: n.to_string(), typ: t.to_string() })
        .collect();
    shapes.push(Shape::new("sqlite_schema", &schema_cols, None, false));
    let mut c = Carver { enc: db.header.encoding, shapes, found: Vec::new(), seen: HashSet::new(), _db: db };
    c.scan_all(db);

    // Dropped tables: parse the recovered CREATE TABLE statements and scan again, so their rows are
    // labelled with the right table and column names.
    let live: HashSet<String> = db.tables().map(|t| t.name.to_lowercase()).collect();
    let mut dropped: Vec<DroppedTable> = Vec::new();
    for r in &c.found {
        if r.table != "sqlite_schema" || r.values.first().and_then(|v| v.as_text()) != Some("table") {
            continue;
        }
        let (name, sql) = match (r.values.get(1).and_then(|v| v.as_text()), r.values.get(4).and_then(|v| v.as_text())) {
            (Some(n), Some(s)) => (n, s),
            _ => continue,
        };
        if live.contains(&name.to_lowercase()) || dropped.iter().any(|d| d.original_name == name) || name.to_lowercase().starts_with("sqlite_") {
            continue;
        }
        let def = match parse_columns(sql) {
            Some(d) if !d.columns.is_empty() && !d.without_rowid => d,
            _ => continue,
        };
        dropped.push(DroppedTable { name: format!("{name} (dropped)"), original_name: name.to_string(), sql: sql.to_string(), columns: def.columns, ipk: def.ipk });
    }
    if !dropped.is_empty() {
        for d in &dropped {
            c.shapes.push(Shape::new(&d.name, &d.columns, d.ipk, true));
        }
        c.found.clear();
        c.seen.clear();
        c.scan_all(db);
    }
    Carved { found: c.found, dropped_tables: dropped }
}
