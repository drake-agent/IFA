// Structure rules read from the source, like tests/layers.rs for the Rust crate: modules depend one way
// (a module may import its own layer or a lower one, never a higher one, and no cycle may form), only
// lib/settings.mjs touches process.env, the shared wait limits come from settings LIMITS, and
// app-api/README.md lists the same modules, environment variables and MCP tools as the code.
import { test, mock } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { basename, dirname, join, posix } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ENV, LIMITS } from '../lib/settings.mjs';
import { MCP_TOOLS } from '../lib/mcp.mjs';
import { CallQueue } from '../lib/queue.mjs';
import { handleFleetRoute } from '../lib/http-fleet.mjs';
import { createAppApiServer } from '../lib/http.mjs';

const APP_API = join(dirname(fileURLToPath(import.meta.url)), '..');

/** Top to bottom. Every .mjs file in app-api/ and app-api/lib/ sits in exactly one layer. */
const LAYERS = [
  ['entry scripts', ['server.mjs', 'mcp-server.mjs', 'fleet-cli.mjs', 'som-cli.mjs', 'kakao-send.mjs']],
  ['surfaces', ['lib/http.mjs', 'lib/mcp.mjs', 'lib/http-fleet.mjs']],
  [
    'services',
    [
      'lib/fleet.mjs',
      'lib/fleet-rollout.mjs',
      'lib/fleet-workflow.mjs',
      'lib/fleet-store.mjs',
      'lib/queue.mjs',
      'lib/confirmations.mjs',
      'lib/pause.mjs',
      'lib/fallback.mjs',
      'lib/som-controller.mjs',
      'lib/som.mjs',
      'lib/som-render.mjs',
      'lib/som-vision.mjs',
    ],
  ],
  ['base', ['lib/ifa-runner.mjs', 'lib/settings.mjs']],
];

const SETTINGS = 'lib/settings.mjs';

/** `{ rel: source }` for every module the layer rule covers. */
function sources() {
  const out = {};
  for (const dir of ['', 'lib']) {
    for (const name of readdirSync(join(APP_API, dir))) {
      if (!name.endsWith('.mjs')) continue;
      const rel = dir ? `${dir}/${name}` : name;
      out[rel] = readFileSync(join(APP_API, rel), 'utf8');
    }
  }
  return out;
}

/**
 * The relative specifiers a source names: `import … from`, bare `import '…'`, `export … from` and
 * `import('…')`, import lists over several lines included.
 */
export function relativeImports(code) {
  const found = [];
  const patterns = [
    /\b(?:import|export)\s+(?:[^'"`;()]*?\bfrom\s*)?(['"])(\.{1,2}\/[^'"]+)\1/g,
    /\bimport\s*\(\s*(['"])(\.{1,2}\/[^'"]+)\1\s*\)/g,
  ];
  for (const re of patterns) {
    for (const m of code.matchAll(re)) found.push(m[2]);
  }
  return found;
}

/** `{ from: Set(to) }` over module paths relative to app-api/. */
function importGraph(files) {
  const graph = {};
  for (const [rel, code] of Object.entries(files)) {
    graph[rel] = new Set(relativeImports(code).map((spec) => posix.normalize(posix.join(posix.dirname(rel), spec))));
  }
  return graph;
}

const short = (rel) => basename(rel, '.mjs');

/** `from -> to` for every import that reaches a layer above the importer's own. */
export function upwardImports(graph, layers) {
  const layerOf = (m) => layers.findIndex(([, mods]) => mods.includes(m));
  const out = [];
  for (const [from, tos] of Object.entries(graph)) {
    for (const to of tos) {
      if (layerOf(to) !== -1 && layerOf(to) < layerOf(from)) out.push(`${short(from)} -> ${short(to)}`);
    }
  }
  return out.sort();
}

/** Each group of modules that reach each other, as its `a -> b` edges. */
export function cycles(graph) {
  const reach = (start) => {
    const seen = new Set();
    const todo = [start];
    while (todo.length) {
      for (const next of graph[todo.pop()] || []) {
        if (!seen.has(next)) {
          seen.add(next);
          todo.push(next);
        }
      }
    }
    return seen;
  };
  const reached = Object.fromEntries(Object.keys(graph).map((m) => [m, reach(m)]));
  const grouped = new Set();
  const out = [];
  for (const m of Object.keys(graph)) {
    if (!reached[m].has(m) || grouped.has(m)) continue;
    const group = [...reached[m]].filter((o) => reached[o]?.has(m));
    group.forEach((g) => grouped.add(g));
    const edges = group.flatMap((a) => [...graph[a]].filter((b) => group.includes(b)).map((b) => `${short(a)} -> ${short(b)}`));
    out.push(edges.sort().join(', '));
  }
  return out;
}

test('the import reader sees every import form', () => {
  const code = [
    "import { a,",
    "  b } from './one.mjs';",
    "import './two.mjs';",
    "export { c } from '../three.mjs';",
    "export * from './four.mjs';",
    "const d = await import('./five.mjs');",
    "import x from 'node:fs';",
  ].join('\n');
  assert.deepEqual(relativeImports(code).sort(), ['../three.mjs', './five.mjs', './four.mjs', './one.mjs', './two.mjs']);
});

test('self-test: an upward import and a cycle are both reported', () => {
  const layers = [
    ['top', ['a']],
    ['bottom', ['b', 'c']],
  ];
  assert.deepEqual(upwardImports({ a: new Set(['b']), b: new Set(['a']), c: new Set() }, layers), ['b -> a']);
  assert.deepEqual(cycles({ a: new Set(), b: new Set(['c']), c: new Set(['b']) }), ['b -> c, c -> b']);
  assert.deepEqual(cycles({ a: new Set(['b']), b: new Set(['c']), c: new Set() }), []);
});

test('every app-api module sits in exactly one layer', () => {
  const listed = LAYERS.flatMap(([, mods]) => mods);
  const twice = listed.filter((m, i) => listed.indexOf(m) !== i);
  assert.deepEqual(twice, [], 'modules listed in more than one layer');
  const files = Object.keys(sources()).sort();
  assert.deepEqual(
    files.filter((f) => !listed.includes(f)),
    [],
    'modules in no layer: add them to LAYERS (and the README module map)',
  );
  assert.deepEqual(
    listed.filter((m) => !files.includes(m)),
    [],
    'LAYERS names modules that do not exist',
  );
});

test('no module imports a layer above its own', () => {
  const graph = importGraph(sources());
  assert.deepEqual(upwardImports(graph, LAYERS), [], 'upward imports (a lower layer uses a higher one)');
});

test('no lib module imports an entry script', () => {
  const entries = LAYERS[0][1];
  const found = Object.entries(importGraph(sources()))
    .filter(([from]) => from.startsWith('lib/'))
    .flatMap(([from, tos]) => [...tos].filter((to) => entries.includes(to)).map((to) => `${short(from)} -> ${short(to)}`));
  assert.deepEqual(found, [], 'lib modules importing an entry script');
});

test('modules form no cycle', () => {
  assert.deepEqual(cycles(importGraph(sources())), [], 'modules that depend on each other (move the shared piece down)');
});

test('only lib/settings.mjs touches process.env', () => {
  const found = [];
  for (const [rel, code] of Object.entries(sources())) {
    if (rel === SETTINGS) continue;
    code.split('\n').forEach((line, i) => {
      if (/\bprocess\.env\b/.test(line)) found.push(`${rel}:${i + 1}: ${line.trim()}`);
    });
  }
  assert.deepEqual(found, [], 'read it through settings env() or childEnv() instead');
});

test('MCP wait and timeout schema maximums equal LIMITS.maxWaitMs', () => {
  const found = [];
  for (const tool of MCP_TOOLS) {
    for (const [prop, schema] of Object.entries(tool.inputSchema?.properties || {})) {
      if (/wait|timeout/.test(prop) && schema.maximum !== undefined) found.push([`${tool.name}.${prop}`, schema.maximum]);
    }
  }
  assert.deepEqual(found, [
    ['som_wait_auth.timeout_ms', LIMITS.maxWaitMs],
    ['fleet_enqueue.wait_ms', LIMITS.maxWaitMs],
  ]);
});

/** Modules whose waits, clamps or TTLs are a LIMITS value. */
const LIMIT_USERS = [
  'fleet-cli.mjs',
  'som-cli.mjs',
  'lib/http.mjs',
  'lib/mcp.mjs',
  'lib/http-fleet.mjs',
  'lib/queue.mjs',
  'lib/confirmations.mjs',
  'lib/som-controller.mjs',
  'lib/fleet-rollout.mjs',
  'lib/som-vision.mjs',
];

/** Numbers that equal a LIMITS value but are not that limit: `[file, text on the line]`. */
const NOT_LIMITS = [
  ['som-cli.mjs', 'new SomStore({ defaultTtlMs: 120_000 })'],
  ['lib/http.mjs', 'waitMs = 15_000'],
  ['lib/http.mjs', 'waitMs: body.waitMs ?? 15_000'],
];

test('modules that use a shared limit take it from LIMITS, not a copied number', () => {
  const files = sources();
  const limits = new Set(Object.values(LIMITS));
  const found = [];
  for (const rel of LIMIT_USERS) {
    files[rel].split('\n').forEach((line, i) => {
      if (/^\s*(\/\/|\*|\/\*)/.test(line) || NOT_LIMITS.some(([f, text]) => f === rel && line.includes(text))) return;
      for (const m of line.matchAll(/(?<![\w.])\d[\d_]*(?![\w.])/g)) {
        if (limits.has(Number(m[0].replaceAll('_', '')))) found.push(`${rel}:${i + 1}: ${line.trim()}`);
      }
    });
    assert.match(files[rel], /\bLIMITS\b/, `${rel} should read its limits from settings LIMITS`);
  }
  assert.deepEqual(found, [], 'use the settings LIMITS value instead of a copy of its number');
});

test('the call queue waits at most LIMITS.maxWaitMs and LIMITS.defaultWaitMs by default', async (t) => {
  mock.timers.enable({ apis: ['setTimeout'] });
  t.after(() => mock.timers.reset());
  const settled = (p) => Promise.race([p.then(() => true), new Promise((r) => setImmediate(() => r(false)))]);
  const never = () => new Promise(() => {});
  const queue = new CallQueue();

  for (const [waitMs, expected] of [
    [LIMITS.maxWaitMs * 10, LIMITS.maxWaitMs],
    [undefined, LIMITS.defaultWaitMs],
  ]) {
    const call = queue.enqueue({ app: 'x', action: 'y', udid: `u${expected}`, waitMs }, never);
    mock.timers.tick(expected - 1);
    assert.equal(await settled(call), false, `still waiting just before ${expected} ms`);
    mock.timers.tick(1);
    assert.equal(await settled(call), true, `returns at ${expected} ms`);
  }
});

test('fleet job waits over HTTP are clamped to LIMITS.maxWaitMs', async () => {
  const seen = [];
  const fleet = {
    enqueue: () => ({ jobId: 'j1', state: 'queued' }),
    waitForJob: async (_id, { timeoutMs }) => {
      seen.push(timeoutMs);
      return { jobId: 'j1', state: 'done' };
    },
  };
  await handleFleetRoute({
    method: 'POST',
    pathname: '/v1/fleet/jobs',
    req: null,
    res: null,
    fleet,
    readJsonBody: async () => ({ workflow: { steps: [] }, waitMs: LIMITS.maxWaitMs * 10 }),
    sendJson: () => {},
  });
  assert.deepEqual(seen, [LIMITS.maxWaitMs]);
});

test('Toss Face ID waits over HTTP are capped at LIMITS.defaultWaitMs', async () => {
  const seen = [];
  const runner = {
    async runRecipe(recipe, args) {
      seen.push([recipe, args.unlockTimeoutMs]);
      return { ok: true, outcome: 'done', outputs: {} };
    },
  };
  // Stub fleet and SoM so the server never opens a real fleet store or touches a phone.
  const { server } = createAppApiServer({
    apiToken: 't1',
    confirmToken: 't2',
    aiFallback: null,
    runner,
    fleet: { close() {} },
    somController: {},
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  try {
    const { port } = server.address();
    for (const path of ['accounts', 'transactions']) {
      for (const unlockTimeoutMs of [LIMITS.defaultWaitMs * 10, undefined]) {
        const res = await fetch(`http://127.0.0.1:${port}/v1/apps/toss/${path}`, {
          method: 'POST',
          headers: { 'content-type': 'application/json', authorization: 'Bearer t1' },
          body: JSON.stringify({ unlockTimeoutMs }),
        });
        await res.arrayBuffer();
      }
    }
  } finally {
    await new Promise((r) => server.close(r));
  }
  assert.deepEqual(seen, [
    ['toss-accounts', LIMITS.defaultWaitMs],
    ['toss-accounts', undefined],
    ['toss-transactions', LIMITS.defaultWaitMs],
    ['toss-transactions', undefined],
  ]);
});

/** The README text under the heading that starts with `heading`, up to the next heading of that level or above. */
function readmeSection(readme, heading) {
  const start = readme.split('\n').findIndex((l) => l.startsWith(heading));
  assert.notEqual(start, -1, `app-api/README.md has no "${heading}" heading`);
  const level = heading.match(/^#+/)[0].length;
  const lines = readme.split('\n').slice(start + 1);
  const end = lines.findIndex((l) => /^#+ /.test(l) && l.match(/^#+/)[0].length <= level);
  return lines.slice(0, end === -1 ? undefined : end).join('\n');
}

const README = readFileSync(join(APP_API, 'README.md'), 'utf8');

test('README module map lists exactly the LAYERS, layer by layer', () => {
  const rows = readmeSection(README, '## 9. 모듈 지도')
    .split('\n')
    .filter((l) => l.startsWith('|') && l.includes('.mjs`'))
    .map((l) => [...l.matchAll(/`([^`]+\.mjs)`/g)].map((m) => m[1]));
  assert.deepEqual(
    rows,
    LAYERS.map(([, mods]) => mods),
    'README module map rows must match LAYERS top to bottom',
  );
});

test('README env table names exactly the settings ENV variables', () => {
  const names = readmeSection(README, '## 8. 환경변수')
    .split('\n')
    .map((l) => l.match(/^\| `([A-Z0-9_]+)` \|/)?.[1])
    .filter(Boolean);
  const env = Object.keys(ENV);
  assert.deepEqual(
    env.filter((n) => !names.includes(n)),
    [],
    'ENV variables missing from the README env table',
  );
  assert.deepEqual(
    names.filter((n) => !env.includes(n)),
    [],
    'README env table names variables settings ENV does not have',
  );
});

test('README MCP tool names and count match MCP_TOOLS', () => {
  const section = readmeSection(README, '### MCP 서버로 바로 붙이기');
  const lines = section.split('\n');
  const head = lines.indexOf('툴 이름:');
  assert.notEqual(head, -1, 'README MCP section has no "툴 이름:" line');
  // The bullet list right after that line, up to the first line that is not a bullet.
  const after = lines.slice(head + 1);
  const first = after.findIndex((l) => l !== '');
  const end = after.slice(first).findIndex((l) => !l.startsWith('- '));
  const listed = after
    .slice(first, end === -1 ? undefined : first + end)
    .flatMap((l) => [...l.matchAll(/`([a-z_]+)`/g)].map((m) => m[1]));
  assert.deepEqual(listed.sort(), MCP_TOOLS.map((t) => t.name).sort());
  assert.match(section, new RegExp(`총 ${MCP_TOOLS.length}개 툴`), 'README MCP tool count');
});
