# strata-sqlite (Python)

Python bindings for [Strata](https://github.com/tochpita/strata): read SQLite files down to the last byte.
The engine is Strata's Rust core, bundled as a shared library; no other dependencies. Read-only.

```python
import strata_sqlite as strata

with strata.open("app.db") as db:              # app.db-wal is picked up automatically
    print(db.tables())
    for r in db.recover():                     # deleted rows, old row versions, dropped tables
        print(r["table"], r["values"], r["where"])
    for tx in db.history():                    # transactions still in the write-ahead log
        for c in tx["changes"]:
            print(tx["number"], c["op"], c["table"], c["old"], "->", c["new"])
```

See the [main README](https://github.com/tochpita/strata#python) for the full API.
