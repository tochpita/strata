"""Strata for Python: read SQLite files down to the last byte.

Recover deleted rows and dropped tables, replay the write-ahead log as row-level history, see what takes up
space, and compare two databases. The engine is Strata's Rust core (a shared library bundled in the wheel);
this module talks to it with ctypes. No other dependencies. Read-only: it never writes to a database.

    import strata_sqlite as strata

    db = strata.open("app.db")              # picks up app.db-wal if it exists
    db.tables()                             # ['users', 'messages', ...]
    db.rows("users")                        # [{'id': 1, 'name': 'Ada', ...}, ...]
    for r in db.recover():                  # deleted rows, old versions, dropped tables
        print(r["table"], r["values"], r["where"])
    for tx in db.history():                 # transactions in the WAL
        for c in tx["changes"]:
            print(tx["number"], c["op"], c["table"], c["old"], c["new"])
"""

import ctypes
import json
import os
import sys

__all__ = ["open", "Database", "StrataError"]
__version__ = "0.2.1"


class StrataError(Exception):
    """The file isn't a SQLite database, is corrupt in a way Strata can't read past, or a request failed."""


def _lib_path():
    env = os.environ.get("STRATA_LIB")
    if env:
        return env
    here = os.path.dirname(os.path.abspath(__file__))
    names = {"win32": ["strata.dll"], "darwin": ["libstrata.dylib"]}.get(sys.platform, ["libstrata.so"])
    for n in names:
        p = os.path.join(here, n)
        if os.path.exists(p):
            return p
    raise StrataError(
        "The Strata engine library was not found next to this module. Install a wheel for your platform, "
        "or build it with `cargo build --release --lib` and set STRATA_LIB to target/release/" + names[0] + "."
    )


_lib = None


def _load():
    global _lib
    if _lib is None:
        lib = ctypes.CDLL(_lib_path())
        lib.strata_alloc.argtypes = [ctypes.c_size_t]
        lib.strata_alloc.restype = ctypes.c_void_p
        lib.strata_free.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
        lib.strata_open.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_size_t]
        lib.strata_open.restype = ctypes.c_uint32
        lib.strata_close.argtypes = [ctypes.c_uint32]
        lib.strata_query.argtypes = [ctypes.c_uint32, ctypes.c_char_p, ctypes.c_size_t]
        lib.strata_query.restype = ctypes.c_void_p
        lib.strata_result_len.restype = ctypes.c_size_t
        lib.strata_error.restype = ctypes.c_void_p
        lib.strata_error_len.restype = ctypes.c_size_t
        lib.strata_page.argtypes = [ctypes.c_uint32, ctypes.c_uint32]
        lib.strata_page.restype = ctypes.c_void_p
        _lib = lib
    return _lib


def _error(lib):
    return ctypes.string_at(lib.strata_error(), lib.strata_error_len()).decode("utf-8", "replace")


def _revive(obj):
    # {"int": "…"} → int, {"blob": "hex"} → bytes, {"real": "inf"} → float
    if len(obj) == 1:
        (k, v), = obj.items()
        if k == "int":
            return int(v)
        if k == "blob":
            return bytes.fromhex(v)
        if k == "real":
            return float(v)
    return obj


def _query(handle, req):
    lib = _load()
    b = req.encode("utf-8")
    p = lib.strata_query(handle, b, len(b))
    if not p:
        raise StrataError(_error(lib))
    return json.loads(ctypes.string_at(p, lib.strata_result_len()).decode("utf-8"), object_hook=_revive)


def _read(src):
    if isinstance(src, (bytes, bytearray, memoryview)):
        return bytes(src)
    with builtins_open(os.fspath(src), "rb") as f:
        return f.read()


builtins_open = open


def open(path, wal=None, use_wal=True):  # noqa: A001 (mirrors sqlite3.connect / builtins.open)
    """Open a database file (path or bytes). `wal`: path or bytes of the write-ahead log; by default
    `<path>-wal` is used when it exists. `use_wal=False` reads the main file only."""
    data = _read(path)
    wal_data = None
    if use_wal:
        if wal is not None:
            wal_data = _read(wal)
        elif not isinstance(path, (bytes, bytearray, memoryview)) and os.path.exists(os.fspath(path) + "-wal"):
            wal_data = _read(os.fspath(path) + "-wal")
    lib = _load()
    h = lib.strata_open(data, len(data), wal_data, len(wal_data) if wal_data else 0)
    if not h:
        raise StrataError(_error(lib))
    return Database(h)


class Database:
    """An open database. Use as a context manager, or call close()."""

    def __init__(self, handle):
        self._h = handle
        self.header = _query(handle, "header")
        self.schema = _query(handle, "schema")

    # ── basics
    def tables(self):
        """Names of ordinary tables."""
        return [o["name"] for o in self.schema if o["type"] == "table"]

    def columns(self, table):
        for o in self.schema:
            if o["type"] == "table" and o["name"] == table:
                return [c["name"] for c in (o["columns"] or [])]
        raise StrataError(f"No table named {table}.")

    def rows(self, table, as_dict=True):
        """Every row of a table, in rowid order (primary key order for WITHOUT ROWID tables)."""
        r = _query(self._h, "rows\t" + table)
        if not as_dict:
            return [values for _, _, _, values in r["rows"]]
        cols = r["columns"]
        return [dict(zip(cols, values)) for _, _, _, values in r["rows"]]

    def rows_with_location(self, table):
        """[(rowid, page, offset, values)]: where each row's cell is stored in the file."""
        return [tuple(x) for x in _query(self._h, "rows\t" + table)["rows"]]

    # ── forensics
    def recover(self):
        """Records carved out of free space: deleted rows, old versions of updated rows, rows of dropped tables.
        Each: {table, values, rowid, page, offset, where, rebuilt, dropped, unknown}."""
        return _query(self._h, "carve")["found"]

    def dropped_tables(self):
        """Tables that were dropped but whose CREATE TABLE statement survives in free space."""
        return _query(self._h, "carve")["droppedTables"]

    def history(self):
        """Transactions in the write-ahead log, each with row-level changes:
        {number, frames, pages, tables, created, dropped, changes: [{table, op, rowid, old, new}]}."""
        return _query(self._h, "history")["transactions"]

    def wal_frames(self):
        return _query(self._h, "walframes")

    # ── structure
    def space(self):
        """Per table and index: pages, payload, overhead and unused bytes; plus free pages."""
        m = _query(self._h, "pagemap")
        return {"objects": m["objects"], "free": m["free"], "problems": m["problems"]}

    def page_roles(self):
        """Role of every page ("table leaf", "overflow", "freelist leaf", ...), indexed by page number."""
        return _query(self._h, "pagemap")["role"]

    def layout(self, page):
        """Byte regions of one page: header, cell pointers, each cell with its decoded record, freeblocks."""
        return _query(self._h, f"layout\t{int(page)}")

    def page(self, n):
        """The raw bytes of page n (with the WAL applied)."""
        lib = _load()
        p = lib.strata_page(self._h, int(n))
        if not p:
            raise StrataError(f"Page {n} is outside the file.")
        return ctypes.string_at(p, self.header["pageSize"])

    def diff(self, other):
        """Compare with another Database: {onlyInA, onlyInB, tables: [{table, added, removed, changed, ...}]}."""
        return _query(self._h, f"diff\t{other._h}")

    # ── lifecycle
    def close(self):
        if self._h:
            _load().strata_close(self._h)
            self._h = 0

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()

    def __del__(self):
        try:
            self.close()
        except Exception:
            pass

    def __repr__(self):
        h = self.header
        return f"<strata.Database {h['pageCount']} pages × {h['pageSize']} B, {len(self.tables())} tables>"
