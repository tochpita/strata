/*
 * Strata: a from-scratch reader for the SQLite 3 file format (https://www.sqlite.org/fileformat2.html).
 *
 * Reads the 100-byte header, the schema, table and index b-trees, overflow chains, the freelist and
 * pointer-map pages; decodes records in UTF-8 and UTF-16; accounts for every byte of every page (who owns
 * it, how much is payload, how much is unused); and carves deleted records out of free space.
 * No dependencies, no SQL engine. Runs in browsers and Node. Read-only: it never writes to the file.
 */
function StrataFactory() {
  "use strict";

  const PAGE_TYPES = { 2: "index interior", 5: "table interior", 10: "index leaf", 13: "table leaf" };

  class StrataError extends Error {}

  // Varint: 1–9 bytes, big-endian, 7 bits per byte with the high bit as "more"; the 9th byte gives 8 bits.
  // Values above 2^53 are returned as BigInt so 64-bit rowids and integers survive exactly.
  function varint(b, off) {
    let v = 0;
    for (let i = 0; i < 8; i++) {
      const x = b[off + i];
      if (v < 2 ** 45) v = v * 128 + (x & 0x7f);
      else return varintBig(b, off);
      if (!(x & 0x80)) return [v, i + 1];
    }
    if (v < 2 ** 45) { v = v * 256 + b[off + 8]; return [v, 9]; }
    return varintBig(b, off);
  }
  function varintBig(b, off) {
    let v = 0n;
    for (let i = 0; i < 8; i++) {
      const x = b[off + i];
      v = (v << 7n) | BigInt(x & 0x7f);
      if (!(x & 0x80)) return [norm(BigInt.asIntN(64, v)), i + 1];
    }
    v = (v << 8n) | BigInt(b[off + 8]);
    return [norm(BigInt.asIntN(64, v)), 9];
  }
  const norm = (big) => (big >= -(2n ** 53n) && big <= 2n ** 53n ? Number(big) : big);

  // Serial types of the record format.
  function serialSize(t) {
    if (t >= 12) return (t - 12) >> 1;
    return [0, 1, 2, 3, 4, 6, 8, 8, 0, 0, 0, 0][t];
  }
  function readInt(b, off, n) {
    // Big-endian two's complement of n bytes (n ≤ 8).
    if (n <= 6) {
      let v = 0;
      for (let i = 0; i < n; i++) v = v * 256 + b[off + i];
      return v >= 2 ** (8 * n - 1) ? v - 2 ** (8 * n) : v;
    }
    let v = 0n;
    for (let i = 0; i < n; i++) v = (v << 8n) | BigInt(b[off + i]);
    return norm(BigInt.asIntN(64, v));
  }

  function open(buffer) {
    const bytes = buffer instanceof Uint8Array ? buffer : new Uint8Array(buffer);
    if (bytes.length < 100) throw new StrataError("File is too small to be a SQLite database.");
    const magic = String.fromCharCode(...bytes.subarray(0, 15));
    if (magic !== "SQLite format 3") throw new StrataError("Not a SQLite 3 database (the file doesn't start with \"SQLite format 3\").");
    const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const u16 = (o) => dv.getUint16(o), u32 = (o) => dv.getUint32(o);
    let pageSize = u16(16);
    if (pageSize === 1) pageSize = 65536;
    if (pageSize < 512 || pageSize > 65536 || (pageSize & (pageSize - 1))) throw new StrataError(`Invalid page size ${pageSize}.`);
    const reserved = bytes[20];
    const usable = pageSize - reserved;
    const encCode = u32(56);
    const encoding = { 1: "UTF-8", 2: "UTF-16le", 3: "UTF-16be" }[encCode] || "UTF-8";
    const decoder = new TextDecoder(encoding === "UTF-8" ? "utf-8" : encoding.toLowerCase());
    const headerPages = u32(28);
    const fileChange = u32(24), validFor = u32(92);
    // The in-header page count is only trusted if it was written by a version that maintains it.
    const pageCount = headerPages && fileChange === validFor ? Math.min(headerPages, Math.floor(bytes.length / pageSize)) : Math.floor(bytes.length / pageSize);
    const header = {
      pageSize, reserved, usable, encoding, pageCount,
      writeVersion: bytes[18], readVersion: bytes[19],
      fileChangeCounter: fileChange,
      freelistTrunk: u32(32), freelistCount: u32(36),
      schemaCookie: u32(40), schemaFormat: u32(44),
      defaultCacheSize: dv.getInt32(48), largestRootPage: u32(52), incrementalVacuum: u32(64),
      userVersion: dv.getInt32(60), applicationId: dv.getInt32(68),
      versionValidFor: validFor,
      sqliteVersion: (() => { const v = u32(96); return `${Math.floor(v / 1000000)}.${Math.floor(v / 1000) % 1000}.${v % 1000}`; })(),
      autoVacuum: u32(52) !== 0,
      walMode: bytes[18] === 2 && bytes[19] === 2,
      fileSize: bytes.length,
    };

    const page = (n) => {
      if (!(n >= 1 && n <= pageCount)) throw new StrataError(`Page ${n} is outside the file (1…${pageCount}).`);
      return bytes.subarray((n - 1) * pageSize, n * pageSize);
    };
    const text = (b) => decoder.decode(b);

    // Payload kept on the b-tree page (the rest goes to overflow pages), per the file format spec.
    function localSize(P, isTable) {
      const U = usable;
      const X = isTable ? U - 35 : Math.floor(((U - 12) * 64) / 255) - 23;
      if (P <= X) return P;
      const M = Math.floor(((U - 12) * 32) / 255) - 23;
      const K = M + ((P - M) % (U - 4));
      return K <= X ? K : M;
    }

    // B-tree page header.
    function btreeHeader(n) {
      const p = page(n), h = n === 1 ? 100 : 0;
      const type = p[h];
      if (!PAGE_TYPES[type]) return null;
      const leaf = type === 10 || type === 13;
      const cells = (p[h + 3] << 8) | p[h + 4];
      const hdr = {
        page: n, type, kind: PAGE_TYPES[type], leaf, table: type === 5 || type === 13, offset: h,
        firstFreeblock: (p[h + 1] << 8) | p[h + 2], cells,
        contentStart: ((p[h + 5] << 8) | p[h + 6]) || 65536,
        fragmented: p[h + 7],
        rightChild: leaf ? 0 : ((p[h + 8] << 24) >>> 0) + (p[h + 9] << 16) + (p[h + 10] << 8) + p[h + 11],
        headerSize: leaf ? 8 : 12,
      };
      hdr.pointers = [];
      for (let i = 0; i < cells; i++) {
        const o = h + hdr.headerSize + 2 * i;
        hdr.pointers.push((p[o] << 8) | p[o + 1]);
      }
      return hdr;
    }

    // Decode the cell at offset `off` of page header `h`. Returns positions as well as values, for the inspector.
    function cell(h, off) {
      const p = page(h.page);
      let o = off;
      const c = { offset: off };
      if (!h.leaf) { c.left = ((p[o] << 24) >>> 0) + (p[o + 1] << 16) + (p[o + 2] << 8) + p[o + 3]; o += 4; }
      if (h.table && !h.leaf) { const [rowid, n] = varint(p, o); c.rowid = rowid; o += n; c.size = o - off; return c; }
      const [P, n1] = varint(p, o); o += n1; c.payloadSize = P;
      if (h.table) { const [rowid, n2] = varint(p, o); c.rowid = rowid; o += n2; }
      const local = localSize(P, h.table);
      c.payloadOffset = o; c.local = local;
      o += local;
      if (local < P) { c.overflow = u32((h.page - 1) * pageSize + o); o += 4; }
      c.size = o - off;
      return c;
    }

    // Full payload of a cell, following its overflow chain. `chain` receives the overflow page numbers.
    function payload(h, c, chain) {
      const p = page(h.page);
      if (!c.overflow) return p.subarray(c.payloadOffset, c.payloadOffset + c.payloadSize);
      const out = new Uint8Array(c.payloadSize);
      out.set(p.subarray(c.payloadOffset, c.payloadOffset + c.local));
      let got = c.local, next = c.overflow, guard = 0;
      while (got < c.payloadSize && next) {
        if (++guard > pageCount) throw new StrataError(`Overflow chain loops (page ${h.page}).`);
        const op = page(next);
        if (chain) chain.push(next);
        const take = Math.min(usable - 4, c.payloadSize - got);
        out.set(op.subarray(4, 4 + take), got);
        got += take;
        next = ((op[0] << 24) >>> 0) + (op[1] << 16) + (op[2] << 8) + op[3];
      }
      if (got < c.payloadSize) throw new StrataError(`Overflow chain ends early (page ${h.page}).`);
      return out;
    }

    // Record format: header size varint, serial types, then the values.
    function record(b, opts = {}) {
      const [hsize, n0] = varint(b, 0);
      let o = n0;
      const types = [];
      while (o < hsize) { const [t, n] = varint(b, o); types.push(t); o += n; }
      let d = hsize;
      const values = [], spans = opts.spans ? [] : null;
      for (const t of types) {
        const sz = serialSize(t);
        if (spans) spans.push([d, sz, t]);
        if (d + sz > b.length) throw new StrataError("Record runs past the end of its payload.");
        let v;
        if (t === 0) v = null;
        else if (t <= 6) v = readInt(b, d, sz);
        else if (t === 7) v = new DataView(b.buffer, b.byteOffset + d, 8).getFloat64(0);
        else if (t === 8) v = 0;
        else if (t === 9) v = 1;
        else if (t === 10 || t === 11) throw new StrataError(`Reserved serial type ${t}.`);
        else if (t & 1) v = text(b.subarray(d, d + sz));
        else v = b.slice(d, d + sz);
        values.push(v);
        d += sz;
      }
      return spans ? { values, types, spans, headerSize: hsize } : values;
    }

    // Visit every page and cell of a b-tree (page order, not key order: used for accounting).
    // visit("page", header, depth) and visit("cell", header, cell, depth).
    function walk(root, visit) {
      const seen = new Set();
      const stack = [[root, 0]];
      while (stack.length) {
        const [n, depth] = stack.pop();
        if (seen.has(n)) throw new StrataError(`B-tree loop at page ${n}.`);
        seen.add(n);
        const h = btreeHeader(n);
        if (!h) throw new StrataError(`Page ${n} should be a b-tree page but has type byte ${page(n)[n === 1 ? 100 : 0]}.`);
        visit("page", h, depth);
        for (const ptr of h.pointers) {
          const c = cell(h, ptr);
          visit("cell", h, c, depth);
          if (!h.leaf) stack.push([c.left, depth + 1]);
        }
        if (!h.leaf) stack.push([h.rightChild, depth + 1]);
      }
    }

    // Rows of a table b-tree in rowid order (an index b-tree for WITHOUT ROWID tables).
    function* rows(root, isTable = true) {
      if (isTable) {
        // Table b-trees: only leaves hold data; a DFS in pointer order yields rowid order.
        const stack = [root], seen = new Set();
        while (stack.length) {
          const n = stack.pop();
          if (seen.has(n)) throw new StrataError(`B-tree loop at page ${n}.`);
          seen.add(n);
          const h = btreeHeader(n);
          if (!h || !h.table) throw new StrataError(`Page ${n} should be a table b-tree page.`);
          if (h.leaf) {
            for (const ptr of h.pointers) {
              const c = cell(h, ptr);
              yield { rowid: c.rowid, values: record(payload(h, c)), page: n, offset: ptr };
            }
          } else {
            stack.push(h.rightChild);
            for (let i = h.pointers.length - 1; i >= 0; i--) stack.push(cell(h, h.pointers[i]).left);
          }
        }
        return;
      }
      // Index b-trees: in-order traversal, separator keys sit between subtrees.
      function* visit(n, seen) {
        if (seen.has(n)) throw new StrataError(`B-tree loop at page ${n}.`);
        seen.add(n);
        const h = btreeHeader(n);
        if (!h || h.table) throw new StrataError(`Page ${n} should be an index b-tree page.`);
        for (const ptr of h.pointers) {
          const c = cell(h, ptr);
          if (!h.leaf) yield* visit(c.left, seen);
          yield { values: record(payload(h, c)), page: n, offset: ptr };
        }
        if (!h.leaf) yield* visit(h.rightChild, seen);
      }
      yield* visit(root, new Set());
    }

    // ── schema
    function parseColumns(sql) {
      // Column names and INTEGER PRIMARY KEY detection from CREATE TABLE text. Not a SQL parser: enough to
      // split the top-level definitions and read identifiers in any of SQLite's four quoting styles.
      if (!sql) return null;
      const open = sql.indexOf("(");
      if (open < 0) return null;
      const parts = [];
      let depth = 0, cur = "", q = null;
      for (let i = open + 1; i < sql.length; i++) {
        const ch = sql[i];
        if (q) { cur += ch; if (ch === q) { if (sql[i + 1] === q) { cur += sql[++i]; } else q = null; } continue; }
        if (ch === "'" || ch === '"' || ch === "`") { q = ch; cur += ch; continue; }
        if (ch === "[") { q = "]"; cur += ch; continue; }
        if (ch === "(") depth++;
        if (ch === ")") { if (depth === 0) { parts.push(cur); break; } depth--; }
        if (ch === "," && depth === 0) { parts.push(cur); cur = ""; continue; }
        cur += ch;
      }
      const cols = [];
      let ipk = -1, tablePk = null;
      for (const raw of parts) {
        const s = raw.trim();
        const kw = s.match(/^(constraint|primary\s+key|unique|check|foreign\s+key)\b/i);
        if (kw) {
          const m = s.match(/^(?:constraint\s+\S+\s+)?primary\s+key\s*\(([^)]*)\)/i);
          if (m) tablePk = m[1].split(",").map((x) => unquote(x.trim().split(/\s+/)[0]));
          continue;
        }
        const [name, rest] = ident(s);
        const type = (rest.match(/^\s*([A-Za-z_][\w\s]*?)(?=\s*(\(|primary|not|null|default|unique|check|references|collate|generated|as|constraint|$))/i) || [, ""])[1].trim();
        cols.push({ name, type });
        if (/^integer$/i.test(type) && /\bprimary\s+key\b(?!\s+desc)/i.test(rest)) ipk = cols.length - 1;
      }
      if (ipk < 0 && tablePk && tablePk.length === 1) {
        const k = cols.findIndex((c) => c.name.toLowerCase() === tablePk[0].toLowerCase());
        if (k >= 0 && /^integer$/i.test(cols[k].type)) ipk = k;
      }
      return { columns: cols, ipk, withoutRowid: /\)\s*without\s+rowid\s*;?\s*$/i.test(sql) || /without\s+rowid\s*(,|;|$)/i.test(sql.slice(sql.lastIndexOf(")"))) , pk: tablePk };
    }
    function ident(s) {
      const c = s[0];
      const close = { '"': '"', "`": "`", "[": "]", "'": "'" }[c];
      if (close) {
        let i = 1, name = "";
        while (i < s.length) {
          if (s[i] === close) { if (close !== "]" && s[i + 1] === close) { name += close; i += 2; continue; } break; }
          name += s[i++];
        }
        return [name, s.slice(i + 1)];
      }
      const m = s.match(/^[^\s(]+/);
      return [m[0], s.slice(m[0].length)];
    }
    const unquote = (s) => ident(s)[0];

    const schema = [];
    for (const r of rows(1, true)) {
      const [type, name, tbl, rootpage, sql] = r.values;
      schema.push({ type, name, tbl_name: tbl, rootpage: Number(rootpage) || 0, sql, rowid: r.rowid });
    }
    for (const o of schema) {
      if (o.type !== "table") continue;
      if (o.name === "sqlite_sequence") { o.columns = [{ name: "name", type: "" }, { name: "seq", type: "" }]; o.ipk = -1; o.withoutRowid = false; continue; }
      if (o.name === "sqlite_stat1") { o.columns = [{ name: "tbl" }, { name: "idx" }, { name: "stat" }]; o.ipk = -1; o.withoutRowid = false; continue; }
      const p = parseColumns(o.sql);
      if (p) Object.assign(o, p);
      else { o.columns = null; o.ipk = -1; o.withoutRowid = false; }
      if (/^create\s+virtual\s+table/i.test(o.sql || "")) o.virtual = true;
    }

    // Rows of a table by name, as arrays in column order (rowid tables get the rowid as `rowid`).
    function* tableRows(name) {
      const t = schema.find((o) => o.type === "table" && o.name === name);
      if (!t) throw new StrataError(`No table named ${name}.`);
      if (t.virtual || !t.rootpage) return;
      const ncol = t.columns ? t.columns.length : 0;
      if (t.withoutRowid) {
        // Index-format records: primary key columns first, then the remaining columns in declaration order.
        const order = [];
        if (t.columns && t.pk) for (const k of t.pk) order.push(t.columns.findIndex((c) => c.name.toLowerCase() === k.toLowerCase()));
        else if (t.columns) { const k = t.columns.findIndex((c, i) => /\bprimary\s+key\b/i.test(columnText(t, i))); if (k >= 0) order.push(k); }
        if (t.columns) for (let i = 0; i < ncol; i++) if (!order.includes(i)) order.push(i);
        for (const r of rows(t.rootpage, false)) {
          const v = new Array(Math.max(ncol, r.values.length)).fill(null);
          r.values.forEach((x, i) => { v[order[i] ?? i] = x; });
          yield { values: v, page: r.page, offset: r.offset };
        }
        return;
      }
      for (const r of rows(t.rootpage, true)) {
        const v = r.values.slice();
        while (v.length < ncol) v.push(null); // columns added by ALTER TABLE after this row was written
        if (t.ipk >= 0) v[t.ipk] = r.rowid;
        yield { rowid: r.rowid, values: v, page: r.page, offset: r.offset };
      }
    }
    function columnText(t, i) {
      const m = (t.sql || "").slice((t.sql || "").indexOf("(") + 1);
      return m.split(",")[i] || "";
    }

    // ── page map: owner and role of every page, plus byte accounting per object.
    let mapCache = null;
    function pageMap() {
      if (mapCache) return mapCache;
      const owner = new Array(pageCount + 1).fill(null);
      const role = new Array(pageCount + 1).fill(null);
      const objects = [];
      const problems = [];
      const ptrmapPage = (n) => header.autoVacuum && n >= 2 && (n - 2) % (Math.floor(usable / 5) + 1) === 0;
      const lockPage = Math.floor(1073741824 / pageSize) + 1;
      // Freelist
      const free = { name: "(freelist)", type: "free", pages: 0, trunk: 0, leaf: 0 };
      try {
        let t = header.freelistTrunk, guard = 0;
        while (t) {
          if (++guard > pageCount) { problems.push("freelist trunk chain loops"); break; }
          const p = page(t);
          owner[t] = free; role[t] = "freelist trunk"; free.trunk++;
          const k = u32((t - 1) * pageSize + 4);
          for (let i = 0; i < k && 8 + 4 * i + 4 <= usable; i++) {
            const leaf = u32((t - 1) * pageSize + 8 + 4 * i);
            if (leaf >= 1 && leaf <= pageCount) { owner[leaf] = free; role[leaf] = "freelist leaf"; free.leaf++; }
          }
          t = ((p[0] << 24) >>> 0) + (p[1] << 16) + (p[2] << 8) + p[3];
        }
      } catch (e) { problems.push("freelist: " + e.message); }
      free.pages = free.trunk + free.leaf;
      // B-trees
      const roots = schema.filter((o) => o.rootpage > 0).map((o) => ({ name: o.name, type: o.type, tbl: o.tbl_name, root: o.rootpage, obj: o }));
      roots.unshift({ name: "sqlite_schema", type: "table", tbl: "sqlite_schema", root: 1 });
      for (const r of roots) {
        const s = { name: r.name, type: r.type, tbl: r.tbl, root: r.root, pages: 0, interior: 0, leaf: 0, overflow: 0, cells: 0, entries: 0, depth: 0,
          payload: 0, overhead: 0, unused: 0, fragmented: 0, bytes: 0, maxPayload: 0, withoutRowid: !!(r.obj && r.obj.withoutRowid) };
        try {
          walk(r.root, (what, h, c, depth) => {
            if (what === "page") {
              const d = c;
              if (owner[h.page] && owner[h.page] !== s) problems.push(`page ${h.page} is claimed by both ${owner[h.page].name} and ${s.name}`);
              owner[h.page] = s; role[h.page] = h.kind;
              s.pages++; h.leaf ? s.leaf++ : s.interior++;
              s.depth = Math.max(s.depth, d + 1);
              const acct = accountPage(h);
              s.payload += acct.payload; s.overhead += acct.overhead; s.unused += acct.unused; s.fragmented += h.fragmented;
              return;
            }
            s.cells++;
            if (h.leaf || !h.table) s.entries++;
            s.maxPayload = Math.max(s.maxPayload, c.payloadSize || 0);
            if (c.overflow) {
              const chain = [];
              try { payload(h, c, chain); } catch (e) { problems.push(`${s.name}: ${e.message}`); }
              for (const n of chain) { owner[n] = s; role[n] = "overflow"; s.overflow++; s.pages++; }
              // On overflow pages, 4 bytes are the next-page pointer; the rest of the used part is payload.
              const onOverflow = c.payloadSize - c.local;
              s.payload += onOverflow; s.overhead += 4 * chain.length;
              s.unused += chain.length * (usable - 4) - onOverflow + chain.length * reserved;
            }
          });
        } catch (e) { problems.push(`${s.name}: ${e.message}`); }
        s.bytes = s.pages * pageSize;
        objects.push(s);
      }
      let ptrmap = 0, orphans = 0, lock = 0;
      for (let n = 1; n <= pageCount; n++) {
        if (owner[n]) continue;
        if (ptrmapPage(n)) { role[n] = "pointer map"; ptrmap++; continue; }
        if (n === lockPage) { role[n] = "lock byte"; lock++; continue; }
        role[n] = "unreferenced"; orphans++;
      }
      mapCache = { owner, role, objects, free, ptrmap, orphans, lock, problems };
      return mapCache;
    }

    // Where the bytes of one b-tree page go.
    function accountPage(h) {
      const used = { header: h.offset + h.headerSize + 2 * h.cells, payload: 0, overhead: 0 };
      for (const ptr of h.pointers) {
        let c;
        try { c = cell(h, ptr); } catch { continue; }
        const local = c.local != null ? c.local : 0;
        used.payload += local;
        used.overhead += c.size - local;
      }
      const unused = usable - used.header - used.payload - used.overhead;
      return { payload: used.payload, overhead: used.header + used.overhead + reserved, unused: Math.max(0, unused) };
    }

    // Layout of a page for the inspector: regions with byte ranges and labels.
    function layout(n) {
      const map = pageMap();
      const regions = [];
      const r = (from, to, kind, label, extra) => { if (to > from) regions.push({ from, to, kind, label, ...extra }); };
      const p = page(n);
      const role = map.role[n];
      if (n === 1) r(0, 100, "fileheader", "database file header");
      const h = btreeHeader(n);
      if (h && Object.values(PAGE_TYPES).includes(role)) {
        r(h.offset, h.offset + h.headerSize, "header", `${h.kind} page header`);
        r(h.offset + h.headerSize, h.offset + h.headerSize + 2 * h.cells, "pointers", `cell pointer array (${h.cells})`);
        r(h.offset + h.headerSize + 2 * h.cells, h.contentStart, "unallocated", "unallocated space");
        const cells = [];
        h.pointers.forEach((ptr, i) => {
          try {
            const c = cell(h, ptr);
            const info = { index: i, cell: c };
            if (c.payloadSize != null) {
              try { const pl = payload(h, c); info.record = record(pl, { spans: true }); } catch (e) { info.error = e.message; }
            }
            cells.push(info);
            r(ptr, ptr + c.size, "cell", `cell ${i}`, info);
          } catch (e) { r(ptr, ptr + 4, "bad", `cell ${i}: ${e.message}`); }
        });
        // Freeblocks: a linked list of [next:2][size:2] inside the content area.
        let fb = h.firstFreeblock, guard = 0;
        while (fb && guard++ < 10000 && fb + 4 <= pageSize) {
          const size = (p[fb + 2] << 8) | p[fb + 3];
          r(fb, fb + size, "freeblock", `freeblock (${size} bytes)`);
          fb = (p[fb] << 8) | p[fb + 1];
        }
        if (reserved) r(usable, pageSize, "reserved", "reserved bytes");
        regions.sort((a, b) => a.from - b.from);
        return { page: n, role, owner: map.owner[n] && map.owner[n].name, btree: h, cells, regions };
      }
      if (role === "overflow") { r(0, 4, "header", "next overflow page"); r(4, usable, "payload", "overflow payload"); }
      else if (role === "freelist trunk") {
        const k = u32((n - 1) * pageSize + 4);
        r(0, 4, "header", "next trunk page"); r(4, 8, "header", "leaf count"); r(8, 8 + 4 * k, "pointers", `${k} free leaf pages`); r(8 + 4 * k, usable, "unallocated", "unused");
      } else r(0, usable, "unallocated", role || "page");
      return { page: n, role, owner: map.owner[n] && map.owner[n].name, btree: null, cells: [], regions };
    }

    // ── forensics: carve records out of freeblocks, unallocated space and free pages.
    // A deleted table-leaf cell loses its first 4 bytes to the freeblock header (or keeps them on a free page),
    // so the payload length and rowid are usually gone; but the record header (serial types) and the values
    // survive until overwritten. We scan for byte positions that parse as a plausible record whose serial
    // types match the column count of a table, and whose values decode cleanly.
    function carve(opts = {}) {
      const map = pageMap();
      const tables = schema.filter((o) => o.type === "table" && o.columns && !o.withoutRowid && !o.virtual && o.rootpage);
      const shapeOf = (t) => ({ t, n: t.columns.length, ipk: t.ipk, affinity: t.columns.map((c) => affinity(c.type)) });
      // sqlite_schema rows are carved too: a dropped table leaves its CREATE TABLE statement behind.
      const schemaShape = shapeOf({ name: "sqlite_schema", ipk: -1, columns: [{ name: "type", type: "text" }, { name: "name", type: "text" }, { name: "tbl_name", type: "text" }, { name: "rootpage", type: "integer" }, { name: "sql", type: "text" }] });
      let shapes = tables.map(shapeOf).concat([schemaShape]);
      let found = [];
      let seen = new Set();
      // How well a list of serial types matches a table: exact type matches score, NULLs and missing columns
      // cost. Every table is tried and the best match wins, so a row isn't claimed by a similar-looking table.
      const score = (types, s) => {
        let sc = 0;
        for (let i = 0; i < types.length; i++) {
          if (i === s.ipk) continue;
          if (types[i] === 0) sc -= 3;
          else if (strictFits(types[i], s.affinity[i])) sc += 2;
        }
        return sc - 2 * (s.n - types.length);
      };
      // Every column holds its declared kind of value, few NULLs, and real text where text is expected.
      const plausible = (types, s) => {
        if (!types.every((t, i) => i === s.ipk || strictFits(t, s.affinity[i]))) return false;
        const nulls = types.filter((t, i) => i !== s.ipk && t === 0).length;
        if (nulls > Math.floor((s.n - (s.ipk >= 0 ? 1 : 0)) / 4)) return false;
        if (s.affinity.includes("TEXT") && !types.some((t, i) => s.affinity[i] === "TEXT" && t >= 15 && t & 1)) return false;
        return true;
      };
      const clean = (values) => !values.some((v) => typeof v === "string" && /[\u0000-\u0008\u000e-\u001f\ufffd]/.test(v));
      const keyOf = (name, values) => name + "|" + JSON.stringify(values, (k, v) => (typeof v === "bigint" ? String(v) : v instanceof Uint8Array ? Array.from(v) : v));
      const tryAt = (pg, b, o, end, where) => {
        // Record header: a small varint size, then serial types.
        const hs = b[o];
        if (hs < 2 || hs > 100 || hs & 0x80) return 0;
        const types = [];
        let q = o + 1;
        while (q < o + hs) {
          if (q >= end) return 0;
          const [t, n] = varint(b, q);
          if (typeof t !== "number" || t === 10 || t === 11 || t > 2 * 1e6) return 0;
          types.push(t); q += n;
        }
        if (q !== o + hs) return 0;
        let len = 0;
        for (const t of types) len += serialSize(t);
        if (o + hs + len > end) return 0;
        if (types.every((t) => t === 0)) return 0;
        let best = null;
        for (const s of shapes) {
          if (types.length > s.n || types.length < Math.max(1, s.n - 2)) continue;
          if (s.ipk >= 0 && types[s.ipk] !== 0) continue; // the INTEGER PRIMARY KEY column is stored as NULL
          if (!types.every((t, i) => fits(t, s.affinity[i]))) continue;
          const sc = score(types, s);
          if (!best || sc > best.sc) best = { s, sc };
        }
        let values;
        try { values = record(b.subarray(o, o + hs + len)); } catch { return 0; }
        if (!clean(values)) return 0;
        // The payload length and rowid survive just before the record when nothing overwrote them.
        let rowid = null;
        for (let back = 1; back <= 9 && o - back - 1 >= 0; back++) {
          const [rv, n] = varint(b, o - back);
          if (n === back && typeof rv === "number" && rv > 0) {
            const [plen, pn] = varint(b, o - back - 1);
            if (pn === 1 && plen === hs + len) { rowid = rv; break; }
          }
        }
        // Only claim a table when the column count matches exactly (or a few columns short, which ALTER TABLE
        // ADD COLUMN produces, when the cell's own length and rowid confirm it). Otherwise, if the cell structure
        // checks out, it's a row of a table that isn't in the schema any more, e.g. one that was dropped.
        let s = best && (types.length === best.s.n || rowid != null) ? best.s : null;
        // Without the payload length and rowid in front of it, the match rests on the values alone: hold them
        // to the same standard as a rebuilt header.
        if (s && rowid == null && !plausible(types, s)) return 0;
        let table = s ? s.t.name : null;
        if (!s) {
          const texty = values.some((v) => typeof v === "string" && v.length >= 3);
          if (rowid == null || types.length < 2 || !texty) return 0;
          table = `(unknown table, ${types.length} columns)`;
        }
        const key = keyOf(table, values);
        if (seen.has(key)) return hs + len;
        seen.add(key);
        if (s && s.ipk >= 0) values = values.map((v, i) => (i === s.ipk ? rowid : v));
        else if (!s && values[0] === null && rowid != null) values[0] = rowid; // most tables start with an INTEGER PRIMARY KEY
        found.push({ table, unknown: !s, dropped: !!(s && s.t.dropped), page: pg, offset: o, where, rowid, values, length: hs + len });
        return hs + len;
      };
      // A freeblock's 4-byte header overwrites the start of the deleted cell: the payload length, the rowid
      // and the record-header size, and with a 1-byte rowid also the first serial type. Rebuild them from the
      // table: the header size follows from the serial types, and an INTEGER PRIMARY KEY column is always NULL.
      const tryLost = (pg, b, fb, end, where = "freeblock") => {
        let best = null;
        for (const s of shapes) {
          for (const lost of s.ipk === 0 ? [0, 1] : [0]) {
            const types = lost ? [0] : [];
            let q = fb + 4, ok = true;
            while (types.length < s.n) {
              if (q >= end) { ok = false; break; }
              const [t, n] = varint(b, q);
              if (typeof t !== "number" || t === 10 || t === 11 || t > 2e6) { ok = false; break; }
              types.push(t); q += n;
            }
            if (!ok) continue;
            if (s.ipk >= 0 && types[s.ipk] !== 0) continue;
            // A rebuilt header is weak evidence, so the values must look exactly like this table's rows:
            // every column holds its declared kind of value, few NULLs, and real text where text is expected.
            if (!plausible(types, s)) continue;
            let len = 0;
            for (const t of types) len += serialSize(t);
            if (q + len > end) continue;
            const sc = score(types, s);
            if (!best || sc > best.sc) best = { s, sc, types, q, len };
          }
        }
        if (!best) return 0;
        const { s, types, q, len } = best;
        // Build a well-formed record: rebuilt header + the surviving values.
        const hdr = [];
        const pushVar = (v) => { const out = []; do { out.unshift(v & 0x7f); v = Math.floor(v / 128); } while (v > 0); for (let i = 0; i < out.length - 1; i++) out[i] |= 0x80; hdr.push(...out); };
        let hs = 1;
        for (const t of types) hs += t < 128 ? 1 : t < 16384 ? 2 : 3;
        if (hs >= 128) return 0;
        pushVar(hs); for (const t of types) pushVar(t);
        const rec = new Uint8Array(hs + len);
        rec.set(hdr); rec.set(b.subarray(q, q + len), hs);
        let values;
        try { values = record(rec); } catch { return 0; }
        if (!clean(values)) return 0;
        const key = keyOf(s.t.name, values);
        if (seen.has(key)) return q + len - fb;
        seen.add(key);
        found.push({ table: s.t.name, dropped: !!s.t.dropped, page: pg, offset: fb, where: where + " (header rebuilt)", rowid: null, values, length: q + len - fb, rebuilt: true });
        return q + len - fb;
      };
      // Scan a region byte by byte: first for intact records, then for cells whose first 4 bytes were
      // overwritten by a freeblock header (freed cells that were later merged into unallocated space keep
      // that damage too).
      const scanRange = (pg, b, from, to, where) => {
        for (let o = from; o < to - 2; ) {
          const used = tryAt(pg, b, o, to, where) || (o + 4 < to ? tryLost(pg, b, o, to, where) : 0);
          o += used || 1;
        }
      };
      const scanAll = () => {
      for (let n = 1; n <= pageCount; n++) {
        const role = map.role[n];
        const p = page(n);
        if (role === "freelist leaf" || role === "unreferenced") { scanRange(n, p, 0, usable, role === "freelist leaf" ? "free page" : "unreferenced page"); continue; }
        if (role === "freelist trunk") {
          // A trunk page only uses its first 8 + 4k bytes; the rest is whatever the page held before.
          const k = Math.min(u32((n - 1) * pageSize + 4), (usable - 8) >> 2);
          scanRange(n, p, 8 + 4 * k, usable, "free page");
          continue;
        }
        if (role !== "table leaf") continue;
        const h = btreeHeader(n);
        if (!h) continue;
        scanRange(n, p, h.offset + h.headerSize + 2 * h.cells, h.contentStart, "unallocated");
        let fb = h.firstFreeblock, guard = 0;
        while (fb && guard++ < 10000 && fb + 4 <= usable) {
          const size = (p[fb + 2] << 8) | p[fb + 3];
          const end = Math.min(usable, fb + size);
          const first = tryLost(n, p, fb, end);
          scanRange(n, p, fb + (first || 4), end, "freeblock");
          fb = (p[fb] << 8) | p[fb + 1];
        }
        if (opts.limit && found.length >= opts.limit) break;
      }
      };
      scanAll();
      // Dropped tables: their schema rows survive in free space. Parse the recovered CREATE TABLE statements and
      // scan again, so rows of those tables are labelled with the right table and column names.
      const live = new Set(schema.filter((o) => o.type === "table").map((o) => o.name.toLowerCase()));
      const dropped = [];
      for (const r of found) {
        if (r.table !== "sqlite_schema" || r.values[0] !== "table" || typeof r.values[1] !== "string" || typeof r.values[4] !== "string") continue;
        const name = r.values[1];
        if (live.has(name.toLowerCase()) || dropped.some((d) => d.name === name) || /^sqlite_/i.test(name)) continue;
        const parsed = parseColumns(r.values[4]);
        if (!parsed || !parsed.columns.length || parsed.withoutRowid) continue;
        dropped.push({ name: name + " (dropped)", originalName: name, sql: r.values[4], columns: parsed.columns, ipk: parsed.ipk, dropped: true });
      }
      if (dropped.length) {
        shapes = shapes.concat(dropped.map(shapeOf));
        found = []; seen = new Set();
        scanAll();
      }
      found.droppedTables = dropped;
      return found;
    }
    function affinity(type) {
      const t = (type || "").toUpperCase();
      if (t.includes("INT")) return "INTEGER";
      if (/CHAR|CLOB|TEXT/.test(t)) return "TEXT";
      if (t.includes("BLOB") || !t) return "BLOB";
      if (/REAL|FLOA|DOUB/.test(t)) return "REAL";
      return "NUMERIC";
    }
    function strictFits(t, aff) {
      if (t === 0) return true;
      if (aff === "INTEGER") return (t >= 1 && t <= 6) || t === 8 || t === 9;
      if (aff === "TEXT") return t >= 13 && (t & 1) === 1;
      if (aff === "REAL") return t === 7 || (t >= 1 && t <= 6) || t === 8 || t === 9;
      if (aff === "NUMERIC") return t <= 9;
      return true;
    }
    function fits(t, aff) {
      // Which serial types a column of this affinity can plausibly hold.
      if (t === 0) return true;
      if (aff === "INTEGER") return t <= 9 || t === 7 || (t >= 13 && t & 1);
      if (aff === "TEXT") return (t >= 13 && t & 1) || t === 0;
      if (aff === "REAL") return t === 7 || t <= 9;
      return true;
    }

    return { header, schema, page, btreeHeader, cell, payload, record, rows, tableRows, pageMap, layout, carve, parseColumns, localSize, varint };
  }

  return { open, varint, serialSize, StrataError, PAGE_TYPES };
}
if (typeof module !== "undefined" && module.exports) module.exports = StrataFactory();
else if (typeof self !== "undefined") self.Strata = StrataFactory();
