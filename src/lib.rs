//! # Strata
//!
//! A from-scratch reader for the SQLite 3 file format, built for looking inside databases rather than
//! querying them: every page and byte accounted for, deleted rows and dropped tables carved out of free
//! space, and the write-ahead log replayed as a row-level history of changes.
//!
//! No dependencies and no SQL engine. Read-only: it never writes to a database.
//!
//! ```no_run
//! let db = strata::Db::open(std::fs::read("app.db").unwrap(), None).unwrap();
//! for t in db.tables() {
//!     println!("{}: {} rows", t.name, db.table_rows(&t.name).unwrap().len());
//! }
//! let recovered = db.carve();
//! println!("{} deleted records found", recovered.found.len());
//! ```

pub mod carve;
pub mod diff;
pub mod ffi;
pub mod format;
pub mod history;
pub mod json;
pub mod map;
pub mod schema;
pub mod wal;

use std::cell::OnceCell;
use std::collections::HashMap;

pub use format::{Encoding, Error, Header, Pages, RawRow, Result, Value};
use format::err;
use schema::{Column, TableDef};

/// One row of sqlite_schema, with the table definition parsed for tables.
#[derive(Debug, Clone)]
pub struct SchemaObject {
    pub typ: String,
    pub name: String,
    pub tbl_name: String,
    pub rootpage: u32,
    pub sql: Option<String>,
    pub rowid: i64,
    /// Parsed definition (tables only; None for views, indexes, triggers, and unparseable SQL).
    pub def: Option<TableDef>,
    pub is_virtual: bool,
}
impl SchemaObject {
    pub fn columns(&self) -> &[Column] {
        self.def.as_ref().map(|d| d.columns.as_slice()).unwrap_or(&[])
    }
    pub fn ipk(&self) -> Option<usize> {
        self.def.as_ref().and_then(|d| d.ipk)
    }
    pub fn without_rowid(&self) -> bool {
        self.def.as_ref().map(|d| d.without_rowid).unwrap_or(false)
    }
}

/// A row of a table, values in column order.
#[derive(Debug, Clone)]
pub struct Row {
    pub rowid: Option<i64>,
    pub values: Vec<Value>,
    /// Where the row's cell is stored.
    pub page: u32,
    pub offset: usize,
}

/// An open database: the file's bytes (with the WAL applied, if one was given) and its schema.
pub struct Db {
    bytes: Vec<u8>,
    pub header: Header,
    pub schema: Vec<SchemaObject>,
    /// The main file as it is on disk, and the write-ahead log, when a WAL was given.
    pub wal: Option<wal::Wal>,
    main: Option<Vec<u8>>,
    map: OnceCell<map::PageMap>,
}

impl Db {
    /// Open a database from its bytes, optionally with the contents of its `-wal` file. Committed
    /// transactions in the WAL are applied, so you see what SQLite would see.
    pub fn open(bytes: Vec<u8>, wal_bytes: Option<Vec<u8>>) -> Result<Db> {
        let header0 = format::parse_header(&bytes)?;
        let (merged, wal, main) = match wal_bytes {
            Some(w) if !w.is_empty() => {
                let wal = wal::Wal::parse(w, header0.page_size)?;
                let merged = wal.apply(&bytes, header0.page_size);
                (merged, Some(wal), Some(bytes))
            }
            _ => (bytes, None, None),
        };
        let mut header = format::parse_header(&merged)?;
        if let Some(w) = wal.as_ref().filter(|w| w.transactions > 0) {
            // In WAL mode the database size comes from the last commit frame.
            header.page_count = w.db_size.min((merged.len() / header.page_size) as u32);
        }
        let mut db = Db { bytes: merged, header, schema: Vec::new(), wal, main, map: OnceCell::new() };
        db.schema = read_schema(&db.pages())?;
        Ok(db)
    }

    /// The pages of the database (with the WAL applied).
    pub fn pages(&self) -> Pages<'_> {
        Pages {
            bytes: &self.bytes,
            overlay: None,
            page_size: self.header.page_size,
            usable: self.header.usable,
            reserved: self.header.reserved,
            page_count: self.header.page_count,
            encoding: self.header.encoding,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The main database file without the WAL applied (only differs when a WAL was given).
    pub fn main_bytes(&self) -> &[u8] {
        self.main.as_deref().unwrap_or(&self.bytes)
    }

    pub fn page(&self, n: u32) -> Result<&[u8]> {
        self.pages().page(n)
    }

    /// Ordinary tables (not indexes, views or triggers).
    pub fn tables(&self) -> impl Iterator<Item = &SchemaObject> {
        self.schema.iter().filter(|o| o.typ == "table")
    }

    pub fn table(&self, name: &str) -> Option<&SchemaObject> {
        self.schema.iter().find(|o| o.typ == "table" && o.name == name)
    }

    /// Every row of a table, in rowid order (primary key order for WITHOUT ROWID tables).
    pub fn table_rows(&self, name: &str) -> Result<Vec<Row>> {
        let t = match self.table(name) {
            Some(t) => t,
            None => return err(format!("No table named {name}.")),
        };
        let mut out = Vec::new();
        self.for_each_table_row(t, &mut |r| out.push(r))?;
        Ok(out)
    }

    pub fn for_each_table_row(&self, t: &SchemaObject, f: &mut dyn FnMut(Row)) -> Result<()> {
        table_rows_in(&self.pages(), t, f)
    }

    /// Owner and role of every page, with byte accounting per table and index.
    pub fn page_map(&self) -> &map::PageMap {
        self.map.get_or_init(|| map::build(self))
    }

    /// The layout of one page, for the byte inspector.
    pub fn layout(&self, n: u32) -> Result<map::Layout> {
        map::layout(self, n)
    }

    /// Carve deleted records out of free space (and, with a WAL, out of old page versions).
    pub fn carve(&self) -> carve::Carved {
        carve::carve(self)
    }

    /// Row-level history of the committed transactions in the WAL.
    pub fn history(&self) -> Result<history::History> {
        history::history(self)
    }
}

/// Read sqlite_schema (page 1) and parse each table's definition.
pub fn read_schema(pages: &Pages) -> Result<Vec<SchemaObject>> {
    let mut out = Vec::new();
    let mut bad = None;
    pages.for_each_row(1, true, &mut |r| {
        let v = &r.values;
        let text = |i: usize| v.get(i).and_then(|x| x.as_text()).unwrap_or("").to_string();
        let rootpage = match v.get(3) {
            Some(Value::Int(i)) if *i > 0 && *i <= u32::MAX as i64 => *i as u32,
            _ => 0,
        };
        let sql = v.get(4).and_then(|x| x.as_text()).map(|s| s.to_string());
        if v.len() < 5 && bad.is_none() {
            bad = Some(r.rowid.unwrap_or(0));
        }
        let mut o = SchemaObject { typ: text(0), name: text(1), tbl_name: text(2), rootpage, sql, rowid: r.rowid.unwrap_or(0), def: None, is_virtual: false };
        if o.typ == "table" {
            let fixed = |cols: &[&str]| TableDef {
                columns: cols.iter().map(|c| Column { name: c.to_string(), typ: String::new() }).collect(),
                ipk: None,
                without_rowid: false,
                pk: Vec::new(),
            };
            o.def = match o.name.as_str() {
                "sqlite_sequence" => Some(fixed(&["name", "seq"])),
                "sqlite_stat1" => Some(fixed(&["tbl", "idx", "stat"])),
                _ => o.sql.as_deref().and_then(schema::parse_columns),
            };
            let lower = o.sql.as_deref().unwrap_or("").trim_start().to_ascii_lowercase();
            o.is_virtual = lower.starts_with("create virtual table");
        }
        out.push(o);
    })?;
    if let Some(rowid) = bad {
        return err(format!("sqlite_schema row {rowid} has fewer than 5 columns; is this really a database?"));
    }
    Ok(out)
}

/// Rows of a table through any page view (the database, or a WAL snapshot).
pub fn table_rows_in(pages: &Pages, t: &SchemaObject, f: &mut dyn FnMut(Row)) -> Result<()> {
    if t.is_virtual || t.rootpage == 0 {
        return Ok(());
    }
    let ncol = t.columns().len();
    // A REAL column may store a whole-number value as an integer on disk (it takes less space);
    // SQLite turns it back into a real when reading it, and so does Strata.
    let real: Vec<bool> = t.columns().iter().map(|c| schema::affinity(&c.typ) == schema::Affinity::Real).collect();
    let to_real = move |v: &mut Vec<Value>| {
        for (i, x) in v.iter_mut().enumerate() {
            if let (Some(true), Value::Int(n)) = (real.get(i), &*x) {
                *x = Value::Real(*n as f64);
            }
        }
    };
    if t.without_rowid() {
        // Index-format records: primary key columns first, then the rest in declaration order.
        let cols = t.columns();
        let mut order: Vec<usize> = Vec::new();
        if let Some(d) = &t.def {
            for k in &d.pk {
                if let Some(i) = cols.iter().position(|c| c.name.eq_ignore_ascii_case(k)) {
                    order.push(i);
                }
            }
        }
        for i in 0..ncol {
            if !order.contains(&i) {
                order.push(i);
            }
        }
        return pages.for_each_row(t.rootpage, false, &mut |r| {
            let mut v = vec![Value::Null; ncol.max(r.values.len())];
            for (i, x) in r.values.into_iter().enumerate() {
                let at = order.get(i).copied().unwrap_or(i);
                v[at] = x;
            }
            to_real(&mut v);
            f(Row { rowid: None, values: v, page: r.page, offset: r.offset });
        });
    }
    let ipk = t.ipk();
    pages.for_each_row(t.rootpage, true, &mut |r| {
        let mut v = r.values;
        while v.len() < ncol {
            v.push(Value::Null); // columns added by ALTER TABLE after this row was written
        }
        if let (Some(k), Some(rowid)) = (ipk, r.rowid) {
            if k < v.len() {
                v[k] = Value::Int(rowid);
            }
        }
        to_real(&mut v);
        f(Row { rowid: r.rowid, values: v, page: r.page, offset: r.offset });
    })
}

/// Convenience: a map from table name to rowid → values, used by diff and history.
pub(crate) fn rows_by_key(pages: &Pages, t: &SchemaObject) -> Result<HashMap<String, (Option<i64>, Vec<Value>)>> {
    let mut out = HashMap::new();
    let pk_idx: Vec<usize> = if t.without_rowid() {
        let cols = t.columns();
        t.def.as_ref().map(|d| d.pk.iter().filter_map(|k| cols.iter().position(|c| c.name.eq_ignore_ascii_case(k))).collect()).unwrap_or_default()
    } else {
        Vec::new()
    };
    table_rows_in(pages, t, &mut |r| {
        let key = match r.rowid {
            Some(id) => id.to_string(),
            None => {
                let parts: Vec<Value> = if pk_idx.is_empty() { r.values.clone() } else { pk_idx.iter().map(|&i| r.values[i].clone()).collect() };
                json::values(&parts)
            }
        };
        out.insert(key, (r.rowid, r.values));
    })?;
    Ok(out)
}
