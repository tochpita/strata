// Shared test runner for the browser (tests/index.html) and Node (`node tests/node.js`).
// load(name) returns a Promise of { db: Uint8Array, expected: object } for a fixture in tests/fixtures.
async function runStrataTests(S, load) {
  const results = [];
  const test = async (name, fn) => {
    try { const d = await fn(); results.push({ name, ok: d === undefined || d === true, detail: d === undefined || d === true ? "" : String(d) }); }
    catch (e) { results.push({ name, ok: false, detail: "threw: " + (e && e.stack ? e.stack.split("\n").slice(0, 2).join(" ") : e) }); }
  };
  const b64 = (s) => (typeof atob === "function" ? Uint8Array.from(atob(s), (c) => c.charCodeAt(0)) : new Uint8Array(Buffer.from(s, "base64")));
  // Compare a decoded value to the JSON encoding written by make_fixtures.py.
  const same = (got, exp) => {
    if (exp && typeof exp === "object" && "blob" in exp) {
      const e = b64(exp.blob);
      return got instanceof Uint8Array && got.length === e.length && got.every((x, i) => x === e[i]);
    }
    if (exp && typeof exp === "object" && "int" in exp) return String(got) === exp.int;
    if (exp && typeof exp === "object" && "float" in exp) return String(got) === { inf: "Infinity", "-inf": "-Infinity", nan: "NaN" }[exp.float];
    if (typeof got === "bigint") return String(got) === String(exp);
    if (typeof exp === "number" && typeof got === "number") return got === exp || Math.abs(got - exp) <= Math.abs(exp) * 1e-15;
    return got === exp;
  };
  const show = (v) => (v instanceof Uint8Array ? `blob(${v.length})` : typeof v === "bigint" ? v + "n" : JSON.stringify(v));

  await test("varints: 1 to 9 bytes, including 64-bit extremes", () => {
    const cases = [[[0x00], 0], [[0x7f], 127], [[0x81, 0x00], 128], [[0xff, 0x7f], 16383], [[0x81, 0x80, 0x00], 16384],
      [[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff], -1n], [[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01], 1]];
    for (const [bytes, want] of cases) {
      const [v, n] = S.varint(Uint8Array.from(bytes), 0);
      const w = typeof want === "bigint" ? Number(want) : want;
      if (v !== w || n !== bytes.length) return `${bytes} → ${v} (${n} bytes), wanted ${w}`;
    }
  });
  await test("rejects files that are not SQLite", () => {
    try { S.open(new TextEncoder().encode("hello, this is not a database at all, but it is long enough to have a header....................................")); return "no error"; }
    catch (e) { return e instanceof S.StrataError || e.message; }
  });

  for (const name of ["types.db", "big.db", "utf16.db", "page64k.db", "deleted.db", "wal.db"]) {
    let fx;
    try { fx = await load(name); } catch (e) { await test(`${name}: load fixture`, () => { throw e; }); continue; }
    const db = S.open(fx.db, fx.wal), E = fx.expected;
    await test(`${name}: header (page size ${E.page_size}, ${E.page_count} pages, ${E.encoding})`, () => {
      const h = db.header;
      if (h.pageSize !== E.page_size || h.pageCount !== E.page_count || h.encoding !== E.encoding || h.freelistCount !== E.freelist_count || h.userVersion !== E.user_version)
        return JSON.stringify({ pageSize: h.pageSize, pageCount: h.pageCount, encoding: h.encoding, free: h.freelistCount, uv: h.userVersion });
    });
    await test(`${name}: schema (${E.objects.length} objects)`, () => {
      const got = db.schema.map((o) => [o.type, o.name, o.tbl_name, o.rootpage, o.sql]);
      const exp = E.objects.map((o) => [o.type, o.name, o.tbl_name, o.rootpage, o.sql]);
      return JSON.stringify(got) === JSON.stringify(exp) || `got ${JSON.stringify(got).slice(0, 300)}`;
    });
    for (const [tname, T] of Object.entries(E.tables)) {
      await test(`${name}: table ${JSON.stringify(tname)}, ${T.rows.length} rows match sqlite3 exactly`, () => {
        const t = db.schema.find((o) => o.name === tname);
        if (tname !== "sqlite_sequence" && JSON.stringify(t.columns.map((c) => c.name)) !== JSON.stringify(T.columns)) return `columns ${JSON.stringify(t.columns.map((c) => c.name))}`;
        let got = [...db.tableRows(tname)].map((r) => (T.rowid ? [r.rowid, ...r.values] : r.values));
        if (!T.rowid) {
          // WITHOUT ROWID: sqlite3 returns primary-key order, as do we; compare directly.
        }
        if (got.length !== T.rows.length) return `${got.length} rows, wanted ${T.rows.length}`;
        for (let i = 0; i < got.length; i++)
          for (let j = 0; j < T.rows[i].length; j++)
            if (!same(got[i][j], T.rows[i][j])) return `row ${i} col ${j}: ${show(got[i][j])} ≠ ${JSON.stringify(T.rows[i][j]).slice(0, 80)}`;
      });
    }
    await test(`${name}: every page accounted for, bytes add up`, () => {
      const m = db.pageMap();
      if (m.problems.length) return m.problems.join("; ");
      const byRole = {};
      for (let n = 1; n <= db.header.pageCount; n++) byRole[m.role[n]] = (byRole[m.role[n]] || 0) + 1;
      if (byRole.unreferenced) return `${byRole.unreferenced} unreferenced pages: ${JSON.stringify(byRole)}`;
      if (m.free.pages !== E.freelist_count) return `freelist ${m.free.pages} vs ${E.freelist_count}`;
      const total = m.objects.reduce((a, o) => a + o.pages, 0) + m.free.pages + m.ptrmap + m.lock;
      if (total !== db.header.pageCount) return `pages add to ${total}, file has ${db.header.pageCount}`;
      for (const o of m.objects) {
        const sum = o.payload + o.overhead + o.unused;
        if (sum !== o.pages * db.header.pageSize) return `${o.name}: payload+overhead+unused = ${sum}, pages×size = ${o.pages * db.header.pageSize}`;
      }
    });
    await test(`${name}: every page lays out into non-overlapping regions`, () => {
      for (let n = 1; n <= db.header.pageCount; n++) {
        const L = db.layout(n);
        let end = 0;
        for (const r of L.regions) { if (r.from < end) return `page ${n}: ${r.label} starts at ${r.from}, previous ended at ${end}`; end = r.to; }
        if (end > db.header.pageSize) return `page ${n} regions run past the page`;
      }
    });
    if (E.deleted) {
      await test(`${name}: carving recovers every deleted row still in the file, invents none`, () => {
        // Some deleted rows are truly gone (SQLite reused their space). Every row whose text still exists
        // somewhere in the file must be recovered, and nothing may be invented.
        const latin = Array.from(fx.db, (x) => String.fromCharCode(x)).join("");
        const utf8 = (s) => Array.from(new TextEncoder().encode(s), (x) => String.fromCharCode(x)).join("");
        const recoverable = E.deleted.filter((r) => latin.includes(utf8(r[2])));
        const carved = db.carve().filter((c) => c.table === "messages");
        const live = new Set(E.tables.messages.rows.map((r) => JSON.stringify(r.slice(1))));
        const want = new Set(E.deleted.map((r) => JSON.stringify(r.slice(1))));
        const got = new Set(carved.map((c) => JSON.stringify(c.values.slice(1))));
        const missed = recoverable.filter((r) => !got.has(JSON.stringify(r.slice(1))));
        const bogus = [...got].filter((g) => !want.has(g) && !live.has(g));
        if (recoverable.length < E.deleted.length * 0.5) return `fixture problem: only ${recoverable.length} deleted rows survive in the file`;
        if (missed.length) return `missed ${missed.length} of ${recoverable.length} recoverable rows, e.g. id ${missed[0][0]}`;
        if (bogus.length) return `${bogus.length} carved records are neither deleted nor live, e.g. ${bogus[0].slice(0, 120)}`;
        return true;
      });
    }
    if (E.dropped) {
      await test(`${name}: a dropped table's definition and its rows are recovered`, () => {
        const carved = db.carve();
        const d = (carved.droppedTables || []).find((x) => x.originalName === E.dropped.name);
        if (!d) return `dropped table not found; got ${JSON.stringify((carved.droppedTables || []).map((x) => x.originalName))}`;
        if (JSON.stringify(d.columns.map((c) => c.name)) !== '["id","subject","body"]') return `columns ${JSON.stringify(d.columns)}`;
        const latin = Array.from(fx.db, (x) => String.fromCharCode(x)).join("");
        const utf8 = (s) => Array.from(new TextEncoder().encode(s), (x) => String.fromCharCode(x)).join("");
        const recoverable = E.dropped.rows.filter((r) => latin.includes(utf8(r[2])));
        const got = new Set(carved.filter((c) => c.table === d.name).map((c) => JSON.stringify(c.values.slice(1))));
        const missed = recoverable.filter((r) => !got.has(JSON.stringify(r.slice(1))));
        if (recoverable.length < E.dropped.rows.length * 0.5) return `fixture problem: only ${recoverable.length} rows survive`;
        if (missed.length) return `missed ${missed.length} of ${recoverable.length}, e.g. ${JSON.stringify(missed[0])}`;
        const wrong = carved.filter((c) => c.table === "messages" && E.dropped.rows.some((r) => r[2] === c.values[2]));
        if (wrong.length) return `${wrong.length} dropped rows were attributed to messages`;
      });
    }
    if (E.history) {
      await test(`${name}: without its WAL, the main file holds the older state`, () => {
        const base = S.open(fx.db);
        for (const [t, n] of Object.entries(E.baseline)) { const got = [...base.tableRows(t)].length; if (got !== n) return `${t}: ${got} rows, wanted ${n}`; }
        base.close();
      });
      await test(`${name}: WAL replayed as ${E.history.length} transactions; every row change matches sqlite3`, () => {
        const h = db.history();
        if (h.problems.length) return h.problems.join("; ");
        if (h.transactions.length !== E.history.length) return `${h.transactions.length} transactions, wanted ${E.history.length}`;
        const key = (c) => JSON.stringify(c, (k, v) => (typeof v === "bigint" ? String(v) : v));
        for (let i = 0; i < E.history.length; i++) {
          const got = h.transactions[i].changes.map((c) => key([c.table, c.op, c.table === "settings" ? null : c.rowid, c.old, c.new])).sort();
          const want = E.history[i].map((c) => key(c)).sort();
          if (got.length !== want.length) return `transaction ${i + 1}: ${got.length} changes, wanted ${want.length}: got ${got.slice(0, 3).join(" ")}`;
          for (let j = 0; j < got.length; j++) if (got[j] !== want[j]) return `transaction ${i + 1}: ${got[j].slice(0, 150)} ≠ ${want[j].slice(0, 150)}`;
        }
      });
      await test(`${name}: diff between the main file and the WAL-applied database is the net change`, () => {
        const net = {};
        for (const tx of E.history) for (const [t, op, rid, o, n] of tx) {
          const k = t + "|" + (rid ?? JSON.stringify(o || n).slice(0, 12));
          if (!(k in net)) net[k] = { t, old: o, new: n }; else net[k].new = n;
        }
        const want = {};
        for (const { t, old, new: nw } of Object.values(net)) {
          const w = (want[t] = want[t] || { added: 0, removed: 0, changed: 0 });
          if (!old && nw) w.added++; else if (old && !nw) w.removed++; else if (old && nw && JSON.stringify(old) !== JSON.stringify(nw)) w.changed++;
        }
        const base = S.open(fx.db);
        const d = base.diff(db);
        base.close();
        for (const t of d.tables) {
          const w = want[t.table] || { added: 0, removed: 0, changed: 0 };
          const g = { added: t.added.length, removed: t.removed.length, changed: t.changed.length };
          if (JSON.stringify(g) !== JSON.stringify(w)) return `${t.table}: ${JSON.stringify(g)}, wanted ${JSON.stringify(w)}`;
        }
        if (d.onlyInA.length || d.onlyInB.length) return `tables only on one side: ${d.onlyInA} / ${d.onlyInB}`;
      });
    }
  }
  return results;
}
if (typeof module !== "undefined" && module.exports) module.exports = runStrataTests;
