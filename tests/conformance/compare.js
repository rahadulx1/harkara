// Runs every corpus collection with Newman and with Harkara against the echo server, then compares
// the requests the server received and the assertion results. Usage: node compare.js [corpus file...]
const { spawn, execFile } = require('child_process');
const fs = require('fs'), os = require('os'), path = require('path'), http = require('http');
const newman = require('newman');

const root = path.resolve(__dirname, '../..');
const bin = (name) => path.join(root, 'target', process.env.PROFILE || 'debug', name);
const corpus = path.join(root, 'tests/corpus');
const files = process.argv.length > 2 ? process.argv.slice(2).map((f) => path.resolve(f))
  : fs.readdirSync(corpus).filter((f) => f.endsWith('.postman_collection.json')).map((f) => path.join(corpus, f));

// Values that differ on every run or name the client.
const RANDOM = new Set(['user-agent', 'postman-token']);

const get = (url) => new Promise((ok, fail) => http.get(url, (r) => {
  let s = ''; r.on('data', (d) => (s += d)).on('end', () => ok(s));
}).on('error', fail));

function normalize(r) {
  const type = r.headers.find(([k]) => k.toLowerCase() === 'content-type');
  const boundary = type && /boundary="?([^";]+)/.exec(type[1]);
  // latin1 keeps every byte distinct.
  const clean = (s) => (boundary ? s.split(boundary[1]).join('BOUNDARY') : s);
  const length = (k, v) => (boundary && k.toLowerCase() === 'content-length' ? String(v - (Buffer.from(r.bodyBase64, 'base64').toString('latin1').split(boundary[1]).length - 1) * boundary[1].length) : v);
  return [`${r.method} ${r.path}`,
    ...r.headers.filter(([k]) => !RANDOM.has(k.toLowerCase())).map(([k, v]) => `${k}: ${clean(length(k, v))}`),
    '', clean(Buffer.from(r.bodyBase64, 'base64').toString('latin1'))];
}

// Newman reports script errors after a script's assertions and Harkara before, so results are
// sorted within each request.
function ordered(results) {
  const groups = [];
  for (const [name, text] of results) {
    if (!groups.length || groups[groups.length - 1].name !== name) groups.push({ name, lines: [] });
    groups[groups.length - 1].lines.push(`${name}: ${text}`);
  }
  return groups.flatMap((g) => g.lines.sort());
}

// Reads events rather than the summary, which repeats a request's results once per pm.sendRequest.
function runNewman(file, vars, dir) {
  const out = [];
  return new Promise((ok, fail) => newman.run({
    collection: JSON.parse(fs.readFileSync(file)), envVar: vars.map(([key, value]) => ({ key, value })), workingDir: dir, reporters: [],
  }, (e) => (e ? fail(e) : ok(ordered(out))))
    .on('assertion', (e, a) => out.push([a.item.name, `${a.assertion}: ${a.skipped ? 'skipped' : e ? e.message : 'ok'}`]))
    .on('script', (e, a) => e && out.push([a.item.name, `script ${e.name}`]))
    .on('request', (e, a) => e && out.push([a.item.name, 'request error'])));
}

function runHarkara(file, vars, dir) {
  const out = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'harkara-')), 'r.json');
  const args = ['run', file, '-r', 'json', '--reporter-json-export', out, '--working-dir', dir, '-x',
    ...vars.flatMap(([k, v]) => ['--env-var', `${k}=${v}`])];
  return new Promise((ok, fail) => execFile(bin('harkara'), args, (e, _, stderr) => {
    if (e) return fail(new Error(stderr));
    ok(ordered(JSON.parse(fs.readFileSync(out)).run.executions.flatMap((x) => [
      ...(x.requestError ? ['request error'] : []),
      ...x.scriptErrors.map((r) => `script ${r.name}`),
      ...x.assertions.map((a) => `${a.assertion}: ${a.skipped ? 'skipped' : a.error ? a.error.message : 'ok'}`),
    ].map((text) => [x.item.name, text]))));
  }));
}

function diff(label, a, b) {
  let count = 0;
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    if (a[i] === b[i]) continue;
    if (count++ < 6) console.log(`  ${label} [${i}]\n    newman : ${JSON.stringify(a[i])}\n    harkara: ${JSON.stringify(b[i])}`);
  }
  return count;
}

diff.show = !!process.env.FULL; // print whole requests side by side

(async () => {
  const server = spawn(bin('echo-server'), ['0']);
  const address = await new Promise((ok) => server.stdout.once('data', (d) => ok(/[\d.]+:\d+/.exec(d)[0])));
  const base = `http://${address}`;
  let bad = 0, requests = 0, assertions = 0;
  for (const source of files) {
    // Scripts read `origin` as a collection variable.
    const collection = JSON.parse(fs.readFileSync(source));
    for (const v of collection.variable || []) if (v.key === 'origin') v.value = base;
    const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'harkara-')), 'c.json');
    fs.writeFileSync(file, JSON.stringify(collection));
    const vars = [['base', base], ['host', new URL(base).host]], dir = path.dirname(source);
    const results = [], logs = [];
    for (const runner of [runNewman, runHarkara]) {
      await get(`${base}/__log`);
      results.push(await runner(file, vars, dir));
      logs.push(JSON.parse(await get(`${base}/__log`)).map(normalize));
    }
    console.log(path.basename(source));
    let n = diff('assertion', ...results);
    if (logs[0].length !== logs[1].length) { n++; console.log(`  request count: newman ${logs[0].length}, harkara ${logs[1].length}`); }
    for (let i = 0; i < Math.min(logs[0].length, logs[1].length); i++) {
      if (diff.show && logs[0][i].join() !== logs[1][i].join()) console.log(`  ${logs[0][i][0]}\n    ${logs[0][i].slice(1).join(' | ')}\n    ${logs[1][i].slice(1).join(' | ')}`);
      else n += diff(logs[0][i][0], logs[0][i], logs[1][i]);
      if (diff.show) n += logs[0][i].join() !== logs[1][i].join();
    }
    requests += logs[0].length; assertions += results[0].length; bad += n;
    console.log(n ? `  ${n} differences` : `  same: ${logs[0].length} requests, ${results[0].length} results`);
  }
  server.kill();
  console.log(`${requests} requests, ${assertions} results, ${bad} differences`);
  process.exit(bad ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
