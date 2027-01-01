// Structure rules read from the source, like tests/layers.rs for the Rust crate: modules depend one way
// (a module may import its own layer or a lower one, never a higher one, and no cycle may form), only
// lib/settings.mjs touches process.env, the modules with shared wait limits import settings, and
// app-api/README.md lists the same modules, environment variables and MCP tools as the code, and every lib export
// is imported outside test/ unless dead-exports-baseline.txt freezes it.
// Static: it reads source text and imports only settings.mjs and MCP_TOOLS, so it never starts a server,
// opens a fleet store or spawns a child.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { basename, dirname, join, posix, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { ENV, LIMITS } from '../lib/settings.mjs';
import { MCP_TOOLS } from '../lib/mcp.mjs';

const APP_API = join(dirname(fileURLToPath(import.meta.url)), '..');

/** Top to bottom. Every .mjs file in app-api/ and app-api/lib/ sits in exactly one layer. */
const LAYERS = [
  ['entry scripts', ['server.mjs', 'mcp-server.mjs', 'fleet-cli.mjs', 'som-cli.mjs', 'kakao-send.mjs']],
  ['surfaces', ['lib/http.mjs', 'lib/app-services.mjs', 'lib/mcp.mjs', 'lib/http-fleet.mjs', 'lib/http-auth.mjs', 'lib/http-som.mjs']],
  [
    'services',
    [
      'lib/fleet.mjs',
      'lib/fleet-registry.mjs',
      'lib/fleet-state.mjs',
      'lib/fleet-status.mjs',
      'lib/fleet-worker.mjs',
      'lib/fleet-network.mjs',
      'lib/fleet-verify.mjs',
      'lib/fleet-rollout.mjs',
      'lib/fleet-workflow.mjs',
      'lib/fleet-store.mjs',
      'lib/fleet-job-state.mjs',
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
  ['bottom', ['lib/ifa-runner.mjs', 'lib/settings.mjs']],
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
 * The names an import or export clause takes from its module, as `[name there, name here]` pairs: `{ a, b as c }`
 * gives `[a, a], [b, c]`, a default import `x` gives `[default, x]`, and `*` (a namespace or star) gives `[*, *]`.
 */
function clauseNames(clause) {
  const pairs = [];
  const list = clause.match(/\{([^}]*)\}/);
  if (list) {
    for (const item of list[1].split(',')) {
      const [there, here] = item.trim().split(/\s+as\s+/);
      if (there) pairs.push([there, here || there]);
    }
  }
  const rest = clause.replace(/\{[^}]*\}/, '').trim();
  if (rest.includes('*')) pairs.push(['*', '*']);
  else {
    const def = rest.match(/^[\w$]+/);
    if (def) pairs.push(['default', def[0]]);
  }
  return pairs;
}

/**
 * Every relative import and re-export a source makes: `import … from`, bare `import '…'`, `export … from` and
 * `import('…')`, import lists over several lines included. Each is `{ kind, spec, names }`: kind `import` or
 * `export`, names as `clauseNames` gives them (a bare import takes none, a dynamic import takes `*`).
 */
export function importStatements(code) {
  const found = [];
  for (const m of code.matchAll(/\b(import|export)\s+(?:([^'"`;()]*?)\bfrom\s*)?(['"])(\.{1,2}\/[^'"]+)\3/g)) {
    found.push({ kind: m[1], spec: m[4], names: m[2] === undefined ? [] : clauseNames(m[2]) });
  }
  for (const m of code.matchAll(/\bimport\s*\(\s*(['"])(\.{1,2}\/[^'"]+)\1\s*\)/g)) {
    found.push({ kind: 'import', spec: m[2], names: [['*', '*']] });
  }
  return found;
}

/** The relative specifiers a source names. */
export function relativeImports(code) {
  return importStatements(code).map((s) => s.spec);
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
  assert.deepEqual(
    importStatements(code + "\nimport d, { e as f } from './six.mjs';\nimport * as ns from './seven.mjs';").map(
      (s) => [s.kind, s.spec, s.names],
    ),
    [
      ['import', './one.mjs', [['a', 'a'], ['b', 'b']]],
      ['import', './two.mjs', []],
      ['export', '../three.mjs', [['c', 'c']]],
      ['export', './four.mjs', [['*', '*']]],
      ['import', './six.mjs', [['e', 'f'], ['default', 'd']]],
      ['import', './seven.mjs', [['*', '*']]],
      ['import', './five.mjs', [['*', '*']]],
    ],
  );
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
  'lib/queue.mjs',
  'lib/http-fleet.mjs',
  'lib/http-som.mjs',
  'lib/mcp.mjs',
  'lib/som-controller.mjs',
  'lib/confirmations.mjs',
  'lib/fleet-rollout.mjs',
];

test('modules with shared wait limits import them from settings.mjs', () => {
  const graph = importGraph(sources());
  assert.deepEqual(
    LIMIT_USERS.filter((m) => !graph[m].has(SETTINGS)),
    [],
    'these modules should take their limits from settings LIMITS',
  );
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
  const rows = readmeSection(README, '## 8. 모듈 지도')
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
  const names = readmeSection(README, '## 3. HTTP App API 서버 실행')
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

/** The names a module exports: `export function|async function|const|let|class` and `export { … }` lists. */
export function exportedNames(code) {
  const names = new Set();
  for (const m of code.matchAll(/\bexport\s+(?:async\s+)?(?:function\*?|const|let|class)\s+([\w$]+)/g)) names.add(m[1]);
  for (const m of code.matchAll(/\bexport\s*\{([^}]*)\}/g)) {
    for (const [, here] of clauseNames(`{${m[1]}}`)) names.add(here);
  }
  return [...names];
}

/**
 * Failures of the dead-exports rule over `files` (`{ rel: code }`, rel from app-api/): every name a `lib/*.mjs`
 * module exports must be imported by some module outside `test/`; a re-export counts only when its own name is
 * imported. `baseline` lines are `<file> <name>` (`#` comments) for exports allowed to stay dead; an entry that is
 * imported now or gone fails.
 */
export function deadExports(files, baseline) {
  const failures = [];
  const allowed = new Set();
  baseline.split('\n').forEach((raw, i) => {
    const line = raw.split('#')[0].trim();
    if (!line) return;
    const parts = line.split(/\s+/);
    if (parts.length === 2) allowed.add(parts.join(' '));
    else failures.push(`dead-exports-baseline.txt line ${i + 1}: expected \`<file> <name>\`, got \`${raw}\``);
  });
  const users = Object.keys(files).filter((rel) => !rel.startsWith('test/'));
  const statements = Object.fromEntries(
    users.map((rel) => [
      rel,
      importStatements(files[rel]).map((s) => ({ ...s, to: posix.normalize(posix.join(posix.dirname(rel), s.spec)) })),
    ]),
  );
  const used = (module, name, seen = new Set()) => {
    const key = `${module} ${name}`;
    if (seen.has(key)) return false;
    seen.add(key);
    return users.some((user) =>
      statements[user].some(
        (s) =>
          s.to === module &&
          s.names.some(([there, here]) => {
            if (there !== name && there !== '*') return false;
            if (s.kind === 'import') return true;
            return used(user, there === '*' ? name : here, seen);
          }),
      ),
    );
  };
  const dead = new Set();
  for (const rel of Object.keys(files).filter((r) => /^lib\/[^/]+\.mjs$/.test(r))) {
    for (const name of exportedNames(files[rel])) {
      if (!used(rel, name)) dead.add(`${rel} ${name}`);
    }
  }
  for (const entry of [...dead].sort()) {
    const [file, name] = entry.split(' ');
    if (!allowed.has(entry)) failures.push(`${file}: export \`${name}\` is imported by no app-api module outside test/`);
  }
  for (const entry of [...allowed].sort()) {
    if (!dead.has(entry)) {
      failures.push(`dead-exports-baseline.txt: stale entry \`${entry}\` (imported now or gone): delete its line`);
    }
  }
  return failures;
}

/** `{ rel: code }` for every .mjs file under app-api/, node_modules left out. */
function allModules() {
  const out = {};
  for (const rel of readdirSync(APP_API, { recursive: true })) {
    const path = rel.split(sep).join('/');
    if (!path.endsWith('.mjs') || path.split('/').includes('node_modules')) continue;
    out[path] = readFileSync(join(APP_API, rel), 'utf8');
  }
  return out;
}

test('every lib export is imported outside test/, apart from the frozen dead-exports baseline', () => {
  const baseline = readFileSync(join(APP_API, 'test/dead-exports-baseline.txt'), 'utf8');
  assert.deepEqual(
    deadExports(allModules(), baseline),
    [],
    'for a dead export: drop `export` or delete it; for a stale line: delete it. ' +
      'app-api/test/dead-exports-baseline.txt only shrinks (scripts/check.sh baselines): new lines fail in CI',
  );
});

const FIXTURE = {
  'lib/a.mjs': [
    'export function used() {}',
    'export async function onlyTests() {}',
    'export const viaRe = 1;',
    'export class Lone {}',
    'const x = 1;',
    'export { x as y };',
  ].join('\n'),
  'lib/b.mjs': "export { viaRe as again } from './a.mjs';\nexport * from './c.mjs';\n",
  'lib/c.mjs': 'export const starred = 1;\n',
  'server.mjs': "import { used } from './lib/a.mjs';\nimport { again, starred } from './lib/b.mjs';\n",
  'test/a.test.mjs': "import { onlyTests, Lone, y } from '../lib/a.mjs';\n",
};
const FIXTURE_DEAD = 'lib/a.mjs Lone\nlib/a.mjs onlyTests\nlib/a.mjs y\n';

test('self-test: a new unimported export fails and is named; a re-export counts when its own name is imported', () => {
  assert.deepEqual(deadExports(FIXTURE, ''), [
    'lib/a.mjs: export `Lone` is imported by no app-api module outside test/',
    'lib/a.mjs: export `onlyTests` is imported by no app-api module outside test/',
    'lib/a.mjs: export `y` is imported by no app-api module outside test/',
  ]);
  const noReexportUser = { ...FIXTURE, 'server.mjs': "import { used } from './lib/a.mjs';\n" };
  assert.deepEqual(deadExports(noReexportUser, FIXTURE_DEAD), [
    'lib/a.mjs: export `viaRe` is imported by no app-api module outside test/',
    'lib/b.mjs: export `again` is imported by no app-api module outside test/',
    'lib/c.mjs: export `starred` is imported by no app-api module outside test/',
  ]);
});

test('self-test: a baselined dead export passes and a stale baseline entry fails', () => {
  assert.deepEqual(deadExports(FIXTURE, `# header\n${FIXTURE_DEAD}`), []);
  assert.deepEqual(deadExports(FIXTURE, `${FIXTURE_DEAD}lib/a.mjs used\nlib/a.mjs gone\nbroken\n`), [
    'dead-exports-baseline.txt line 6: expected `<file> <name>`, got `broken`',
    'dead-exports-baseline.txt: stale entry `lib/a.mjs gone` (imported now or gone): delete its line',
    'dead-exports-baseline.txt: stale entry `lib/a.mjs used` (imported now or gone): delete its line',
  ]);
});
