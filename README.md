# Strata

**Open a SQLite file in your browser, down to the last byte. Recover deleted rows and dropped tables. Nothing is uploaded.**

### ▶ [Open Strata](https://tochpita.github.io/strata/) and drop a `.db` file on it, or click *Try the sample*

![Strata on a sample database: space breakdown, page map with a byte-level inspector, and recovered deleted rows](docs/demo.gif)

SQLite is the most widely deployed database in the world: in every phone, every browser, and countless apps. Strata reads its file format directly, with a from-scratch parser written in plain JavaScript (no sql.js, no WebAssembly), and shows you four things:

| | |
|---|---|
| **Recover** | Rows you deleted are usually still in the file. Strata carves them out of free space, rebuilds the parts SQLite overwrote, and finds **dropped tables**: their `CREATE TABLE` statement survives in free space too, so their rows come back with the right column names. |
| **Space** | Why is this database 2 GB? Every table and index, and how much of each is your data, b-tree overhead, or empty space; free pages that `VACUUM` would reclaim; plus plain-language notes. A visual [`sqlite3_analyzer`](https://sqlite.org/sqlanalyze.html). |
| **Pages** | A map of every page in the file, colored by owner. Click one for a hex dump where every byte is labelled: page header, cell pointers, each cell with its decoded record, freeblocks, unallocated space. Follow child pointers and overflow chains with a click. |
| **Browse** | Every table with virtual scrolling, filtering, CSV and JSON export, and a link from each row to the exact bytes where it is stored. |

It's read-only and runs entirely in your tab, so you can point it at files you'd never upload: app databases, browser history, a phone backup, a production snapshot.

## What it recovers

On the [sample database](samples/make_sample.py), someone "cleaned up" the bad reviews and dropped an import log. Strata finds:

- **732 deleted reviews**: every 1- and 2-star review that was deleted, with text, dates and ids of the book and customer
- **the dropped `import_log` table**: its schema from an old `sqlite_schema` entry, then all **1,200** of its rows from the free pages
- **385 previous versions of orders**: an `UPDATE` that grew each row left the old copy behind

On a 57 MB test database where a third of 400,000 rows were deleted, it recovered **133,330 of the 133,333** deleted rows in 2.4 s. The test suite holds it to this on databases written by SQLite itself: every deleted row whose bytes are still in the file must be recovered, and no row may be invented.

### How recovery works

When SQLite deletes a row, it marks the cell's bytes as free and links them into the page's *freeblock* list. With `secure_delete` off (the default in most builds), it doesn't erase them. The freeblock's 4-byte header overwrites the start of the cell: the payload length, the rowid, and the record's header-size byte. Sometimes it also overwrites the first serial type.

Strata scans freeblocks, the unallocated gap of every page, free pages, and the unused part of freelist trunk pages. At each byte offset it tries two readings:

1. **An intact record**: a header-size byte, serial types and values that decode cleanly. It then checks for the payload length and rowid just in front of the record, which confirm the cell structure.
2. **A record whose first 4 bytes were overwritten**: for each table, it rebuilds the header from the table's column count (and an INTEGER PRIMARY KEY is always stored as NULL). It then requires the values to look exactly like that table's rows: every column holds its declared kind of value, NULLs are few, and there's real text where text is expected.

Every table is scored and the best match wins, so a row isn't claimed by a lookalike table. Records that match no table, but whose cell structure checks out, are listed as rows of an *unknown table*. Recovered `sqlite_schema` rows reveal dropped tables; their definitions are parsed and the scan runs again with them included.

What can't be recovered: anything SQLite has since overwritten, files written with `PRAGMA secure_delete=ON`, and data that has already been vacuumed away.

## How the reader works

[`sqlite.js`](sqlite.js) is about 700 lines and implements the [file format](https://www.sqlite.org/fileformat2.html) directly:

- the 100-byte header, every page size from 512 B to 64 KiB, and reserved bytes per page
- table and index b-trees (interior and leaf pages), including WITHOUT ROWID tables
- the record format, every serial type, 64-bit integers as BigInt, and UTF-8 / UTF-16le / UTF-16be text
- payload spill onto overflow chains, using the exact local-size formula
- INTEGER PRIMARY KEY aliasing, and rows written before an `ALTER TABLE ADD COLUMN`
- the freelist (trunk and leaf pages), auto-vacuum pointer-map pages, and the lock-byte page
- byte accounting for every page: payload, overhead, unused. The tests require it to add up exactly.
- loop and bounds checks everywhere, so a corrupt file produces a message instead of a hang

## Tests

[Run them in your browser](https://tochpita.github.io/strata/tests/), or `node tests/node.js`. The fixtures in [`tests/fixtures`](tests/fixtures) are written by SQLite itself (Python's `sqlite3`, see [`make_fixtures.py`](tests/make_fixtures.py)), together with what SQLite reports they contain. The suite covers every serial type, 64-bit extremes, Unicode, quoted identifiers, ALTER TABLE, AUTOINCREMENT, multi-level b-trees, WITHOUT ROWID, UTF-16 with auto-vacuum on 512-byte pages, 64 KiB pages with overflow chains, and recovery of deleted rows and a dropped table. Every value must match what SQLite returns.

## Notes

- If the database has a `-wal` file next to it, the newest changes may live there until the next checkpoint. Strata reads the main file.
- Files over about 1.5 GB are too large for a browser tab.
- Virtual tables (FTS, R-tree) are listed. Their shadow tables are ordinary tables and can be browsed.

No dependencies, no build step. MIT licensed.
