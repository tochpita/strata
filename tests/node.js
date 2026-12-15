#!/usr/bin/env node
// Run the Strata test suite in Node: `node tests/node.js`
const fs = require("fs"), path = require("path");
const S = require("../strata.js");
const run = require("./runner.js");
const dir = path.join(__dirname, "fixtures");
const load = async (name) => {
  const expected = JSON.parse(fs.readFileSync(path.join(dir, name + ".json"), "utf8"));
  const read = (f) => new Uint8Array(fs.readFileSync(path.join(dir, f)));
  return { db: read(name), wal: expected.wal ? read(name + "-wal") : null, expected };
};
S.init(fs.readFileSync(path.join(__dirname, "..", "strata.wasm"))).then(() => run(S, load)).then((results) => {
  for (const r of results) console.log(`${r.ok ? "✓" : "✖"} ${r.name}${r.ok ? "" : "  — " + r.detail}`);
  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed} / ${results.length} passed`);
  process.exit(failed ? 1 : 0);
});
