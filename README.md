# Strata

**Read SQLite files down to the last byte. Recover deleted rows and dropped tables, replay the write-ahead log as a row-by-row history, and see exactly what fills the file.**

One engine written from scratch in Rust, three ways to use it:

| | |
|---|---|
| 🌐 **[Web app](https://tochpita.github.io/strata/)** | Drop a `.db` (and its `-wal`) on the page. The Rust engine runs in your tab as WebAssembly (340 KB); nothing is uploaded. |
| ⌨️ **CLI** | `strata app.db recover`, `strata app.db history`, `strata before.db diff after.db`. One static binary, no dependencies. |
| 🐍 **Python** | `import strata_sqlite as strata` for scripts, notebooks and forensic pipelines. |

### ▶ [Open Strata](https://tochpita.github.io/strata/) and drop a `.db` file on it, or click *Try the sample*

![Strata on a sample database: space breakdown, page map with a byte-level inspector, and recovered deleted rows](docs/demo.gif)

SQLite is the most widely deployed database in the world: in every phone, every browser, and countless apps. Strata doesn't use SQLite to read it. It parses the [file format](https://www.sqlite.org/fileformat2.html) itself, so it can show what SQLite hides: deleted data, old page versions, and every byte's purpose.

| | |
|---|---|
| **Recover** | Rows you deleted are usually still in the file. Strata carves them out of free space and old WAL frames, rebuilds the parts SQLite overwrote, and finds **dropped tables**: their `CREATE TABLE` statement survives in free space too, so their rows come back with the right column names. |
| **History** | In WAL mode, recent transactions live in `app.db-wal` until a checkpoint. Strata replays them one at a time and diffs every table they touched: *transaction 3 changed `email` of customer 230 from this to that; transaction 6 deleted these 3 rows*. Rows that merely moved between pages are not reported as changes. |
| **Space** | Why is this database 2 GB? Every table and index, and how much of each is your data, b-tree overhead, or empty space; free pages that `VACUUM` would reclaim; plus plain-language notes. A visual [`sqlite3_analyzer`](https://sqlite.org/sqlanalyze.html). |
| **Pages** | A map of every page in the file, colored by owner. Click one for a hex dump where every byte is labelled: page header, cell pointers, each cell with its decoded record, freeblocks, unallocated space. |
| **Browse / Diff** | Every table with filtering and CSV/JSON export, a link from each row to the bytes where it's stored, and a row-level diff of two databases. |

It's read-only, so you can point it at files you'd never upload or modify: app databases, browser history, a phone backup, a production snapshot.

## What it recovers

On the [sample database](samples/make_sample.py), someone "cleaned up" the bad reviews and dropped an import log. Strata finds:

- **735 deleted reviews**: the 1- and 2-star reviews someone deleted, plus three deleted in the WAL, with text, dates and ids of the book and customer
- **the dropped `import_log` table**: its schema from an old `sqlite_schema` entry, then all **1,200** of its rows from the free pages
- **392 previous versions of orders**: an `UPDATE` that grew each row left the old copy behind

Its last day of sales is still in `bookshop.db-wal`. The History tab shows it as 6 transactions: a new order with its two items, a customer's changed email address, a 10% price rise on 25 books, three deleted reviews, an order whose total was set to 0, and a customer removed together with their orders.

On a 57 MB test database where a third of 400,000 rows were deleted, it recovered **133,330 of the 133,333** deleted rows in 2.4 s. The test suite holds it to this on databases written by SQLite itself: every deleted row whose bytes are still in the file must be recovered, and no row may be invented.

### How recovery works

When SQLite deletes a row, it marks the cell's bytes as free and links them into the page's *freeblock* list. With `secure_delete` off (the default in most builds), it doesn't erase them. The freeblock's 4-byte header overwrites the start of the cell: the payload length, the rowid, and the record's header-size byte. Sometimes it also overwrites the first serial type.

Strata scans freeblocks, the unallocated gap of every page, free pages, and the unused part of freelist trunk pages. At each byte offset it tries two readings:

1. **An intact record**: a header-size byte, serial types and values that decode cleanly. It then checks for the payload length and rowid just in front of the record, which confirm the cell structure.
2. **A record whose first 4 bytes were overwritten**: for each table, it rebuilds the header from the table's column count (and an INTEGER PRIMARY KEY is always stored as NULL). It then requires the values to look exactly like that table's rows: every column holds its declared kind of value, NULLs are few, and there's real text where text is expected.

Every table is scored and the best match wins, so a row isn't claimed by a lookalike table. Records that match no table, but whose cell structure checks out, are listed as rows of an *unknown table*. Recovered `sqlite_schema` rows reveal dropped tables; their definitions are parsed and the scan runs again with them included.

What can't be recovered: anything SQLite has since overwritten, files written with `PRAGMA secure_delete=ON`, and data that has already been vacuumed away.

## Command line

```
cargo install --git https://github.com/tochpita/strata
```

or download a binary for Linux, macOS or Windows from [Releases](https://github.com/tochpita/strata/releases).

```
strata app.db                       # header, tables, WAL summary
strata app.db space                 # what takes up the file
strata app.db recover               # deleted rows, old versions, dropped tables
strata app.db recover --csv out/    # one CSV per table
strata app.db history               # every transaction in app.db-wal, row by row
strata before.db diff after.db      # added / removed / changed rows per table
strata app.db dump users --json     # a table as CSV or JSON
strata app.db page 7                # one page, region by region
```

`app.db-wal` is used automatically when it exists (`--wal <file>` to pick one, `--no-wal` to ignore it). Every command takes `--json`.

## Python

Wheels with the engine bundled are attached to each [release](https://github.com/tochpita/strata/releases) (`pip install strata_sqlite-….whl`). No dependencies.

```python
import strata_sqlite as strata

with strata.open("app.db") as db:              # app.db-wal is picked up automatically
    db.tables()                                # ['users', 'messages', ...]
    db.rows("users")                           # [{'id': 1, 'name': 'Ada', ...}, ...]
    for r in db.recover():                     # deleted rows, old versions, dropped tables
        print(r["table"], r["values"], r["where"])
    for tx in db.history():                    # transactions in the write-ahead log
        for c in tx["changes"]:
            print(tx["number"], c["op"], c["table"], c["old"], "->", c["new"])
    db.space()                                 # bytes per table and index
    db.layout(7)                               # every byte region of page 7
    db.page(1)                                 # raw page bytes

with strata.open("app.db", use_wal=False) as before, strata.open("app.db") as after:
    before.diff(after)                         # what the WAL would change
```

## How it works

The engine ([`src/`](src)) is about 3,500 lines of Rust with no dependencies:

| file | |
|---|---|
| [`format.rs`](src/format.rs) | header, b-tree pages, cells, varints, records and serial types, overflow chains with the exact local-size formula, UTF-8/16 text |
| [`schema.rs`](src/schema.rs) | a small `CREATE TABLE` parser: columns, declared types and affinity, INTEGER PRIMARY KEY, WITHOUT ROWID primary keys |
| [`map.rs`](src/map.rs) | the owner and role of every page (b-tree, overflow, freelist, pointer map, lock page) and byte accounting that must add up exactly |
| [`carve.rs`](src/carve.rs) | record carving in free space and WAL frames (below) |
| [`wal.rs`](src/wal.rs) | WAL parsing: checksums chained across frames, salts, commit frames; committed, uncommitted and stale frames |
| [`history.rs`](src/history.rs) | replays the WAL one transaction at a time over a page overlay, and diffs only the tables whose pages it touched |
| [`ffi.rs`](src/ffi.rs) | a C ABI used by both the WebAssembly build ([`strata.js`](strata.js)) and the Python package (ctypes) |

It handles every page size from 512 B to 64 KiB, reserved bytes per page, WITHOUT ROWID tables, 64-bit integers, UTF-16le/be databases, rows written before an `ALTER TABLE ADD COLUMN`, auto-vacuum pointer maps and the lock-byte page. Every read is bounds-checked and every chain is loop-checked, so a corrupt file produces a message, not a crash or a hang.

## Tests

The fixtures in [`tests/fixtures`](tests/fixtures) are written by SQLite itself (Python's `sqlite3`, see [`make_fixtures.py`](tests/make_fixtures.py)), together with what SQLite reports they contain. They cover every serial type, 64-bit extremes, Unicode, quoted identifiers, ALTER TABLE, AUTOINCREMENT, multi-level b-trees, WITHOUT ROWID, UTF-16 with auto-vacuum on 512-byte pages, 64 KiB pages with overflow chains, deleted rows, a dropped table, and a WAL with seven transactions whose row-level changes were recorded by SQLite after each commit.

- **WebAssembly**: [run them in your browser](https://tochpita.github.io/strata/tests/) (42 tests), or `node tests/node.js`. Every value must match SQLite's.
- **Python**: [`python/tests`](python/tests) opens every fixture with both Strata and `sqlite3` and compares every value.
- **Rust**: `cargo test`.

[CI](.github/workflows/ci.yml) runs all three on Linux, macOS and Windows.

## Notes

- Without its `-wal` file, a WAL-mode database shows its state as of the last checkpoint. Open both to see the latest.
- Files over about 1.5 GB are too large for a browser tab; use the CLI or Python for those.
- Virtual tables (FTS, R-tree) are listed. Their shadow tables are ordinary tables and can be browsed.

No dependencies. MIT licensed.
