/*
 * JavaScript bindings for the Strata engine (Rust, compiled to WebAssembly: strata.wasm).
 *
 *   await Strata.ready;                    // loads strata.wasm next to this script
 *   const db = Strata.open(bytes, walBytes); // Uint8Array / ArrayBuffer; walBytes optional
 *   db.header, db.schema, [...db.tableRows("users")], db.pageMap(), db.layout(5),
 *   db.carve(), db.history(), db.diff(otherDb), db.page(5), db.close()
 *
 * Integers beyond ±2^53 come back as BigInt, blobs as Uint8Array.
 */
(function (global) {
  "use strict";
  class StrataError extends Error {}
  const enc = new TextEncoder(), dec = new TextDecoder();
  let ex = null;
  const mem = () => new Uint8Array(ex.memory.buffer);

  const here = typeof document !== "undefined" && document.currentScript ? document.currentScript.src : "";
  async function init(source) {
    if (ex) return;
    let bytes;
    if (source instanceof Uint8Array || source instanceof ArrayBuffer) bytes = source;
    else {
      const url = source || new URL("strata.wasm", here || location.href).href;
      const r = await fetch(url);
      if (!r.ok) throw new StrataError(`Could not load ${url} (${r.status}).`);
      bytes = await r.arrayBuffer();
    }
    const { instance } = await WebAssembly.instantiate(bytes, {});
    ex = instance.exports;
  }

  function call(fn) {
    if (!ex) throw new StrataError("The Strata engine hasn't loaded yet (await Strata.ready).");
    try { return fn(); }
    catch (e) {
      if (e instanceof WebAssembly.RuntimeError) throw new StrataError("Internal error in the Strata engine. Please reload the page, and report the file if you can.");
      throw e;
    }
  }
  function put(bytes) {
    const p = ex.strata_alloc(bytes.length);
    mem().set(bytes, p);
    return p;
  }
  function lastError() {
    const p = ex.strata_error(), n = ex.strata_error_len();
    return dec.decode(mem().slice(p, p + n));
  }
  // {"int":"…"} → BigInt, {"blob":"hex"} → Uint8Array, {"real":"inf"} → Infinity.
  function revive(k, v) {
    if (v && typeof v === "object" && !Array.isArray(v)) {
      const keys = Object.keys(v);
      if (keys.length === 1) {
        if (keys[0] === "int") return BigInt(v.int);
        if (keys[0] === "blob") {
          const h = v.blob, out = new Uint8Array(h.length >> 1);
          for (let i = 0; i < out.length; i++) out[i] = parseInt(h.substr(2 * i, 2), 16);
          return out;
        }
        if (keys[0] === "real") return { inf: Infinity, "-inf": -Infinity, nan: NaN }[v.real];
      }
    }
    return v;
  }
  function query(h, req) {
    return call(() => {
      const b = enc.encode(req);
      const p = put(b);
      const r = ex.strata_query(h, p, b.length);
      ex.strata_free(p, b.length);
      if (!r) throw new StrataError(lastError());
      const n = ex.strata_result_len();
      return JSON.parse(dec.decode(mem().subarray(r, r + n)), revive);
    });
  }

  function open(buf, wal) {
    return call(() => {
      const bytes = buf instanceof Uint8Array ? buf : new Uint8Array(buf);
      const w = wal ? (wal instanceof Uint8Array ? wal : new Uint8Array(wal)) : null;
      const p = put(bytes);
      const wp = w && w.length ? put(w) : 0;
      const h = ex.strata_open(p, bytes.length, wp, w ? w.length : 0);
      ex.strata_free(p, bytes.length);
      if (wp) ex.strata_free(wp, w.length);
      if (!h) throw new StrataError(lastError());
      return makeDb(h);
    });
  }

  function makeDb(h) {
    const header = query(h, "header");
    const schema = query(h, "schema");
    let mapCache = null, closed = false;
    const db = {
      handle: h, header, schema, wal: header.wal,
      page(n) {
        return call(() => {
          const p = ex.strata_page(h, n);
          if (!p) throw new StrataError(`Page ${n} is outside the file (1…${header.pageCount}).`);
          return mem().slice(p, p + header.pageSize);
        });
      },
      /** {columns, rows: [[rowid, page, offset, values], …]} */
      rows(name) { return query(h, "rows\t" + name); },
      *tableRows(name) {
        const t = schema.find((o) => o.type === "table" && o.name === name);
        const r = query(h, "rows\t" + name);
        for (const [rowid, page, offset, values] of r.rows)
          yield t && t.withoutRowid ? { values, page, offset } : { rowid, values, page, offset };
      },
      pageMap() {
        if (mapCache) return mapCache;
        const m = query(h, "pagemap");
        m.owner = m.owner.map((k) => (k >= 0 ? m.objects[k] : k === -2 ? m.free : null));
        return (mapCache = m);
      },
      layout(n) { return query(h, "layout\t" + n); },
      carve() {
        const c = query(h, "carve");
        const found = c.found;
        found.droppedTables = c.droppedTables;
        return found;
      },
      history() { return query(h, "history"); },
      walFrames() { return query(h, "walframes"); },
      diff(other) { return query(h, "diff\t" + other.handle); },
      close() { if (!closed) { closed = true; call(() => ex.strata_close(h)); } },
    };
    return db;
  }

  function varint(bytes, off = 0) {
    const hex = Array.from(bytes.subarray(off, off + 9), (x) => x.toString(16).padStart(2, "0")).join("");
    const [v, n] = query(0, "varint\t" + hex);
    return [typeof v === "bigint" ? Number(v) : v, n];
  }

  const api = { init, open, varint, StrataError };
  api.ready = typeof fetch === "function" && (here || typeof location !== "undefined") ? init().then(() => api) : Promise.resolve(api);
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  else global.Strata = api;
})(typeof self !== "undefined" ? self : globalThis);
