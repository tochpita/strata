//! JSON output, for the web app, the Python package and `strata --json`. Written by hand to stay
//! dependency-free. Integers beyond ±2^53 are written as {"int": "…"} so they survive JavaScript;
//! blobs as {"blob": "<hex>"}; non-finite reals as {"real": "inf" | "-inf" | "nan"}.

use std::fmt::Write;

use crate::carve::Carved;
use crate::diff::Diff;
use crate::format::{BtreeHeader, Cell, Header, Value};
use crate::history::History;
use crate::map::{Layout, PageMap};
use crate::wal::Wal;
use crate::{Db, SchemaObject};

pub fn str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    push_str(&mut o, s);
    o
}

pub fn push_str(o: &mut String, s: &str) {
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
}

fn opt_str(o: &mut String, s: Option<&str>) {
    match s {
        Some(s) => push_str(o, s),
        None => o.push_str("null"),
    }
}

pub fn push_value(o: &mut String, v: &Value) {
    match v {
        Value::Null => o.push_str("null"),
        Value::Int(i) => {
            if i.unsigned_abs() <= 1 << 53 {
                let _ = write!(o, "{i}");
            } else {
                let _ = write!(o, "{{\"int\":\"{i}\"}}");
            }
        }
        Value::Real(f) => push_f64(o, *f),
        Value::Text(s) => push_str(o, s),
        Value::Blob(b) => {
            o.push_str("{\"blob\":\"");
            for x in b {
                let _ = write!(o, "{x:02x}");
            }
            o.push_str("\"}");
        }
    }
}

fn push_f64(o: &mut String, f: f64) {
    if f.is_nan() {
        o.push_str("{\"real\":\"nan\"}");
    } else if f.is_infinite() {
        o.push_str(if f > 0.0 { "{\"real\":\"inf\"}" } else { "{\"real\":\"-inf\"}" });
    } else {
        // Debug formatting is the shortest representation that round-trips, and always valid JSON
        // ("1.0", "1e300", "-2.5e-8").
        let _ = write!(o, "{f:?}");
    }
}

pub fn push_values(o: &mut String, vals: &[Value]) {
    o.push('[');
    for (i, v) in vals.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        push_value(o, v);
    }
    o.push(']');
}

pub fn values(vals: &[Value]) -> String {
    let mut o = String::new();
    push_values(&mut o, vals);
    o
}

fn opt_i64(o: &mut String, v: Option<i64>) {
    match v {
        Some(v) => push_value(o, &Value::Int(v)),
        None => o.push_str("null"),
    }
}

fn list<T>(o: &mut String, items: &[T], mut f: impl FnMut(&mut String, &T)) {
    o.push('[');
    for (i, x) in items.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        f(o, x);
    }
    o.push(']');
}

fn strs(o: &mut String, items: &[String]) {
    list(o, items, |o, s| push_str(o, s));
}

pub fn header(h: &Header, wal: Option<&Wal>) -> String {
    let mut o = String::new();
    let _ = write!(
        o,
        "{{\"pageSize\":{},\"reserved\":{},\"usable\":{},\"encoding\":\"{}\",\"pageCount\":{},\"writeVersion\":{},\"readVersion\":{},\"fileChangeCounter\":{},\"freelistTrunk\":{},\"freelistCount\":{},\"schemaCookie\":{},\"schemaFormat\":{},\"defaultCacheSize\":{},\"largestRootPage\":{},\"incrementalVacuum\":{},\"userVersion\":{},\"applicationId\":{},\"versionValidFor\":{},\"sqliteVersion\":\"{}\",\"autoVacuum\":{},\"walMode\":{},\"fileSize\":{},\"wal\":",
        h.page_size, h.reserved, h.usable, h.encoding.name(), h.page_count, h.write_version, h.read_version, h.file_change_counter, h.freelist_trunk, h.freelist_count, h.schema_cookie, h.schema_format, h.default_cache_size, h.largest_root_page, h.incremental_vacuum, h.user_version, h.application_id, h.version_valid_for, h.sqlite_version, h.auto_vacuum, h.wal_mode, h.file_size
    );
    match wal {
        None => o.push_str("null"),
        Some(w) => {
            use crate::wal::FrameState::*;
            let _ = write!(
                o,
                "{{\"frames\":{},\"committed\":{},\"uncommitted\":{},\"stale\":{},\"transactions\":{},\"checkpointSeq\":{},\"salt1\":{},\"salt2\":{},\"dbSize\":{},\"bigEndianChecksums\":{}}}",
                w.frames.len(),
                w.count(Committed),
                w.count(Uncommitted),
                w.count(Stale),
                w.transactions,
                w.checkpoint_seq,
                w.salt1,
                w.salt2,
                w.db_size,
                w.big_endian_checksums
            );
        }
    }
    o.push('}');
    o
}

pub fn wal_frames(w: &Wal) -> String {
    let mut o = String::new();
    list(&mut o, &w.frames, |o, f| {
        let _ = write!(o, "{{\"index\":{},\"page\":{},\"commitSize\":{},\"state\":\"{}\",\"txn\":", f.index, f.page, f.commit_size, f.state.name());
        match f.txn {
            Some(t) => {
                let _ = write!(o, "{}", t + 1);
            }
            None => o.push_str("null"),
        }
        o.push('}');
    });
    o
}

fn schema_object(o: &mut String, s: &SchemaObject) {
    o.push_str("{\"type\":");
    push_str(o, &s.typ);
    o.push_str(",\"name\":");
    push_str(o, &s.name);
    o.push_str(",\"tbl_name\":");
    push_str(o, &s.tbl_name);
    let _ = write!(o, ",\"rootpage\":{},\"sql\":", s.rootpage);
    opt_str(o, s.sql.as_deref());
    let _ = write!(o, ",\"rowid\":{},\"columns\":", s.rowid);
    match &s.def {
        Some(d) => {
            list(o, &d.columns, |o, c| {
                o.push_str("{\"name\":");
                push_str(o, &c.name);
                o.push_str(",\"type\":");
                push_str(o, &c.typ);
                o.push('}');
            });
            let _ = write!(o, ",\"ipk\":{},\"withoutRowid\":{},\"pk\":", d.ipk.map_or(-1, |k| k as i64), d.without_rowid);
            strs(o, &d.pk);
        }
        None => o.push_str("null,\"ipk\":-1,\"withoutRowid\":false,\"pk\":[]"),
    }
    let _ = write!(o, ",\"virtual\":{}}}", s.is_virtual);
}

pub fn schema(db: &Db) -> String {
    let mut o = String::new();
    list(&mut o, &db.schema, schema_object);
    o
}

/// {"columns": [...], "rows": [[rowid, page, offset, [values]], ...]}
pub fn rows(db: &Db, name: &str) -> crate::Result<String> {
    let t = match db.table(name) {
        Some(t) => t,
        None => return crate::format::err(format!("No table named {name}.")),
    };
    let mut o = String::from("{\"columns\":");
    let cols: Vec<String> = t.columns().iter().map(|c| c.name.clone()).collect();
    strs(&mut o, &cols);
    o.push_str(",\"rows\":[");
    let mut first = true;
    db.for_each_table_row(t, &mut |r| {
        if !first {
            o.push(',');
        }
        first = false;
        o.push('[');
        opt_i64(&mut o, r.rowid);
        let _ = write!(o, ",{},{},", r.page, r.offset);
        push_values(&mut o, &r.values);
        o.push(']');
    })?;
    o.push_str("]}");
    Ok(o)
}

pub fn page_map(m: &PageMap) -> String {
    let mut o = String::from("{\"owner\":");
    list(&mut o, &m.owner, |o, x| {
        let _ = write!(o, "{x}");
    });
    o.push_str(",\"role\":");
    list(&mut o, &m.role, |o, r| match r {
        Some(r) => push_str(o, r.name()),
        None => o.push_str("null"),
    });
    o.push_str(",\"objects\":");
    list(&mut o, &m.objects, |o, s| {
        o.push_str("{\"name\":");
        push_str(o, &s.name);
        o.push_str(",\"type\":");
        push_str(o, &s.typ);
        o.push_str(",\"tbl\":");
        push_str(o, &s.tbl);
        let _ = write!(
            o,
            ",\"root\":{},\"pages\":{},\"interior\":{},\"leaf\":{},\"overflow\":{},\"cells\":{},\"entries\":{},\"depth\":{},\"payload\":{},\"overhead\":{},\"unused\":{},\"fragmented\":{},\"bytes\":{},\"maxPayload\":{},\"withoutRowid\":{}}}",
            s.root, s.pages, s.interior, s.leaf, s.overflow, s.cells, s.entries, s.depth, s.payload, s.overhead, s.unused, s.fragmented, s.bytes, s.max_payload, s.without_rowid
        );
    });
    let _ = write!(
        o,
        ",\"free\":{{\"name\":\"(freelist)\",\"type\":\"free\",\"pages\":{},\"trunk\":{},\"leaf\":{}}},\"ptrmap\":{},\"orphans\":{},\"lock\":{},\"problems\":",
        m.free.pages, m.free.trunk, m.free.leaf, m.ptrmap, m.orphans, m.lock
    );
    strs(&mut o, &m.problems);
    o.push('}');
    o
}

fn btree(o: &mut String, h: &BtreeHeader) {
    let _ = write!(
        o,
        "{{\"page\":{},\"type\":{},\"kind\":\"{}\",\"leaf\":{},\"table\":{},\"offset\":{},\"firstFreeblock\":{},\"cells\":{},\"contentStart\":{},\"fragmented\":{},\"rightChild\":{},\"headerSize\":{},\"pointers\":",
        h.page, h.typ, h.kind(), h.leaf, h.table, h.offset, h.first_freeblock, h.cells, h.content_start, h.fragmented, h.right_child, h.header_size
    );
    list(o, &h.pointers, |o, p| {
        let _ = write!(o, "{p}");
    });
    o.push('}');
}

fn cell(o: &mut String, c: &Cell) {
    let _ = write!(o, "{{\"offset\":{},\"left\":{},\"rowid\":", c.offset, c.left);
    opt_i64(o, c.rowid);
    o.push_str(",\"payloadSize\":");
    match c.payload_size {
        Some(p) => {
            let _ = write!(o, "{p}");
        }
        None => o.push_str("null"),
    }
    let _ = write!(o, ",\"payloadOffset\":{},\"local\":{},\"overflow\":{},\"size\":{}}}", c.payload_offset, c.local, c.overflow, c.size);
}

pub fn layout(l: &Layout) -> String {
    let mut o = String::new();
    let _ = write!(o, "{{\"page\":{},\"role\":", l.page);
    push_str(&mut o, l.role);
    o.push_str(",\"owner\":");
    opt_str(&mut o, l.owner.as_deref());
    o.push_str(",\"btree\":");
    match &l.btree {
        Some(h) => btree(&mut o, h),
        None => o.push_str("null"),
    }
    o.push_str(",\"regions\":");
    list(&mut o, &l.regions, |o, r| {
        let _ = write!(o, "{{\"from\":{},\"to\":{},\"kind\":\"{}\",\"label\":", r.from, r.to, r.kind);
        push_str(o, &r.label);
        if let Some(ci) = r.cell.and_then(|i| l.cells.get(i)) {
            let _ = write!(o, ",\"index\":{},\"cell\":", ci.index);
            cell(o, &ci.cell);
            if let Some(rec) = &ci.record {
                o.push_str(",\"record\":{\"values\":");
                push_values(o, &rec.values);
                o.push_str(",\"types\":");
                list(o, &rec.types, |o, t| {
                    let _ = write!(o, "{t}");
                });
                o.push_str(",\"spans\":");
                list(o, &rec.spans, |o, s| {
                    let _ = write!(o, "[{},{},{}]", s.0, s.1, s.2);
                });
                let _ = write!(o, ",\"headerSize\":{}}}", rec.header_size);
            }
            if let Some(e) = &ci.error {
                o.push_str(",\"error\":");
                push_str(o, e);
            }
        }
        o.push('}');
    });
    o.push('}');
    o
}

pub fn carved(c: &Carved) -> String {
    let mut o = String::from("{\"found\":");
    list(&mut o, &c.found, |o, f| {
        o.push_str("{\"table\":");
        push_str(o, &f.table);
        let _ = write!(o, ",\"unknown\":{},\"dropped\":{},\"page\":{},\"offset\":{},\"where\":", f.unknown, f.dropped, f.page, f.offset);
        push_str(o, &f.location);
        o.push_str(",\"rowid\":");
        opt_i64(o, f.rowid);
        o.push_str(",\"values\":");
        push_values(o, &f.values);
        let _ = write!(o, ",\"length\":{},\"rebuilt\":{}}}", f.length, f.rebuilt);
    });
    o.push_str(",\"droppedTables\":");
    list(&mut o, &c.dropped_tables, |o, d| {
        o.push_str("{\"name\":");
        push_str(o, &d.name);
        o.push_str(",\"originalName\":");
        push_str(o, &d.original_name);
        o.push_str(",\"sql\":");
        push_str(o, &d.sql);
        o.push_str(",\"columns\":");
        list(o, &d.columns, |o, c| {
            o.push_str("{\"name\":");
            push_str(o, &c.name);
            o.push_str(",\"type\":");
            push_str(o, &c.typ);
            o.push('}');
        });
        let _ = write!(o, ",\"ipk\":{}}}", d.ipk.map_or(-1, |k| k as i64));
    });
    o.push('}');
    o
}

fn opt_values(o: &mut String, v: &Option<Vec<Value>>) {
    match v {
        Some(v) => push_values(o, v),
        None => o.push_str("null"),
    }
}

pub fn history(h: &History) -> String {
    let mut o = String::from("{\"transactions\":");
    list(&mut o, &h.transactions, |o, t| {
        let _ = write!(o, "{{\"number\":{},\"frames\":{},\"dbSize\":{},\"more\":{},\"pages\":", t.number, t.frames, t.db_size, t.more);
        list(o, &t.pages, |o, p| {
            let _ = write!(o, "{p}");
        });
        o.push_str(",\"tables\":");
        strs(o, &t.tables);
        o.push_str(",\"created\":");
        strs(o, &t.created);
        o.push_str(",\"dropped\":");
        strs(o, &t.dropped);
        o.push_str(",\"changes\":");
        list(o, &t.changes, |o, c| {
            o.push_str("{\"table\":");
            push_str(o, &c.table);
            let _ = write!(o, ",\"op\":\"{}\",\"rowid\":", c.op);
            opt_i64(o, c.rowid);
            o.push_str(",\"old\":");
            opt_values(o, &c.old);
            o.push_str(",\"new\":");
            opt_values(o, &c.new);
            o.push('}');
        });
        o.push('}');
    });
    let _ = write!(o, ",\"uncommittedFrames\":{},\"staleFrames\":{},\"problems\":", h.uncommitted_frames, h.stale_frames);
    strs(&mut o, &h.problems);
    o.push('}');
    o
}

pub fn diff(d: &Diff) -> String {
    let mut o = String::from("{\"onlyInA\":");
    strs(&mut o, &d.only_in_a);
    o.push_str(",\"onlyInB\":");
    strs(&mut o, &d.only_in_b);
    o.push_str(",\"tables\":");
    let row = |o: &mut String, r: &(Option<i64>, Vec<Value>)| {
        o.push('[');
        opt_i64(o, r.0);
        o.push(',');
        push_values(o, &r.1);
        o.push(']');
    };
    list(&mut o, &d.tables, |o, t| {
        o.push_str("{\"table\":");
        push_str(o, &t.table);
        o.push_str(",\"columns\":");
        strs(o, &t.columns);
        let _ = write!(o, ",\"unchanged\":{},\"schemaChanged\":{},\"added\":", t.unchanged, t.schema_changed);
        list(o, &t.added, row);
        o.push_str(",\"removed\":");
        list(o, &t.removed, row);
        o.push_str(",\"changed\":");
        list(o, &t.changed, |o, c| {
            o.push('[');
            opt_i64(o, c.0);
            o.push(',');
            push_values(o, &c.1);
            o.push(',');
            push_values(o, &c.2);
            o.push(']');
        });
        o.push('}');
    });
    o.push_str(",\"problems\":");
    strs(&mut o, &d.problems);
    o.push('}');
    o
}
