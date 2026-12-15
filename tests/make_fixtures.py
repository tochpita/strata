"""Builds the SQLite test databases and, for each, the expected contents as JSON (via Python's sqlite3).
Run from tests/: python make_fixtures.py"""
import sqlite3, json, os, random, base64, math
random.seed(42)
OUT = "fixtures"
def enc(v):
    if isinstance(v, bytes): return {"blob": base64.b64encode(v).decode()}
    if isinstance(v, int) and abs(v) > 2**53: return {"int": str(v)}
    if isinstance(v, float) and (math.isinf(v) or math.isnan(v)): return {"float": repr(v)}
    return v
def dump(path, db):
    con = sqlite3.connect(db)
    if con.execute("pragma encoding").fetchone()[0] != "UTF-8": con.text_factory = str
    exp = {"page_size": con.execute("pragma page_size").fetchone()[0],
           "page_count": con.execute("pragma page_count").fetchone()[0],
           "freelist_count": con.execute("pragma freelist_count").fetchone()[0],
           "encoding": con.execute("pragma encoding").fetchone()[0],
           "user_version": con.execute("pragma user_version").fetchone()[0],
           "objects": [], "tables": {}}
    for typ, name, tbl, root, sql in con.execute("select type, name, tbl_name, rootpage, sql from sqlite_schema order by rowid"):
        exp["objects"].append({"type": typ, "name": name, "tbl_name": tbl, "rootpage": root, "sql": sql})
        if typ == "table" and not name.startswith("sqlite_"):
            wr = "without rowid" in (sql or "").lower()
            cols = [r[1] for r in con.execute(f'pragma table_info("{name}")')]
            q = f'select {"" if wr else "rowid, "}{", ".join('"' + c.replace('"', '""') + '"' for c in cols)} from "{name}"' + ("" if wr else " order by rowid")
            rows = [[enc(v) for v in r] for r in con.execute(q)]
            exp["tables"][name] = {"columns": cols, "rowid": not wr, "rows": rows}
        if typ == "table" and name == "sqlite_sequence":
            exp["tables"][name] = {"columns": ["name", "seq"], "rowid": True, "rows": [list(r) for r in con.execute("select rowid, name, seq from sqlite_sequence order by rowid")]}
    con.close()
    json.dump(exp, open(path, "w"), indent=0)
def fresh(name, page_size=4096, encoding=None, autovacuum=0):
    p = os.path.join(OUT, name)
    for s in ("", "-wal", "-journal"):
        if os.path.exists(p + s): os.remove(p + s)
    con = sqlite3.connect(p)
    con.execute(f"pragma page_size={page_size}")
    if encoding: con.execute(f"pragma encoding='{encoding}'")
    con.execute(f"pragma auto_vacuum={autovacuum}")
    return p, con
words = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau upsilon phi chi psi omega".split()

# 1. types: every serial type, an INTEGER PRIMARY KEY alias, ALTER TABLE ADD COLUMN, overflow, unicode
p, con = fresh("types.db")
con.execute("create table t (id integer primary key, i, r real, s text, b blob, n)")
vals = [0, 1, -1, 127, -128, 128, 32767, -32768, 32768, 8388607, -8388608, 8388608, 2147483647, -2147483648, 2147483648,
        140737488355327, -140737488355328, 140737488355328, 9223372036854775807, -9223372036854775808]
for k, v in enumerate(vals):
    con.execute("insert into t (i, r, s, b, n) values (?, ?, ?, ?, ?)", (v, v / 3 if v else 0.5, f"row {k} ✓ ünïcödé 漢字 🙂", bytes([k % 256]) * (k + 1), None))
con.execute("insert into t (i, r, s, b, n) values (?, ?, ?, ?, ?)", (1.5, float("inf"), "", b"", None))
con.execute("insert into t (i, r, s, b, n) values (?, ?, ?, ?, ?)", ("text in int col", -0.0, "x" * 10000, os.urandom(50000), 7))
con.execute("insert into t (id, i, s) values (1000000, 42, 'big rowid')")
con.execute("alter table t add column added text")
con.execute("insert into t (i, s, added) values (1, 'after alter', 'new col')")
con.execute('create table "odd name" ([weird col] int, `back tick` text, "quoted ""col""" text, plain)')
con.execute('insert into "odd name" values (1, ?, ?, ?)', ("a,b", "c(d)", "e"))
con.execute("create table seq (id integer primary key autoincrement, v)")
con.executemany("insert into seq (v) values (?)", [(w,) for w in words[:5]])
con.commit(); con.close(); dump(p + ".json", p)

# 2. big: multi-level table and index b-trees, without rowid table, deletes producing free pages and freeblocks
p, con = fresh("big.db", page_size=1024)
con.execute("create table people (id integer primary key, name text not null, email text, age int, bio text)")
con.execute("create index people_email on people(email)")
con.execute("create index people_age_name on people(age, name)")
rows = []
for k in range(2500):
    n = f"{random.choice(words).title()} {random.choice(words).title()}son"
    rows.append((n, f"{n.split()[0].lower()}{k}@example.com", random.randint(18, 90), " ".join(random.choices(words, k=random.randint(0, 25)))))
con.executemany("insert into people (name, email, age, bio) values (?, ?, ?, ?)", rows)
con.execute("create table kv (k text primary key, v blob) without rowid")
con.executemany("insert into kv values (?, ?)", [(f"key{k:05d}", os.urandom(random.randint(0, 300))) for k in range(600)])
con.execute("create table scratch (x)")
con.executemany("insert into scratch values (?)", [(os.urandom(200),) for _ in range(400)])
con.commit()
con.execute("drop table scratch")
con.execute("delete from people where id % 7 = 0")
con.execute("pragma user_version = 31337")
con.commit(); con.close(); dump(p + ".json", p)

# 3. utf16 + autovacuum (pointer-map pages) + 512-byte pages
p, con = fresh("utf16.db", page_size=512, encoding="UTF-16le", autovacuum=1)
con.execute("create table notes (id integer primary key, title text, body text)")
con.executemany("insert into notes (title, body) values (?, ?)", [(f"note {k} — ñ 日本", "lorem ipsum " * random.randint(0, 50)) for k in range(200)])
con.execute("create index notes_title on notes(title)")
con.commit(); con.close(); dump(p + ".json", p)

# 4. big pages (64 KiB, the page-size-field-is-1 case)
p, con = fresh("page64k.db", page_size=65536)
con.execute("create table blobs (id integer primary key, data blob)")
con.executemany("insert into blobs (data) values (?)", [(os.urandom(n),) for n in (0, 10, 1000, 65000, 70000, 140000, 300)])
con.commit(); con.close(); dump(p + ".json", p)

# 5. forensics: rows deleted with secure_delete off, to be recovered from free space
p, con = fresh("deleted.db")
con.execute("pragma secure_delete = off")
con.execute("create table messages (id integer primary key, sender text, body text, sent_at int)")
msgs = [(random.choice(["ana", "ben", "chloe", "dev"]), f"message number {k}: " + " ".join(random.choices(words, k=8)), 1700000000 + k * 60) for k in range(400)]
con.executemany("insert into messages (sender, body, sent_at) values (?, ?, ?)", msgs)
con.execute("create table drafts (id integer primary key, subject text, body text)")
drafts = [(f"draft {k}: {random.choice(words)}", " ".join(random.choices(words, k=12))) for k in range(120)]
con.executemany("insert into drafts (subject, body) values (?, ?)", drafts)
con.commit()
con.execute("drop table drafts")
con.commit()
deleted = [r for r in con.execute("select id, sender, body, sent_at from messages where id % 5 = 0 or id > 350")]
con.execute("delete from messages where id % 5 = 0 or id > 350")
con.commit(); con.close(); dump(p + ".json", p)
d = json.load(open(p + ".json")); d["deleted"] = [list(r) for r in deleted]; d["dropped"] = {"name": "drafts", "rows": [[k + 1, a, b] for k, (a, b) in enumerate(drafts)]}; json.dump(d, open(p + ".json", "w"), indent=0)
for f in sorted(os.listdir(OUT)): print(f, os.path.getsize(os.path.join(OUT, f)))
