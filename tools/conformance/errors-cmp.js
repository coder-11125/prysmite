// usage: node errors-cmp.js files.txt [--show N]
// Compares the first syntax error (message and position) with the npm `flow-parser`. Fixtures it
// can't express use the result recorded next to them (`*.tree.json`). Needs no Rust oracle.
const fs = require('fs'), cp = require('child_process'), path = require('path'), flow = require('flow-parser');
const { flowOptions, skip, cliFlags, recordedTree } = require('./opts');
const BIN = process.env.PRYSMITE_BIN || path.resolve(__dirname, '../../target/release/prysmite');
const args = process.argv.slice(3);
const show = args.includes('--show') ? +args[args.indexOf('--show') + 1] : 20;
const files = fs.readFileSync(process.argv[2], 'utf8').split('\n').filter((f) => f && fs.statSync(f).isFile());
function flowError(f) {
  if (skip(f)) { const e = ((recordedTree(f) || {}).errors || [])[0]; return e && { msg: e.message, line: e.loc.start.line, col: e.loc.start.column }; }
  try {
    const e = (flow.parse(fs.readFileSync(f, 'utf8'), flowOptions(f)).errors || [])[0];
    return e && { msg: e.message, line: e.loc.start.line, col: e.loc.start.column };
  } catch (e) { return e.loc && { msg: e.message.replace(/ \(\d+:\d+\)$/, ''), line: e.loc.line, col: e.loc.column }; }
}
const c = { rejected: 0, message: 0, position: 0, both: 0 };
const diffs = [], groups = {};
for (const f of files) {
  const a = flowError(f);
  if (!a) continue;
  const r = cp.spawnSync(BIN, ['-c', '--color', 'never', ...cliFlags(f), f], { encoding: 'utf8' });
  const m = /error: ([^\n]*)\n\s*--> [^\n]*?:(\d+):(\d+)/.exec(r.stderr);
  if (!m) continue;
  c.rejected++;
  const b = { msg: m[1], line: +m[2], col: +m[3] - 1 };
  const msg = a.msg === b.msg, pos = a.line === b.line && a.col === b.col;
  c.message += msg; c.position += pos; c.both += msg && pos;
  if (!msg || !pos) {
    diffs.push(`${f.replace(/.*test\//, '')} flow=${a.line}:${a.col} ${a.msg} | mine=${b.line}:${b.col} ${b.msg}`);
    if (!msg) { const k = `flow: ${a.msg}  <=  mine: ${b.msg}`; groups[k] = (groups[k] || 0) + 1; }
  }
}
console.log(JSON.stringify(c));
const top = Object.entries(groups).sort((x, y) => y[1] - x[1]).slice(0, show);
top.forEach(([k, n]) => console.log(`${n}  ${k}`));
if (args.includes('--list')) diffs.forEach((d) => console.log(d));
