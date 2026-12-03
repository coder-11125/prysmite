// usage: ORACLE=/path/to/oracle node recover-oracle.js files.txt [--show N] [--list FILE]
// For every fixture Flow's own parser rejects: compares what `--recover` makes of it with what Flow
// makes of it, using Flow's parser run live: the whole error list (message and position), and the
// partial tree (ranges, comments and locations ignored).
const fs = require('fs'), cp = require('child_process'), path = require('path');
const { cliFlags } = require('./opts');
const BIN = process.env.PRYSMITE_BIN || path.resolve(__dirname, '../../target/release/prysmite');
const ORACLE = process.env.ORACLE || '/tmp/prysmite-oracle/target/release/oracle';
const args = process.argv.slice(3);
const show = args.includes('--show') ? +args[args.indexOf('--show') + 1] : 0;
const listOut = args.includes('--list') ? args[args.indexOf('--list') + 1] : null;
const files = fs.readFileSync(process.argv[2], 'utf8').split('\n').filter((f) => f && fs.existsSync(f));
const SKIP = new Set(['loc', 'range', 'start', 'end', 'comments', 'errors', 'sourceType', 'interpreter', 'leadingComments', 'trailingComments', 'innerComments', 'tokens', 'docblock']);
// Newer Flow writes default-valued fields (false, null, []) that older output leaves out.
const empty = (x) => x === false || x === null || x === undefined || (Array.isArray(x) && x.length === 0);
const strip = (v) => {
  if (Array.isArray(v)) return v.map(strip);
  if (v && typeof v === 'object') { const o = {}; for (const k of Object.keys(v).sort()) if (!SKIP.has(k) && !empty(v[k])) o[k] = strip(v[k]); return o; }
  return v;
};
const c = { rejected: 0, sameCount: 0, sameList: 0, sameTree: 0, both: 0, crash: 0 };
const bad = [];
for (const f of files) {
  const optFile = f.replace(/\.js$/, '.options.json');
  const r = cp.spawnSync(ORACLE, fs.existsSync(optFile) ? [f, optFile] : [f], { encoding: 'utf8', maxBuffer: 1 << 30 });
  let t; try { t = JSON.parse(r.stdout); } catch (e) { continue; }
  if (!t.errors || !t.errors.length) continue;
  c.rejected++;
  const m = cp.spawnSync(BIN, ['--recover', '--color', 'never', '--no-loc', '-m', ...cliFlags(f), '--comment-types', '--flow-native', '--utf16', f], { encoding: 'utf8', maxBuffer: 1 << 28, timeout: 20000 });
  const mine = [...m.stderr.matchAll(/error: ([^\n]*)\n\s*--> [^\n]*?:(\d+):(\d+)/g)].map((x) => x[2] + ':' + (x[3] - 1) + ' ' + x[1]);
  const flow = t.errors.map((e) => e.loc.start.line + ':' + e.loc.start.column + ' ' + e.message);
  const sameCount = mine.length === flow.length, sameList = JSON.stringify(mine) === JSON.stringify(flow);
  let sameTree = false;
  try { sameTree = JSON.stringify(strip(JSON.parse(m.stdout).body)) === JSON.stringify(strip(t.body)); } catch (e) { c.crash++; }
  c.sameCount += sameCount; c.sameList += sameList; c.sameTree += sameTree; c.both += sameList && sameTree;
  if (!sameList || !sameTree) bad.push({ f, flow, mine, sameList, sameTree });
}
console.log(JSON.stringify(c));
if (listOut) fs.writeFileSync(listOut, JSON.stringify(bad));
for (const b of bad.slice(0, show)) console.log(b.f.replace(/.*test\//, ''), b.sameList ? '' : 'LIST', b.sameTree ? '' : 'TREE', '\n  flow:', b.flow.join(' | ').slice(0, 300), '\n  mine:', b.mine.join(' | ').slice(0, 300));
