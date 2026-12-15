#!/usr/bin/env node
// Run the Strata test suite in Node: `node tests/node.js`
const fs = require("fs"), path = require("path");
const S = require("../sqlite.js");
const run = require("./runner.js");
const dir = path.join(__dirname, "fixtures");
const load = async (name) => ({ db: new Uint8Array(fs.readFileSync(path.join(dir, name))), expected: JSON.parse(fs.readFileSync(path.join(dir, name + ".json"), "utf8")) });
run(S, load).then((results) => {
  for (const r of results) console.log(`${r.ok ? "✓" : "✖"} ${r.name}${r.ok ? "" : "  — " + r.detail}`);
  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed} / ${results.length} passed`);
  process.exit(failed ? 1 : 0);
});
