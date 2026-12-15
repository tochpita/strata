(() => {
  "use strict";
  const S = self.Strata;
  const $ = (s) => document.querySelector(s);
  const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);
  const fmtBytes = (n) => (n < 1024 ? n + " B" : n < 1048576 ? (n / 1024).toFixed(n < 10240 ? 1 : 0) + " KB" : n < 1073741824 ? (n / 1048576).toFixed(n < 10485760 ? 1 : 0) + " MB" : (n / 1073741824).toFixed(2) + " GB");
  const fmtN = (n) => Number(n).toLocaleString("en");
  const pct = (a, b) => (b ? (100 * a) / b : 0);

  let db = null, map = null, fileName = "", colors = new Map(), carved = null, historyShown = false;

  // ── colors: tables in greens/teals/blues, indexes in purples/pinks, stable per name
  const TABLE_HUES = [160, 210, 95, 45, 185, 130, 230, 70];
  const INDEX_HUES = [275, 320, 250, 345, 295];
  function assignColors() {
    colors = new Map();
    let ti = 0, ii = 0;
    for (const o of map.objects) {
      const isIdx = o.type === "index";
      const hue = isIdx ? INDEX_HUES[ii++ % INDEX_HUES.length] : TABLE_HUES[ti++ % TABLE_HUES.length];
      const round = Math.floor((isIdx ? ii - 1 : ti - 1) / (isIdx ? INDEX_HUES.length : TABLE_HUES.length));
      colors.set(o.name, `hsl(${hue} ${isIdx ? 55 : 60}% ${Math.max(38, 58 - round * 9)}%)`);
    }
  }
  const ROLE_COLOR = { "freelist trunk": "#ff9d3d", "freelist leaf": "#c9772d", "pointer map": "#5b6270", "lock byte": "#5b6270", unreferenced: "#ff4d6a" };
  const pageColor = (n) => (map.owner[n] && map.owner[n].type !== "free" ? colors.get(map.owner[n].name) : ROLE_COLOR[map.role[n]] || "#2a2f3a");

  // ── opening files
  function toast(msg, err) {
    const t = $("#toast");
    t.textContent = msg; t.className = "toast" + (err ? " err" : ""); t.hidden = false;
    clearTimeout(toast.timer); toast.timer = setTimeout(() => (t.hidden = true), err ? 6000 : 2500);
  }
  function openBuffer(name, buf, wal) {
    let d;
    try { d = S.open(buf, wal); } catch (e) { toast(e.message, true); return false; }
    if (db) db.close();
    db = d; fileName = name; carved = null; historyShown = false;
    $('#tabs button[data-tab="recover"]').textContent = "Recover";
    $('#tabs button[data-tab="history"]').innerHTML = db.wal && db.wal.transactions ? `History<span class="cnt">${fmtN(db.wal.transactions)}</span>` : "History";
    map = db.pageMap();
    assignColors();
    $("#welcome").hidden = true; $("#app").hidden = false;
    renderSidebar(); renderSpace(); renderSchema(); setupBrowse(); setupPages();
    $("#pane-recover").innerHTML = "";
    const pr = $("#problems");
    pr.hidden = !map.problems.length;
    pr.textContent = map.problems.length ? `The file has inconsistencies (Strata shows what it can): ${map.problems.slice(0, 4).join("; ")}${map.problems.length > 4 ? ` and ${map.problems.length - 4} more` : ""}` : "";
    show("space");
    return true;
  }
  // One database, optionally with its write-ahead log (name.db + name.db-wal), picked or dropped together.
  async function openFiles(list) {
    const files = [...(list || [])].filter((f) => !/-shm$/i.test(f.name));
    if (!files.length) return;
    const wal = files.find((f) => /-wal$/i.test(f.name));
    const main = files.find((f) => f !== wal);
    if (!main) { toast(`${wal.name} is a write-ahead log. Open it together with its database (select or drop both files).`, true); return; }
    for (const f of [main, wal]) if (f && f.size > 1.5 * 1073741824) { toast(`${f.name} is over 1.5 GB: too large to read in a browser tab.`, true); return; }
    toast(`Reading ${main.name}${wal ? " and its WAL" : ""}…`);
    await S.ready;
    openBuffer(main.name, new Uint8Array(await main.arrayBuffer()), wal ? new Uint8Array(await wal.arrayBuffer()) : null);
  }
  $("#file").addEventListener("change", (e) => openFiles(e.target.files));
  $("#sample").addEventListener("click", async () => {
    const get = async (u) => new Uint8Array(await (await fetch(u)).arrayBuffer());
    const [main, wal] = await Promise.all([get("samples/bookshop.db"), get("samples/bookshop.db-wal"), S.ready]);
    openBuffer("bookshop.db (sample)", main, wal);
  });
  let dragDepth = 0;
  window.addEventListener("dragenter", (e) => { e.preventDefault(); dragDepth++; $("#dropveil").hidden = false; });
  window.addEventListener("dragleave", () => { if (--dragDepth <= 0) { dragDepth = 0; $("#dropveil").hidden = true; } });
  window.addEventListener("dragover", (e) => e.preventDefault());
  window.addEventListener("drop", (e) => { e.preventDefault(); dragDepth = 0; $("#dropveil").hidden = true; openFiles(e.dataTransfer.files); });

  // ── tabs
  function show(tab) {
    document.querySelectorAll("#tabs button").forEach((b) => b.classList.toggle("on", b.dataset.tab === tab));
    document.querySelectorAll(".pane").forEach((p) => (p.hidden = p.id !== "pane-" + tab));
    if (tab === "pages") drawMap();
    if (tab === "recover" && !carved) renderRecover();
    if (tab === "history" && !historyShown) renderHistory();
    if (tab === "browse") drawGrid();
  }
  document.querySelectorAll("#tabs button").forEach((b) => b.addEventListener("click", () => show(b.dataset.tab)));

  // ── sidebar
  function renderSidebar() {
    const h = db.header;
    const kv = [
      ["size", fmtBytes(h.fileSize)], ["pages", `${fmtN(h.pageCount)} × ${fmtBytes(h.pageSize)}`], ["encoding", h.encoding],
      ["free pages", fmtN(map.free.pages)], ["journal", h.walMode ? "WAL" : "rollback"], ["auto-vacuum", h.autoVacuum ? (h.incrementalVacuum ? "incremental" : "full") : "off"],
      ["user_version", h.userVersion], ["written by", "SQLite " + h.sqliteVersion],
    ];
    if (h.wal) kv.splice(5, 0, ["WAL", `${fmtN(h.wal.transactions)} txn${h.wal.transactions === 1 ? "" : "s"}, ${fmtN(h.wal.frames)} frames`]);
    if (h.applicationId) kv.push(["application_id", "0x" + (h.applicationId >>> 0).toString(16)]);
    $("#fileinfo").innerHTML = `<div class="fname">${esc(fileName)}</div><div class="kv">${kv.map(([k, v]) => `<span>${k}</span><span>${esc(v)}</span>`).join("")}</div>`;
    const objs = map.objects.slice().sort((a, b) => (a.type === b.type ? b.bytes - a.bytes : a.type === "table" ? -1 : 1));
    $("#objects").innerHTML = objs.map((o) => `<div class="obj" data-name="${esc(o.name)}" title="${esc(o.name)}"><i style="background:${colors.get(o.name)}"></i><span class="n">${esc(o.name)} ${o.type === "index" ? `<small>index</small>` : ""}</span><span class="s">${fmtBytes(o.bytes)}</span></div>`).join("")
      + (map.free.pages ? `<div class="obj" data-free="1"><i style="background:${ROLE_COLOR["freelist leaf"]}"></i><span class="n">free pages</span><span class="s">${fmtBytes(map.free.pages * db.header.pageSize)}</span></div>` : "");
    document.querySelectorAll(".obj").forEach((el) => el.addEventListener("click", () => {
      const o = map.objects.find((x) => x.name === el.dataset.name);
      if (o && o.type === "table" && db.schema.find((s) => s.name === o.name && s.type === "table")) { $("#btable").value = o.name; loadTable(); show("browse"); }
      else { highlight = el.dataset.free ? "(freelist)" : el.dataset.name; show("pages"); }
    }));
  }

  // ── Space
  function renderSpace() {
    const h = db.header, ps = h.pageSize;
    const objs = map.objects.slice().sort((a, b) => b.bytes - a.bytes);
    const totalPayload = objs.reduce((a, o) => a + o.payload, 0);
    const totalUnused = objs.reduce((a, o) => a + o.unused, 0);
    const freeBytes = map.free.pages * ps;
    const maxBytes = Math.max(...objs.map((o) => o.bytes), freeBytes, 1);
    const tables = objs.filter((o) => o.type === "table"), indexes = objs.filter((o) => o.type === "index");
    const idxBytes = indexes.reduce((a, o) => a + o.bytes, 0);
    const stat = (v, l, cls = "") => `<div class="stat ${cls}"><div class="v">${v}</div><div class="l">${l}</div></div>`;
    const seg = (o) => {
      const t = o.pages * ps || 1;
      return `<b style="width:${pct(o.payload, t)}%;background:var(--payload)" title="payload ${fmtBytes(o.payload)}"></b><b style="width:${pct(o.overhead, t)}%;background:var(--overhead)" title="headers, pointers, keys ${fmtBytes(o.overhead)}"></b><b style="width:${pct(o.unused, t)}%;background:var(--unused)" title="unused ${fmtBytes(o.unused)}"></b>`;
    };
    const row = (o) => `<span class="nm" data-name="${esc(o.name)}"><i style="display:inline-block;width:9px;height:9px;border-radius:2px;margin-right:6px;background:${colors.get(o.name)}"></i>${esc(o.name)} ${o.type === "index" ? `<small>index on ${esc(o.tbl)}</small>` : ""}</span>
      <div class="bar" style="width:${Math.max(1, pct(o.bytes, maxBytes))}%">${seg(o)}</div><span class="num">${fmtBytes(o.bytes)}</span><span class="pct">${pct(o.bytes, h.fileSize).toFixed(1)}%</span>`;
    const freeRow = freeBytes ? `<span class="nm"><i style="display:inline-block;width:9px;height:9px;border-radius:2px;margin-right:6px;background:var(--free)"></i>free pages <small>reclaimable by VACUUM</small></span>
      <div class="bar" style="width:${Math.max(1, pct(freeBytes, maxBytes))}%"><b style="width:100%;background:var(--free)"></b></div><span class="num">${fmtBytes(freeBytes)}</span><span class="pct">${pct(freeBytes, h.fileSize).toFixed(1)}%</span>` : "";
    const fill = (o) => { const usable = o.pages * ps - o.overhead; return usable > 0 ? pct(o.payload, o.payload + o.unused) : 0; };
    $("#pane-space").innerHTML = `
      <div class="headline">
        ${stat(fmtBytes(h.fileSize), `file, ${fmtN(h.pageCount)} pages`)}
        ${stat(fmtBytes(totalPayload), `actual data (${pct(totalPayload, h.fileSize).toFixed(0)}%)`)}
        ${stat(fmtBytes(idxBytes), `in ${indexes.length} index${indexes.length === 1 ? "" : "es"} (${pct(idxBytes, h.fileSize).toFixed(0)}%)`)}
        ${stat(fmtBytes(freeBytes), "free pages", freeBytes > h.fileSize * 0.1 ? "warn" : "")}
        ${stat(fmtBytes(totalUnused), "unused inside pages")}
      </div>
      <div class="keyrow"><span><i style="background:var(--payload)"></i>payload (your data)</span><span><i style="background:var(--overhead)"></i>headers, cell pointers, child pointers</span><span><i style="background:var(--unused)"></i>unused space in pages</span><span><i style="background:var(--free)"></i>free pages</span></div>
      <div class="bars"><span class="hd">object</span><span class="hd">size, and what it's made of</span><span class="hd" style="text-align:right">size</span><span class="hd" style="text-align:right">of file</span>
        ${objs.map(row).join("")}${freeRow}</div>
      <table class="t"><thead><tr><th>object</th><th>rows / entries</th><th>pages</th><th>depth</th><th>leaf</th><th>interior</th><th>overflow</th><th>fill</th><th>avg entry</th><th>largest entry</th></tr></thead><tbody>
        ${objs.map((o) => `<tr><td>${esc(o.name)}${o.type === "index" ? ` <span class="dim">(index)</span>` : o.withoutRowid ? ` <span class="dim">(without rowid)</span>` : ""}</td><td>${fmtN(o.entries)}</td><td>${fmtN(o.pages)}</td><td>${o.depth}</td><td>${fmtN(o.leaf)}</td><td>${fmtN(o.interior)}</td><td>${fmtN(o.overflow)}</td><td>${fill(o).toFixed(0)}%</td><td>${o.entries ? fmtBytes(Math.round(o.payload / o.entries)) : "—"}</td><td>${fmtBytes(o.maxPayload)}</td></tr>`).join("")}
      </tbody></table>
      <div class="note">${spaceAdvice(objs, freeBytes)}</div>`;
    document.querySelectorAll("#pane-space .nm[data-name]").forEach((el) => el.addEventListener("click", () => { highlight = el.dataset.name; show("pages"); }));
  }
  function spaceAdvice(objs, freeBytes) {
    const h = db.header, tips = [];
    if (freeBytes > h.fileSize * 0.1) tips.push(`<b>${fmtBytes(freeBytes)}</b> (${pct(freeBytes, h.fileSize).toFixed(0)}% of the file) is free pages left behind by deletes. <code>VACUUM</code> would give it back to the disk; so would <code>PRAGMA auto_vacuum</code>, set before the tables are created.`);
    const big = objs.filter((o) => o.type === "index" && o.bytes > h.fileSize * 0.15);
    for (const o of big) tips.push(`Index <b>${esc(o.name)}</b> takes ${pct(o.bytes, h.fileSize).toFixed(0)}% of the file. If no query uses it, dropping it saves ${fmtBytes(o.bytes)}.`);
    const ov = objs.filter((o) => o.overflow > o.leaf && o.overflow > 8);
    for (const o of ov) tips.push(`<b>${esc(o.name)}</b> stores most of its data on overflow pages (rows larger than a page). Large blobs are often better as files, with the path in the table.`);
    const sparse = objs.filter((o) => o.pages > 16 && o.unused > o.pages * h.pageSize * 0.4);
    for (const o of sparse) tips.push(`<b>${esc(o.name)}</b> pages are under 60% full on average, typically after many deletes or random-order inserts. <code>VACUUM</code> repacks them.`);
    return tips.length ? "<b>Notes</b><br>" + tips.join("<br>") : "";
  }

  // ── Browse
  let bt = null, browseRows = [], shown = [], cols = [];
  function setupBrowse() {
    const tables = db.schema.filter((o) => o.type === "table" && o.rootpage && !o.virtual);
    $("#btable").innerHTML = tables.map((t) => `<option value="${esc(t.name)}">${esc(t.name)}</option>`).join("");
    const big = tables.map((t) => [t, map.objects.find((o) => o.name === t.name)]).sort((a, b) => (b[1] ? b[1].entries : 0) - (a[1] ? a[1].entries : 0))[0];
    if (big) $("#btable").value = big[0].name;
    loadTable();
  }
  const ROW_LIMIT = 500000;
  function loadTable() {
    const name = $("#btable").value;
    bt = db.schema.find((o) => o.type === "table" && o.name === name);
    browseRows = [];
    if (!bt) return;
    try {
      for (const r of db.tableRows(name)) { browseRows.push(r); if (browseRows.length >= ROW_LIMIT) break; }
    } catch (e) { toast(`Reading ${name}: ${e.message}`, true); }
    cols = bt.columns ? bt.columns.map((c) => c.name) : (browseRows[0] ? browseRows[0].values.map((_, i) => "c" + i) : []);
    $("#bfilter").value = "";
    applyFilter();
    document.querySelectorAll(".obj").forEach((el) => el.classList.toggle("on", el.dataset.name === name));
  }
  const cellText = (v) => (v === null ? "NULL" : v instanceof Uint8Array ? blobText(v) : typeof v === "number" ? String(v) : String(v));
  function blobText(b) {
    const kind = b[0] === 0x89 && b[1] === 0x50 ? "PNG image" : b[0] === 0xff && b[1] === 0xd8 ? "JPEG image" : b[0] === 0x25 && b[1] === 0x50 ? "PDF" : b[0] === 0x50 && b[1] === 0x4b ? "zip" : b[0] === 0x62 && b[1] === 0x70 ? "plist" : "";
    return `blob ${fmtBytes(b.length)}${kind ? " · " + kind : ""} · ${Array.from(b.subarray(0, 12), (x) => x.toString(16).padStart(2, "0")).join(" ")}${b.length > 12 ? "…" : ""}`;
  }
  function applyFilter() {
    const q = $("#bfilter").value.trim().toLowerCase();
    shown = !q ? browseRows : browseRows.filter((r) => (r.rowid != null && String(r.rowid).includes(q)) || r.values.some((v) => v !== null && !(v instanceof Uint8Array) && String(v).toLowerCase().includes(q)));
    const o = map.objects.find((x) => x.name === bt.name);
    $("#bcount").textContent = `${fmtN(shown.length)} of ${fmtN(browseRows.length)} rows${browseRows.length >= ROW_LIMIT ? ` (first ${fmtN(ROW_LIMIT)} shown)` : ""}${o ? ` · ${fmtN(o.pages)} pages` : ""}`;
    $("#grid").scrollTop = 0;
    drawGrid();
  }
  const RH = 24;
  function drawGrid() {
    if (!bt || $("#pane-browse").hidden) return;
    const g = $("#grid");
    const first = Math.max(0, Math.floor(g.scrollTop / RH) - 10);
    const count = Math.ceil(g.clientHeight / RH) + 20;
    const last = Math.min(shown.length, first + count);
    const rowidCol = !bt.withoutRowid;
    const head = `<tr>${rowidCol ? `<th title="rowid: click a value to see the row on its page">rowid</th>` : ""}${cols.map((c, i) => `<th>${esc(c)}<small>${esc((bt.columns && bt.columns[i] && bt.columns[i].type) || "")}</small></th>`).join("")}</tr>`;
    let body = `<tr style="height:${first * RH}px"></tr>`;
    for (let i = first; i < last; i++) {
      const r = shown[i];
      body += `<tr>${rowidCol ? `<td class="rid" data-i="${i}">${esc(String(r.rowid))}</td>` : ""}${r.values.map((v) => `<td class="${v === null ? "null" : typeof v === "number" || typeof v === "bigint" ? "num" : v instanceof Uint8Array ? "blob" : ""}" title="${esc(cellText(v).slice(0, 2000))}">${esc(cellText(v).slice(0, 300))}</td>`).join("")}</tr>`;
    }
    body += `<tr style="height:${(shown.length - last) * RH}px"></tr>`;
    $("#gridin").innerHTML = `<table><thead>${head}</thead><tbody>${body}</tbody></table>`;
    g.querySelectorAll("td.rid").forEach((td) => td.addEventListener("click", () => { const r = shown[+td.dataset.i]; show("pages"); inspect(r.page, r.offset); }));
  }
  $("#grid").addEventListener("scroll", () => requestAnimationFrame(drawGrid));
  $("#btable").addEventListener("change", loadTable);
  $("#bfilter").addEventListener("input", applyFilter);
  const download = (name, text, type) => { const a = document.createElement("a"); a.href = URL.createObjectURL(new Blob([text], { type })); a.download = name; a.click(); setTimeout(() => URL.revokeObjectURL(a.href), 1000); };
  const hex = (b) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  function toCSV(header, rows) {
    const q = (v) => { const s = v === null ? "" : v instanceof Uint8Array ? "X'" + hex(v) + "'" : String(v); return /[",\n\r]/.test(s) ? '"' + s.replace(/"/g, '""') + '"' : s; };
    return [header.map(q).join(","), ...rows.map((r) => r.map(q).join(","))].join("\r\n");
  }
  const jsonVal = (v) => (v instanceof Uint8Array ? { base64: btoa(String.fromCharCode(...v)) } : typeof v === "bigint" ? String(v) : v);
  $("#csv").addEventListener("click", () => { if (!bt) return; const rid = !bt.withoutRowid; download(bt.name + ".csv", toCSV(rid ? ["rowid", ...cols] : cols, shown.map((r) => (rid ? [r.rowid, ...r.values] : r.values))), "text/csv"); });
  $("#json").addEventListener("click", () => { if (!bt) return; download(bt.name + ".json", JSON.stringify(shown.map((r) => { const o = {}; if (!bt.withoutRowid) o.rowid = jsonVal(r.rowid); cols.forEach((c, i) => (o[c] = jsonVal(r.values[i]))); return o; }), null, 1), "application/json"); });

  // ── Pages
  let highlight = null, cell = 10, mapCols = 1, selected = 0;
  function setupPages() {
    highlight = null; selected = 0;
    const legend = map.objects.slice().sort((a, b) => b.bytes - a.bytes).slice(0, 14).map((o) => `<span><i style="background:${colors.get(o.name)}"></i>${esc(o.name)}</span>`);
    if (map.free.pages) legend.push(`<span><i style="background:${ROLE_COLOR["freelist leaf"]}"></i>free</span>`);
    if (map.ptrmap) legend.push(`<span><i style="background:${ROLE_COLOR["pointer map"]}"></i>pointer map</span>`);
    if (map.orphans) legend.push(`<span><i style="background:${ROLE_COLOR.unreferenced}"></i>unreferenced</span>`);
    $("#legend").innerHTML = legend.join("");
    $("#inspect").innerHTML = `<div class="dim">Click a page on the map to see its bytes. Each square is one ${fmtBytes(db.header.pageSize)} page, in file order.</div>`;
  }
  function drawMap() {
    if (!db) return;
    const cv = $("#map"), n = db.header.pageCount;
    const W = cv.parentElement.clientWidth || 400;
    cell = n <= 400 ? 18 : n <= 1600 ? 11 : n <= 6400 ? 6 : n <= 25600 ? 3 : 2;
    mapCols = Math.max(1, Math.floor(W / cell));
    let rows = Math.ceil(n / mapCols);
    while (rows * cell > 2000 && cell > 1) { cell--; mapCols = Math.floor(W / cell); rows = Math.ceil(n / mapCols); }
    const dpr = window.devicePixelRatio || 1;
    cv.width = mapCols * cell * dpr; cv.height = rows * cell * dpr;
    cv.style.width = mapCols * cell + "px"; cv.style.height = rows * cell + "px";
    const g = cv.getContext("2d");
    g.scale(dpr, dpr);
    const gap = cell >= 6 ? 1 : 0;
    for (let p = 1; p <= n; p++) {
      const i = p - 1, x = (i % mapCols) * cell, y = Math.floor(i / mapCols) * cell;
      const o = map.owner[p];
      const dimmed = highlight && !(o && o.name === highlight);
      g.globalAlpha = dimmed ? 0.18 : 1;
      g.fillStyle = pageColor(p);
      g.fillRect(x, y, cell - gap, cell - gap);
      if (map.role[p] && map.role[p].includes("interior") && cell >= 8 && !dimmed) { g.fillStyle = "rgba(0,0,0,.35)"; g.fillRect(x + cell / 2 - 2, y + cell / 2 - 2, 3, 3); }
    }
    g.globalAlpha = 1;
    if (selected) {
      const i = selected - 1;
      g.strokeStyle = "#fff"; g.lineWidth = 2;
      g.strokeRect((i % mapCols) * cell + 1, Math.floor(i / mapCols) * cell + 1, cell - 2 - gap, cell - 2 - gap);
    }
  }
  const pageAt = (e) => {
    const r = $("#map").getBoundingClientRect();
    const c = Math.floor((e.clientX - r.left) / cell), rw = Math.floor((e.clientY - r.top) / cell);
    const p = rw * mapCols + c + 1;
    return c >= 0 && c < mapCols && p >= 1 && p <= db.header.pageCount ? p : 0;
  };
  $("#map").addEventListener("mousemove", (e) => {
    const p = pageAt(e);
    $("#maphover").textContent = p ? `page ${fmtN(p)} · ${map.role[p] || "?"}${map.owner[p] && map.owner[p].type !== "free" ? " of " + map.owner[p].name : ""} · bytes ${fmtN((p - 1) * db.header.pageSize)}–${fmtN(p * db.header.pageSize - 1)}` : "";
  });
  $("#map").addEventListener("click", (e) => { const p = pageAt(e); if (p) inspect(p); });
  window.addEventListener("resize", () => { if (!$("#pane-pages").hidden) drawMap(); });

  const HEX_LIMIT = 8192;
  function inspect(n, focusOffset, full) {
    selected = n;
    if (!$("#pane-pages").hidden) drawMap();
    const L = db.layout(n), p = db.page(n), ps = db.header.pageSize;
    const h = L.btree;
    const owner = map.owner[n];
    const chips = [];
    if (h) {
      chips.push(`${h.cells} cells`);
      const free = L.regions.filter((r) => r.kind === "freeblock" || r.kind === "unallocated").reduce((a, r) => a + r.to - r.from, 0) + h.fragmented;
      chips.push(`${fmtBytes(free)} free (${pct(free, ps).toFixed(0)}%)`);
      if (h.firstFreeblock) chips.push(`${L.regions.filter((r) => r.kind === "freeblock").length} freeblocks`);
      if (h.fragmented) chips.push(`${h.fragmented} fragmented bytes`);
      if (!h.leaf) chips.push(`<span class="chip link" data-go="${h.rightChild}">right child → ${h.rightChild}</span>`);
    }
    if (L.role === "overflow") { const next = ((p[0] << 24) >>> 0) + (p[1] << 16) + (p[2] << 8) + p[3]; chips.push(next ? `<span class="chip link" data-go="${next}">next overflow → ${next}</span>` : "last page of its chain"); }
    // Hex dump, colored by region
    const limit = full ? ps : Math.min(ps, HEX_LIMIT);
    const regionOf = new Int32Array(limit).fill(-1);
    L.regions.forEach((r, i) => { for (let b = r.from; b < Math.min(r.to, limit); b++) regionOf[b] = i; });
    let out = "";
    for (let row = 0; row < limit; row += 16) {
      let hx = "", asc = "";
      let cur = -2;
      for (let b = row; b < row + 16; b++) {
        const ri = regionOf[b];
        if (ri !== cur) {
          if (cur !== -2) hx += "</span>";
          const r = L.regions[ri];
          hx += ri >= 0 ? `<span data-r="${ri}" class="${r.kind}${r.kind === "cell" && r.index % 2 ? " alt" : ""}">` : `<span>`;
          cur = ri;
        }
        hx += p[b].toString(16).padStart(2, "0") + (b % 16 === 15 ? "" : b % 8 === 7 ? "  " : " ");
        asc += p[b] >= 32 && p[b] < 127 ? String.fromCharCode(p[b]) : "·";
      }
      hx += "</span>";
      out += `<span class="o">${row.toString(16).padStart(5, "0")}</span>  ${hx}  <span class="o">${esc(asc)}</span>\n`;
    }
    const regionRows = L.regions.map((r, i) => {
      let vals = "";
      if (r.kind === "cell") {
        const c = r.cell;
        const bits = [];
        if (c.left) bits.push(`<span class="chip link" data-go="${c.left}">child ${c.left}</span>`);
        if (c.rowid != null) bits.push(`rowid ${c.rowid}`);
        if (r.record) bits.push(esc(r.record.values.map((v) => (v === null ? "NULL" : v instanceof Uint8Array ? `blob(${v.length})` : typeof v === "string" ? JSON.stringify(v.length > 40 ? v.slice(0, 40) + "…" : v) : String(v))).join(", ")));
        if (c.overflow) bits.push(`<span class="chip link" data-go="${c.overflow}">overflow → ${c.overflow}</span>`);
        if (r.error) bits.push(`<span style="color:var(--bad)">${esc(r.error)}</span>`);
        vals = bits.join(" · ");
      }
      return `<div class="rg" data-r="${i}"><span class="at">${r.from}–${r.to - 1}</span><span><b>${esc(r.label)}</b> <span class="dim">${r.to - r.from} B</span>${vals ? `<div class="vals">${vals}</div>` : ""}</span></div>`;
    }).join("");
    $("#inspect").innerHTML = `<h3>Page ${fmtN(n)} <span class="dim" style="font-weight:400">· ${esc(L.role || "?")}${owner && owner.type !== "free" ? ` of <b style="color:${colors.get(owner.name)}">${esc(owner.name)}</b>` : ""}</span></h3>
      <div class="chips">${chips.map((c) => (c.startsWith("<span") ? c : `<span class="chip">${c}</span>`)).join("")}<span class="chip link" data-go="${n - 1}">← prev</span><span class="chip link" data-go="${n + 1}">next →</span></div>
      <div class="hex" id="hexdump">${out}</div>${limit < ps ? `<button id="hexall" style="margin-top:6px">Show all ${fmtBytes(ps)}</button>` : ""}
      <div class="regions">${regionRows}</div>`;
    $("#inspect").querySelectorAll("[data-go]").forEach((el) => el.addEventListener("click", (e) => { e.stopPropagation(); const g = +el.dataset.go; if (g >= 1 && g <= db.header.pageCount) inspect(g); }));
    if ($("#hexall")) $("#hexall").addEventListener("click", () => inspect(n, focusOffset, true));
    const hl = (i, on) => {
      $("#inspect").querySelectorAll(`[data-r="${i}"]`).forEach((el) => el.classList.toggle("hl", on));
    };
    $("#inspect").querySelectorAll(".rg").forEach((el) => {
      el.addEventListener("mouseenter", () => hl(el.dataset.r, true));
      el.addEventListener("mouseleave", () => hl(el.dataset.r, false));
      el.addEventListener("click", () => { const s = $("#hexdump").querySelector(`span[data-r="${el.dataset.r}"]`); if (s) s.scrollIntoView({ block: "center" }); });
    });
    $("#hexdump").querySelectorAll("span[data-r]").forEach((el) => {
      el.addEventListener("mouseenter", () => hl(el.dataset.r, true));
      el.addEventListener("mouseleave", () => hl(el.dataset.r, false));
      el.addEventListener("click", () => { const rg = $("#inspect").querySelector(`.rg[data-r="${el.dataset.r}"]`); if (rg) rg.scrollIntoView({ block: "nearest" }); });
    });
    if (focusOffset != null) {
      const i = L.regions.findIndex((r) => r.from === focusOffset);
      if (i >= 0) {
        hl(i, true);
        const s = $("#hexdump").querySelector(`span[data-r="${i}"]`); if (s) s.scrollIntoView({ block: "center" });
        const rg = $("#inspect").querySelector(`.rg[data-r="${i}"]`); if (rg) rg.scrollIntoView({ block: "nearest" });
      }
    }
  }

  // ── Recover
  function renderRecover() {
    const pane = $("#pane-recover");
    pane.innerHTML = `<div class="dim">Scanning free space…</div>`;
    setTimeout(() => {
      const t0 = performance.now();
      try { carved = db.carve(); } catch (e) { pane.innerHTML = `<div class="problems">${esc(e.message)}</div>`; return; }
      const ms = performance.now() - t0;
      const byTable = new Map();
      for (const c of carved) { if (!byTable.has(c.table)) byTable.set(c.table, []); byTable.get(c.table).push(c); }
      const intro = `<div class="rec-intro">When SQLite deletes a row it usually doesn't erase it: the space is marked free and reused later. Strata scans that free space (freeblocks inside pages, unallocated gaps, free pages${db.wal ? ", and old page images in the WAL" : ""}) for byte sequences that decode as a row of one of your tables. <b>${fmtN(carved.length)}</b> record${carved.length === 1 ? "" : "s"} found${ms >= 50 ? ` in ${(ms / 1000).toFixed(1)} s` : ""}${carved.droppedTables && carved.droppedTables.length ? `, including rows of ${carved.droppedTables.length} dropped table${carved.droppedTables.length === 1 ? "" : "s"} (${carved.droppedTables.map((d) => "<b>" + esc(d.originalName) + "</b>").join(", ")}), whose definition${carved.droppedTables.length === 1 ? " was" : "s were"} recovered too` : ""}. Some may be older versions of rows that still exist (an UPDATE also leaves the old copy behind). When the start of a record was overwritten, its header is rebuilt from the table definition and the rowid is shown as "?".</div>`;
      const rank = (list) => (list[0].unknown ? 3 : list[0].table === "sqlite_schema" ? 2 : list[0].dropped ? 1 : 0);
      const sections = [...byTable].sort((a, b) => rank(a[1]) - rank(b[1]) || b[1].length - a[1].length).map(([name, list]) => {
        const t = db.schema.find((o) => o.type === "table" && o.name === name) || (carved.droppedTables || []).find((d) => d.name === name) || (name === "sqlite_schema" ? { columns: ["type", "name", "tbl_name", "rootpage", "sql"].map((n) => ({ name: n })) } : null);
        const width = Math.max(...list.map((r) => r.values.length));
        const cs = t ? t.columns.map((c) => c.name) : Array.from({ length: width }, (_, i) => "column " + (i + 1));
        return `<div class="rec-table"><h3>${esc(name)} <span class="dim">· ${fmtN(list.length)} recovered${t ? (t.dropped ? " · this table was dropped; its definition was recovered from free space too" : name === "sqlite_schema" ? " · old schema entries: tables and indexes that were dropped or altered" : "") : " · rows that match no table in the schema: often a table that was dropped"}</span> <button data-csv="${esc(name)}">Export CSV</button></h3>
          <div class="grid" style="height:auto;max-height:420px"><table><thead><tr><th>rowid</th>${cs.map((c) => `<th>${esc(c)}</th>`).join("")}<th>found in</th></tr></thead><tbody>
          ${list.slice(0, 2000).map((r) => `<tr><td class="rid" data-p="${r.page}" data-o="${r.offset}">${r.rowid == null ? "?" : r.rowid}</td>${cs.map((_, i) => { const v = r.values[i]; if (t && t.ipk === i && (v === null || v === undefined)) return `<td class="null">?</td>`; return `<td class="${v === null || v === undefined ? "null" : typeof v === "number" ? "num" : v instanceof Uint8Array ? "blob" : ""}">${esc(cellText(v === undefined ? null : v).slice(0, 200))}</td>`; }).join("")}<td class="where">page ${r.page}, ${esc(r.where)}</td></tr>`).join("")}
          </tbody></table></div></div>`;
      });
      pane.innerHTML = intro + (sections.join("") || `<div class="dim">Nothing found. Either nothing was deleted, the space was reused, or the database uses <code>secure_delete</code> (which overwrites deleted content with zeros).</div>`);
      pane.querySelectorAll("td.rid").forEach((td) => td.addEventListener("click", () => { show("pages"); inspect(+td.dataset.p); }));
      pane.querySelectorAll("[data-csv]").forEach((b) => b.addEventListener("click", () => {
        const name = b.dataset.csv, list = byTable.get(name);
        const t = db.schema.find((o) => o.type === "table" && o.name === name) || (carved.droppedTables || []).find((d) => d.name === name);
        const width = Math.max(...list.map((r) => r.values.length));
        const cs = t ? t.columns.map((c) => c.name) : Array.from({ length: width }, (_, i) => "column_" + (i + 1));
        download(name.replace(/[^\w-]+/g, "_") + "-recovered.csv", toCSV(["rowid", ...cs, "page", "found_in"], list.map((r) => [r.rowid, ...cs.map((_, i) => (r.values[i] === undefined ? null : r.values[i])), r.page, r.where])), "text/csv");
      }));
      document.querySelector('#tabs button[data-tab="recover"]').innerHTML = `Recover<span class="cnt">${fmtN(carved.length)}</span>`;
    }, 30);
  }

  // ── History: the WAL replayed transaction by transaction
  function renderHistory() {
    historyShown = true;
    const pane = $("#pane-history"), w = db.header.wal;
    if (!w) {
      pane.innerHTML = `<div class="rec-intro">${db.header.walMode ? "<b>This database is in WAL mode, but no <code>-wal</code> file was opened with it.</b> " : ""}History comes from the write-ahead log. In WAL mode, SQLite appends the pages each transaction changes to <code>name.db-wal</code>, and copies them into the main file only at a checkpoint. Open the database together with its <code>-wal</code> file (select both, or drop both at once) and Strata replays every transaction still in the log as row-level inserts, updates and deletes, with the old and new values. The sample has one: click <b>Try the sample</b>.</div>`;
      return;
    }
    pane.innerHTML = `<div class="dim">Replaying the log…</div>`;
    setTimeout(() => {
      const t0 = performance.now();
      let h;
      try { h = db.history(); } catch (e) { pane.innerHTML = `<div class="problems">${esc(e.message)}</div>`; return; }
      const ms = performance.now() - t0;
      const total = h.transactions.reduce((a, t) => a + t.changes.length + t.more, 0);
      const colsOf = (name) => { const t = db.schema.find((o) => o.type === "table" && o.name === name); return t && t.columns ? t.columns.map((c) => c.name) : null; };
      const val = (v) => `<span class="${v === null ? "null" : typeof v === "number" ? "num" : ""}">${esc(cellText(v === undefined ? null : v).slice(0, 120))}</span>`;
      const row = (c) => {
        const cs = colsOf(c.table);
        const name = (i) => (cs && cs[i] ? cs[i] : "c" + (i + 1));
        let body;
        if (c.op === "update") {
          const diffs = c.new.map((v, i) => [i, c.old[i], v]).filter(([, a, b]) => cellText(a === undefined ? null : a) !== cellText(b));
          body = diffs.map(([i, a, b]) => `<b>${esc(name(i))}</b> <s>${val(a)}</s> → ${val(b)}`).join(" · ");
        } else {
          const v = c.op === "insert" ? c.new : c.old;
          body = v.map((x, i) => `<span class="dim">${esc(name(i))}</span> ${val(x)}`).join(" · ");
        }
        return `<tr class="${c.op}"><td class="op">${{ insert: "+", update: "~", delete: "−" }[c.op]}</td><td>${esc(c.table)}</td><td class="num">${c.rowid ?? ""}</td><td>${body}</td></tr>`;
      };
      const summary = (t) => {
        const by = {};
        for (const c of t.changes) { const k = c.table; by[k] = by[k] || { insert: 0, update: 0, delete: 0 }; by[k][c.op]++; }
        const parts = Object.entries(by).map(([k, n]) => `${esc(k)}: ${[n.insert && `${n.insert} inserted`, n.update && `${n.update} updated`, n.delete && `${n.delete} deleted`].filter(Boolean).join(", ")}`);
        for (const n of t.created) parts.unshift(`created table <b>${esc(n)}</b>`);
        for (const n of t.dropped) parts.unshift(`dropped table <b>${esc(n)}</b>`);
        return parts.join(" · ") || `<span class="dim">no row changes (index, freelist or schema pages only)</span>`;
      };
      pane.innerHTML = `<div class="rec-intro">The write-ahead log holds <b>${fmtN(h.transactions.length)}</b> committed transaction${h.transactions.length === 1 ? "" : "s"} that ${h.transactions.length === 1 ? "hasn't" : "haven't"} been checkpointed into the main file yet. Strata applied them one at a time and compared every table each one touched, before and after: <b>${fmtN(total)}</b> row change${total === 1 ? "" : "s"}${ms >= 50 ? `, in ${(ms / 1000).toFixed(1)} s` : ""}. Rows that only moved between pages are not changes. ${w.uncommitted ? `${fmtN(w.uncommitted)} frame${w.uncommitted === 1 ? " belongs" : "s belong"} to a transaction that never committed. ` : ""}${w.stale ? `${fmtN(w.stale)} stale frame${w.stale === 1 ? "" : "s"} from before the last checkpoint ${w.stale === 1 ? "is" : "are"} searched on the Recover tab. ` : ""}Without the WAL, the main file alone shows the database as it was before transaction 1.</div>
        ${h.problems.length ? `<div class="problems">${h.problems.map(esc).join("<br>")}</div>` : ""}
        ${h.transactions.map((t) => `<details class="txn" ${t.changes.length && h.transactions.length <= 30 ? "open" : ""}><summary><b>Transaction ${t.number}</b> <span class="dim">· ${t.frames} page${t.frames === 1 ? "" : "s"} written</span> · ${summary(t)}</summary>
          ${t.changes.length ? `<table class="t hist"><tbody>${t.changes.slice(0, 1000).map(row).join("")}</tbody></table>` : ""}${t.changes.length > 1000 || t.more ? `<div class="dim">… ${fmtN(t.changes.length - Math.min(1000, t.changes.length) + t.more)} more</div>` : ""}</details>`).join("")}`;
    }, 30);
  }

  // ── Schema
  function renderSchema() {
    const kw = /\b(CREATE|TABLE|INDEX|UNIQUE|VIEW|TRIGGER|VIRTUAL|USING|PRIMARY|KEY|NOT|NULL|DEFAULT|REFERENCES|WITHOUT|ROWID|ON|INTEGER|TEXT|REAL|BLOB|INT|AUTOINCREMENT|CHECK|FOREIGN|BEGIN|END|AFTER|BEFORE|INSERT|UPDATE|DELETE|INTO|VALUES|SELECT|FROM|WHERE|AS|IF|EXISTS|COLLATE|AND|OR)\b/gi;
    const hl = (sql) => esc(sql || "(no SQL: created automatically)").replace(/(&quot;.*?&quot;|'[^']*')/g, '<span class="str">$1</span>').replace(kw, (m) => `<span class="kw">${m}</span>`);
    $("#pane-schema").innerHTML = db.schema.map((o) => {
      const st = map.objects.find((x) => x.name === o.name);
      return `<div class="schema-h">${esc(o.name)} <small>${o.type}${o.rootpage ? `, root page ${o.rootpage}` : ""}${st ? `, ${fmtN(st.entries)} ${o.type === "index" ? "entries" : "rows"}` : ""}</small></div><div class="sql">${hl(o.sql)}</div>`;
    }).join("") || `<div class="dim">Empty schema.</div>`;
  }

  window.strataApp = { openBuffer, openFiles, show, inspect, loadTable, get db() { return db; }, get map() { return map; }, setHighlight: (h) => { highlight = h; drawMap(); }, renderRecover, renderHistory };
})();
