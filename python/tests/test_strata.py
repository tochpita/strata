"""Checks the Python package (and through it, the Rust engine) against Python's own sqlite3 module.

Run from the repository root after building the library:
    cargo build --release --lib
    STRATA_LIB=target/release/libstrata.so python -m unittest discover python/tests
"""

import json
import math
import os
import sqlite3
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, ".."))
import strata_sqlite as strata  # noqa: E402

FIX = os.path.join(HERE, "..", "..", "tests", "fixtures")
FIXTURES = ["types.db", "big.db", "utf16.db", "page64k.db", "deleted.db", "wal.db"]


def same(a, b):
    if isinstance(a, float) and isinstance(b, float):
        return (math.isnan(a) and math.isnan(b)) or a == b
    return type(a) is type(b) and a == b


class AgainstSqlite(unittest.TestCase):
    def test_tables_match_sqlite3(self):
        for name in FIXTURES:
            path = os.path.join(FIX, name)
            con = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
            con.text_factory = str
            with strata.open(path) as db:
                h = db.header
                self.assertEqual(h["pageSize"], con.execute("pragma page_size").fetchone()[0], name)
                self.assertEqual(h["pageCount"], con.execute("pragma page_count").fetchone()[0], name)
                for t in db.tables():
                    if t.startswith("sqlite_"):
                        continue
                    sql = next(o["sql"] for o in db.schema if o["name"] == t)
                    order = "" if "without rowid" in sql.lower() else " order by rowid"
                    want = [list(r) for r in con.execute(f'select * from "{t}"{order}')]
                    got = db.rows(t, as_dict=False)
                    self.assertEqual(len(got), len(want), f"{name}:{t}")
                    for g, w in zip(got, want):
                        self.assertEqual(len(g), len(w), f"{name}:{t}")
                        for x, y in zip(g, w):
                            self.assertTrue(same(x, y), f"{name}:{t}: {x!r} != {y!r}")
            con.close()

    def test_space_accounts_for_every_page(self):
        for name in FIXTURES:
            with strata.open(os.path.join(FIX, name)) as db:
                roles = db.page_roles()
                self.assertEqual(len(roles), db.header["pageCount"] + 1, name)
                unknown = [i for i, r in enumerate(roles) if i and r is None]
                self.assertEqual(unknown, [], name)
                self.assertEqual(db.space()["problems"], [], name)

    def test_page_bytes(self):
        path = os.path.join(FIX, "types.db")
        raw = open(path, "rb").read()
        with strata.open(path) as db:
            ps = db.header["pageSize"]
            self.assertEqual(db.page(1), raw[:ps])
            self.assertEqual(db.page(3), raw[2 * ps:3 * ps])
            with self.assertRaises(strata.StrataError):
                db.page(10 ** 6)

    def test_layout(self):
        with strata.open(os.path.join(FIX, "big.db")) as db:
            lay = db.layout(2)
            self.assertIn("regions", lay)
            self.assertTrue(lay["regions"])

    def test_not_sqlite(self):
        with self.assertRaises(strata.StrataError):
            strata.open(b"this is not a database" * 100)


class Recovery(unittest.TestCase):
    def test_deleted_rows_and_dropped_table(self):
        path = os.path.join(FIX, "deleted.db")
        exp = json.load(open(path + ".json"))
        raw = open(path, "rb").read()
        with strata.open(path) as db:
            found = db.recover()
            dropped = db.dropped_tables()
        got = {json.dumps(r["values"][1:]) for r in found if r["table"] == "messages"}
        survivors = [r for r in exp["deleted"] if r[2].encode() in raw]
        self.assertGreater(len(survivors), len(exp["deleted"]) // 2)
        missing = [r for r in survivors if json.dumps(r[1:]) not in got]
        self.assertEqual(missing, [])
        self.assertIn("drafts", [d["originalName"] for d in dropped])
        drafts = [r for r in found if r.get("dropped")]
        self.assertGreater(len(drafts), len(exp["dropped"]["rows"]) // 2)


class WriteAheadLog(unittest.TestCase):
    def test_wal_is_picked_up(self):
        path = os.path.join(FIX, "wal.db")
        exp = json.load(open(path + ".json"))
        with strata.open(path) as db:
            self.assertEqual(db.header["wal"]["transactions"], len(exp["history"]))
            self.assertEqual(len(db.rows("notes")), len(exp["tables"]["notes"]["rows"]))
        with strata.open(path, use_wal=False) as db:
            self.assertEqual(len(db.rows("notes")), exp["baseline"]["notes"])

    def test_history_matches_sqlite3(self):
        path = os.path.join(FIX, "wal.db")
        exp = json.load(open(path + ".json"))
        with strata.open(path) as db:
            txs = db.history()
        self.assertEqual(len(txs), len(exp["history"]))
        for tx, want in zip(txs, exp["history"]):
            key = lambda c: json.dumps(c, sort_keys=True)  # noqa: E731
            got = sorted(key([c["table"], c["op"], None if c["table"] == "settings" else c["rowid"], c["old"], c["new"]]) for c in tx["changes"])
            self.assertEqual(got, sorted(key(c) for c in want), f"transaction {tx['number']}")

    def test_diff_main_file_against_wal(self):
        path = os.path.join(FIX, "wal.db")
        with strata.open(path, use_wal=False) as before, strata.open(path) as after:
            d = before.diff(after)
        notes = next(t for t in d["tables"] if t["table"] == "notes")
        self.assertGreater(len(notes["removed"]), 0)
        self.assertGreater(len(notes["added"]), 0)


if __name__ == "__main__":
    unittest.main()
