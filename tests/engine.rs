//! Engine tests on the fixture databases in tests/fixtures (written by SQLite itself; see make_fixtures.py).
//! Exact value-by-value comparison with sqlite3 is done by tests/runner.js (WebAssembly) and
//! python/tests (native library); these check the Rust API directly.
use strata::Db;
use std::fs;

fn open(name: &str) -> Db {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
    let wal = fs::read(format!("{dir}{name}-wal")).ok();
    Db::open(fs::read(format!("{dir}{name}")).unwrap(), wal).unwrap()
}

#[test]
fn row_counts_match_sqlite() {
    for (db, table, n) in [
        ("types.db", "t", 24), ("types.db", "odd name", 1), ("types.db", "seq", 5),
        ("big.db", "people", 2143), ("big.db", "kv", 600), ("utf16.db", "notes", 200), ("page64k.db", "blobs", 7),
    ] {
        assert_eq!(open(db).table_rows(table).unwrap().len(), n, "{db}: {table}");
    }
}

#[test]
fn every_page_has_a_role_and_no_conflicts() {
    for name in ["types.db", "big.db", "utf16.db", "page64k.db", "deleted.db", "wal.db"] {
        let db = open(name);
        let m = db.page_map();
        assert!(m.problems.is_empty(), "{name}: {:?}", m.problems);
        for p in 1..=db.header.page_count as usize {
            assert!(m.role[p].is_some(), "{name}: page {p} has no role");
        }
        for p in 1..=db.header.page_count {
            db.layout(p).unwrap_or_else(|e| panic!("{name}: layout of page {p}: {e:?}"));
        }
    }
}

#[test]
fn recovers_deleted_rows_and_a_dropped_table() {
    let c = open("deleted.db").carve();
    let messages = c.found.iter().filter(|f| f.table == "messages").count();
    assert!(messages > 50, "only {messages} deleted messages recovered");
    assert!(c.dropped_tables.iter().any(|d| d.original_name == "drafts"));
    assert!(c.found.iter().filter(|f| f.dropped).count() > 60);
}

#[test]
fn wal_history_has_the_right_shape() {
    let db = open("wal.db");
    let h = db.history().unwrap();
    assert!(h.problems.is_empty(), "{:?}", h.problems);
    let counts: Vec<usize> = h.transactions.iter().map(|t| t.changes.len()).collect();
    assert_eq!(counts, [3, 2, 4, 2, 40, 2, 26]);
    assert_eq!(h.transactions[3].created, ["tags"]);
    assert_eq!(h.transactions[5].dropped, ["tags"]);
    assert!(h.transactions[4].changes.iter().all(|c| c.op == "update"), "rows that moved pages must not show as insert/delete");
}

#[test]
fn diff_without_and_with_wal() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
    let before = Db::open(fs::read(format!("{dir}wal.db")).unwrap(), None).unwrap();
    let after = open("wal.db");
    let d = strata::diff::diff(&before, &after).unwrap();
    let notes = d.tables.iter().find(|t| t.table == "notes").unwrap();
    assert_eq!((notes.added.len(), notes.removed.len()), (2, 28));
}

#[test]
fn rejects_garbage() {
    assert!(Db::open(b"not a database".repeat(100), None).is_err());
    assert!(Db::open(Vec::new(), None).is_err());
}

#[test]
fn real_columns_read_back_as_reals() {
    // SQLite may store 0.0 or 2.0 in a REAL column as an integer; reading must give a real, as sqlite3 does.
    let db = open("types.db");
    let r = db.table("t").unwrap().columns().iter().position(|c| c.name == "r").unwrap();
    for row in db.table_rows("t").unwrap() {
        assert!(matches!(row.values[r], strata::Value::Real(_) | strata::Value::Null | strata::Value::Text(_) | strata::Value::Blob(_)), "{:?}", row.values[r]);
    }
}
