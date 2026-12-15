import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import net from 'node:net';
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { networkInterfaces, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createAppApiServer } from '../lib/http.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
const SERVER = resolve(__dirname, '..', 'server.mjs');
const README = resolve(__dirname, '..', 'README.md');
const API = 'auth-test-api-token';
const CONFIRM = 'auth-test-confirm-token';

function stubRunner() {
  const ran = [];
  return {
    ran,
    sends: () => ran.filter((r) => r.recipe === 'kakao-send-confirm').length,
    async runRecipe(recipe, args) {
      ran.push({ recipe, args });
      if (recipe === 'kakao-send-prepare') {
        return {
          ok: true,
          outcome: 'done',
          outputs: { prepared: true, sent: false, stage: args.stage, room: args.room, verifiedHeader: args.room, message: args.message },
        };
      }
      if (recipe === 'kakao-send-confirm') {
        return { ok: true, outcome: 'done', outputs: { sent: true, room: args.room, message: args.message } };
      }
      if (recipe === 'kakao-send-cancel') {
        return { ok: true, outcome: 'done', outputs: { cancelled: true, sent: false, cleared: true } };
      }
      return { ok: true, outcome: 'done', outputs: {} };
    },
  };
}

async function startServer(options = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-auth-test-'));
  const runner = options.runner || stubRunner();
  const ctx = createAppApiServer({
    aiFallback: null,
    fleetOptions: { stateDir: dir, captureScreenshotOnStuck: false },
    ...options,
    runner,
  });
  await new Promise((r) => ctx.server.listen(0, '127.0.0.1', r));
  const { port } = ctx.server.address();
  return {
    ...ctx,
    runner,
    port,
    close: async () => {
      await new Promise((r) => ctx.server.close(r));
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

// Raw request so the test controls Host (or its absence) and repeated headers.
function request(port, { method = 'GET', path = '/health', headers = {}, host = `127.0.0.1:${port}`, body } = {}) {
  return new Promise((resolveReq, rejectReq) => {
    const payload = body === undefined ? null : JSON.stringify(body);
    const h = { ...headers };
    if (host !== null) h.host = host;
    if (payload !== null) {
      h['content-type'] = 'application/json';
      h['content-length'] = Buffer.byteLength(payload);
    }
    const req = http.request({ host: '127.0.0.1', port, method, path, headers: h, setHost: false }, (res) => {
      let raw = '';
      res.on('data', (c) => (raw += c));
      res.on('end', () => {
        let parsed = null;
        try {
          parsed = raw ? JSON.parse(raw) : null;
        } catch {
          parsed = raw;
        }
        resolveReq({ status: res.statusCode, body: parsed });
      });
    });
    req.on('error', rejectReq);
    if (payload !== null) req.write(payload);
    req.end();
  });
}

const bearer = (t = API) => ({ authorization: `Bearer ${t}` });
const both = { ...bearer(), 'x-confirm-token': CONFIRM };
const SEND = { room: '엄마', message: '도착했어요' };
const APPROVE = { approve: true, expectedRoom: '엄마', expectedMessage: '도착했어요' };

async function prepare(srv, extra = {}) {
  const r = await request(srv.port, { method: 'POST', path: '/v1/apps/kakao/send', headers: bearer(), body: { ...SEND, ...extra } });
  assert.equal(r.status, 202);
  return r.body.confirmation.confirmationId;
}

const confirmPath = (id) => `/v1/apps/kakao/confirmations/${id}/confirm`;

test('A3: with no API token configured every request answers 401, /health and /confirm included, and nothing is sent', async () => {
  const saved = { api: process.env.APP_API_TOKEN, confirm: process.env.APP_API_CONFIRM_TOKEN };
  delete process.env.APP_API_TOKEN;
  delete process.env.APP_API_CONFIRM_TOKEN;
  try {
    for (const tokens of [{}, { apiToken: '', confirmToken: '' }, { apiToken: null, confirmToken: null }, { apiToken: '', confirmToken: CONFIRM }]) {
      const srv = await startServer(tokens);
      try {
        const id = srv.confirmations.createPending({ room: '엄마', message: '도착했어요' }).confirmationId;
        for (const [method, path, headers, body] of [
          ['GET', '/health', {}, undefined],
          ['GET', '/health', bearer(''), undefined],
          ['GET', '/health', bearer('anything'), undefined],
          ['GET', '/v1/apps', {}, undefined],
          ['POST', '/v1/apps/kakao/send', {}, SEND],
          ['POST', confirmPath(id), { ...bearer(''), 'x-confirm-token': CONFIRM }, APPROVE],
          ['POST', confirmPath(id), { 'x-confirm-token': CONFIRM }, APPROVE],
        ]) {
          const r = await request(srv.port, { method, path, headers, body });
          assert.equal(r.status, 401, `${JSON.stringify(tokens)} ${method} ${path}`);
        }
        assert.equal(srv.runner.ran.length, 0);
        assert.equal(srv.confirmations.get(id).state, 'pending');
      } finally {
        await srv.close();
      }
    }
  } finally {
    if (saved.api !== undefined) process.env.APP_API_TOKEN = saved.api;
    if (saved.confirm !== undefined) process.env.APP_API_CONFIRM_TOKEN = saved.confirm;
  }
});

test('A2: Bearer alone prepares; /confirm with Bearer alone, swapped slots, or no confirm token configured is refused; Bearer plus X-Confirm-Token sends once', async () => {
  for (const confirmToken of [null, '']) {
    const srv = await startServer({ apiToken: API, confirmToken });
    try {
      const id = await prepare(srv);
      for (const headers of [bearer(), { ...bearer(), 'x-confirm-token': '' }, { ...bearer(), 'x-confirm-token': 'x' }]) {
        const r = await request(srv.port, { method: 'POST', path: confirmPath(id), headers, body: APPROVE });
        assert.equal(r.status, 403);
      }
      assert.equal(srv.runner.sends(), 0);
    } finally {
      await srv.close();
    }
  }

  const srv = await startServer({ apiToken: API, confirmToken: CONFIRM });
  try {
    const id = await prepare(srv);
    const refused = [
      [bearer(), 403],
      [{ ...bearer(), 'x-confirm-token': API }, 403],
      [{ ...bearer(CONFIRM) }, 401],
      [{ ...bearer(CONFIRM), 'x-confirm-token': API }, 401],
      [{ 'x-confirm-token': CONFIRM }, 401],
      [{ ...bearer('wrong'), 'x-confirm-token': CONFIRM }, 401],
    ];
    for (const [headers, status] of refused) {
      const r = await request(srv.port, { method: 'POST', path: confirmPath(id), headers, body: APPROVE });
      assert.equal(r.status, status, JSON.stringify(Object.keys(headers)));
    }
    assert.equal(srv.runner.sends(), 0);
    assert.equal(srv.confirmations.get(id).state, 'pending');

    const ok = await request(srv.port, { method: 'POST', path: confirmPath(id), headers: both, body: APPROVE });
    assert.equal(ok.status, 200);
    assert.equal(ok.body.answer.sent, true);
    assert.equal(srv.runner.sends(), 1);
  } finally {
    await srv.close();
  }
});

test('A4: declining through /confirm needs the confirm token; /cancel works with the Bearer and clears once', async () => {
  const srv = await startServer({ apiToken: API, confirmToken: CONFIRM });
  try {
    const id = await prepare(srv, { stage: 'draft' });
    const before = srv.runner.ran.length;
    const decline = await request(srv.port, { method: 'POST', path: confirmPath(id), headers: bearer(), body: { approve: false } });
    assert.equal(decline.status, 403);
    assert.equal(srv.runner.ran.length, before);
    assert.equal(srv.confirmations.get(id).state, 'pending');

    const cancelPath = `/v1/apps/kakao/confirmations/${id}/cancel`;
    const c1 = await request(srv.port, { method: 'POST', path: cancelPath, headers: bearer(), body: {} });
    assert.equal(c1.status, 200);
    const c2 = await request(srv.port, { method: 'POST', path: cancelPath, headers: bearer(), body: {} });
    assert.equal(c2.status, 200);
    assert.equal(srv.runner.ran.filter((r) => r.recipe === 'kakao-send-cancel').length, 1);
  } finally {
    await srv.close();
  }
});

test('A5: overlapping approvals send once while a Bearer-only attempt is refused', async () => {
  const srv = await startServer({ apiToken: API, confirmToken: CONFIRM });
  try {
    for (let round = 0; round < 20; round += 1) {
      const id = await prepare(srv);
      const sendsBefore = srv.runner.sends();
      const results = await Promise.all([
        request(srv.port, { method: 'POST', path: confirmPath(id), headers: both, body: APPROVE }),
        request(srv.port, { method: 'POST', path: confirmPath(id), headers: bearer(), body: APPROVE }),
        request(srv.port, { method: 'POST', path: confirmPath(id), headers: both, body: APPROVE }),
      ]);
      const statuses = results.map((r) => r.status);
      assert.equal(statuses[1], 403);
      assert.deepEqual([statuses[0], statuses[2]].sort(), [200, 409]);
      assert.equal(srv.runner.sends(), sendsBefore + 1);
    }
  } finally {
    await srv.close();
  }
});

test('A6/A10: Host must be an allowed name with the listening port; missing or foreign Host gets 403 even with the right token', async () => {
  const srv = await startServer({ apiToken: API, confirmToken: CONFIRM });
  try {
    const p = srv.port;
    for (const host of [null, '', 'evil.example', `evil.example:${p}`, `127.0.0.1:${p + 1}`, '127.0.0.1', `localhost:${p}.evil.example`, `127.0.0.2:${p}`, `0.0.0.0:${p}`]) {
      const r = await request(p, { headers: bearer(), host });
      assert.equal(r.status, 403, `host ${host}`);
      const sync = await request(p, { method: 'POST', path: '/v1/fleet/devices/sync', headers: bearer(), host, body: {} });
      assert.equal(sync.status, 403, `sync host ${host}`);
    }
    assert.equal(srv.runner.ran.length, 0);
    for (const host of [`127.0.0.1:${p}`, `localhost:${p}`, `LOCALHOST:${p}`, `[::1]:${p}`]) {
      const r = await request(p, { headers: bearer(), host });
      assert.equal(r.status, 200, `host ${host}`);
      assert.equal(r.body.ok, true);
    }
  } finally {
    await srv.close();
  }

  const wide = await startServer({ apiToken: API, confirmToken: CONFIRM, host: 'phone-hub.local' });
  try {
    const ok = await request(wide.port, { headers: bearer(), host: `phone-hub.local:${wide.port}` });
    assert.equal(ok.status, 200);
    const okOrigin = await request(wide.port, {
      headers: { ...bearer(), origin: `http://phone-hub.local:${wide.port}` },
      host: `phone-hub.local:${wide.port}`,
    });
    assert.equal(okOrigin.status, 200);
    const bad = await request(wide.port, { headers: bearer(), host: `other.local:${wide.port}` });
    assert.equal(bad.status, 403);
  } finally {
    await wide.close();
  }

  const v6 = await startServer({ apiToken: API, confirmToken: CONFIRM, host: 'FD00:0:0:0:0:0:0:42' });
  try {
    for (const host of [`[fd00::42]:${v6.port}`, `[fd00:0:0:0:0:0:0:42]:${v6.port}`]) {
      const r = await request(v6.port, { headers: { ...bearer(), origin: `http://${host}` }, host });
      assert.equal(r.status, 200, `host ${host}`);
    }
    const userinfo = await request(v6.port, { headers: bearer(), host: `evil@[fd00::42]:${v6.port}` });
    assert.equal(userinfo.status, 403);
  } finally {
    await v6.close();
  }
});

test('A7: a supplied Origin must be http:// plus an allowed Host; no Origin passes', async () => {
  const srv = await startServer({ apiToken: API, confirmToken: CONFIRM });
  try {
    const p = srv.port;
    for (const origin of ['', 'null', 'http://evil.example', `https://127.0.0.1:${p}`, `http://127.0.0.1:${p + 1}`, `http://127.0.0.1:${p}/x`, 'http://127.0.0.1']) {
      const r = await request(p, { path: '/v1/fleet/status', headers: { ...bearer(), origin } });
      assert.equal(r.status, 403, `origin ${JSON.stringify(origin)}`);
    }
    for (const origin of [undefined, `http://127.0.0.1:${p}`, `http://localhost:${p}`]) {
      const headers = origin === undefined ? bearer() : { ...bearer(), origin };
      const r = await request(p, { path: '/v1/fleet/status', headers });
      assert.equal(r.status, 200, `origin ${origin}`);
    }
  } finally {
    await srv.close();
  }
});

const FAKE_IFACES = () => ({
  lo0: [
    { address: '127.0.0.1', family: 'IPv4', internal: true },
    { address: '::1', family: 'IPv6', internal: true },
  ],
  en0: [
    { address: '192.168.7.23', family: 'IPv4', internal: false },
    { address: 'fe80::1c%en0', family: 'IPv6', internal: false },
    { address: 'fd00::7', family: 'IPv6', internal: false },
  ],
});

function realLanIPv4() {
  for (const list of Object.values(networkInterfaces())) {
    for (const i of list || []) if (i.family === 'IPv4' && !i.internal) return i.address;
  }
  return null;
}

test('A12: a wildcard bind accepts only addresses this machine owns, with the listening port; the wildcard literal, foreign IPs and names stay 403; a wrong Bearer stays 401', async (t) => {
  for (const host of ['0.0.0.0', '::']) {
    const srv = await startServer({ apiToken: API, confirmToken: CONFIRM, host, networkInterfaces: FAKE_IFACES });
    try {
      const p = srv.port;
      for (const h of [`192.168.7.23:${p}`, `[fd00::7]:${p}`, `[fe80::1c]:${p}`, `127.0.0.1:${p}`, `localhost:${p}`, `[::1]:${p}`]) {
        const r = await request(p, { headers: bearer(), host: h });
        assert.equal(r.status, 200, `${host} host ${h}`);
      }
      const okOrigin = await request(p, { headers: { ...bearer(), origin: `http://192.168.7.23:${p}` }, host: `192.168.7.23:${p}` });
      assert.equal(okOrigin.status, 200);
      for (const h of [`evil.example:${p}`, `192.168.7.99:${p}`, `0.0.0.0:${p}`, `[::]:${p}`, `192.168.7.23:${p + 1}`, '192.168.7.23', `phone-hub.local:${p}`]) {
        const r = await request(p, { headers: bearer(), host: h });
        assert.equal(r.status, 403, `${host} host ${h}`);
        assert.equal(r.body.error.code, 'forbidden_origin');
      }
      for (const origin of ['http://evil.example', `http://0.0.0.0:${p}`, `http://192.168.7.99:${p}`]) {
        const r = await request(p, { headers: { ...bearer(), origin }, host: `192.168.7.23:${p}` });
        assert.equal(r.status, 403, `${host} origin ${origin}`);
      }
      const wrong = await request(p, { headers: bearer('wrong'), host: `192.168.7.23:${p}` });
      assert.equal(wrong.status, 401);
      assert.equal(wrong.body.error.code, 'unauthorized');
    } finally {
      await srv.close();
    }
  }

  const failing = await startServer({
    apiToken: API,
    confirmToken: CONFIRM,
    host: '0.0.0.0',
    networkInterfaces: () => {
      throw new Error('interfaces unavailable');
    },
  });
  try {
    const p = failing.port;
    assert.equal((await request(p, { headers: bearer(), host: `127.0.0.1:${p}` })).status, 200);
    for (const h of [`192.168.7.23:${p}`, `0.0.0.0:${p}`]) {
      assert.equal((await request(p, { headers: bearer(), host: h })).status, 403, `fail-closed host ${h}`);
    }
  } finally {
    await failing.close();
  }

  const lan = realLanIPv4();
  const real = await startServer({ apiToken: API, confirmToken: CONFIRM, host: '0.0.0.0' });
  try {
    const p = real.port;
    if (lan) assert.equal((await request(p, { headers: bearer(), host: `${lan}:${p}` })).status, 200, `real LAN ${lan}`);
    else t.diagnostic('no non-loopback IPv4 on this machine; real-interface positive case skipped');
    for (const h of [`evil.example:${p}`, `203.0.113.9:${p}`, `0.0.0.0:${p}`]) {
      const r = await request(p, { headers: bearer(), host: h });
      assert.equal(r.status, 403, `real host ${h}`);
      assert.equal(r.body.error.code, 'forbidden_origin');
    }
    assert.equal((await request(p, { headers: bearer('wrong'), host: `${lan || '127.0.0.1'}:${p}` })).status, 401);
  } finally {
    await real.close();
  }
});

test('A13: a specific bind host does not widen to interface addresses', async () => {
  const lan = realLanIPv4() || '192.168.7.23';
  for (const host of ['127.0.0.1', undefined]) {
    const opts = { apiToken: API, confirmToken: CONFIRM, networkInterfaces: FAKE_IFACES };
    if (host !== undefined) opts.host = host;
    const srv = await startServer(opts);
    try {
      const p = srv.port;
      for (const h of [`${lan}:${p}`, `192.168.7.23:${p}`]) {
        const r = await request(p, { headers: bearer(), host: h });
        assert.equal(r.status, 403, `bind ${host} host ${h}`);
      }
      assert.equal((await request(p, { headers: bearer() })).status, 200);
    } finally {
      await srv.close();
    }
  }
});

test('A9: malformed, truncated, multibyte, or repeated credentials are refused without throwing', async () => {
  const srv = await startServer({ apiToken: API, confirmToken: CONFIRM });
  try {
    const id = await prepare(srv);
    for (const auth of ['', 'Bearer', 'Bearer ', `bearer ${API}`, `Bearer ${API.slice(0, -1)}`, `Bearer ${API}x`, `Bearer ${'é'.repeat(API.length)}`, `Bearer ${API.replace(/.$/, 'X')}`, `Basic ${API}`, `Bearer  ${API}`, `Bearer ${API} `.repeat(2)]) {
      const r = await request(srv.port, { headers: { authorization: auth } });
      assert.equal(r.status, 401, `auth ${JSON.stringify(auth)}`);
    }
    for (const confirm of ['', CONFIRM.slice(0, -1), `${CONFIRM}x`, 'é'.repeat(CONFIRM.length), CONFIRM.replace(/.$/, 'X'), [CONFIRM, CONFIRM], [CONFIRM, 'x']]) {
      const r = await request(srv.port, { method: 'POST', path: confirmPath(id), headers: { ...bearer(), 'x-confirm-token': confirm }, body: APPROVE });
      assert.equal(r.status, 403, `confirm ${JSON.stringify(confirm)}`);
    }
    assert.equal(srv.runner.sends(), 0);
    const ok = await request(srv.port, { method: 'POST', path: confirmPath(id), headers: both, body: APPROVE });
    assert.equal(ok.status, 200);
  } finally {
    await srv.close();
  }
});

function freePort() {
  return new Promise((resolvePort, rejectPort) => {
    const s = net.createServer();
    s.on('error', rejectPort);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => resolvePort(port));
    });
  });
}

// Launch server.mjs with a clean token environment and a temp fleet state dir.
// Resolves with the exit code, or with `listening: true` once it prints its ready line.
async function launch(tokens, extraEnv = {}) {
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-auth-server-'));
  const port = await freePort();
  const env = { ...process.env, APP_API_PORT: String(port), APP_API_HOST: '127.0.0.1', IFA_FLEET_STATE_DIR: stateDir };
  delete env.APP_API_TOKEN;
  delete env.APP_API_CONFIRM_TOKEN;
  Object.assign(env, tokens, extraEnv);
  const child = spawn(process.execPath, [SERVER], { env, stdio: ['ignore', 'pipe', 'pipe'] });
  let stdout = '';
  let stderr = '';
  const outcome = await new Promise((resolveRun) => {
    const timer = setTimeout(() => resolveRun({ timedOut: true }), 10_000);
    child.stdout.on('data', (c) => {
      stdout += c;
      if (stdout.includes('\n')) {
        clearTimeout(timer);
        resolveRun({ listening: true });
      }
    });
    child.stderr.on('data', (c) => (stderr += c));
    child.on('exit', (code) => {
      clearTimeout(timer);
      resolveRun({ code });
    });
  });
  const stop = async () => {
    if (child.exitCode === null && child.signalCode === null) {
      const exited = new Promise((r) => child.once('exit', r));
      child.kill('SIGKILL');
      await exited;
    }
    rmSync(stateDir, { recursive: true, force: true });
  };
  return { ...outcome, port, stateDir, child, stop, output: () => stdout + stderr, stderr: () => stderr };
}

test('A1: server.mjs exits 1 with one JSON line, before listening, unless both tokens are set and differ', async () => {
  const cases = [
    [{}, ['APP_API_TOKEN', 'APP_API_CONFIRM_TOKEN']],
    [{ APP_API_TOKEN: 'only-api' }, ['APP_API_CONFIRM_TOKEN']],
    [{ APP_API_CONFIRM_TOKEN: 'only-confirm' }, ['APP_API_TOKEN']],
    [{ APP_API_TOKEN: '', APP_API_CONFIRM_TOKEN: 'c-tok' }, ['APP_API_TOKEN']],
    [{ APP_API_TOKEN: 'a-tok', APP_API_CONFIRM_TOKEN: '' }, ['APP_API_CONFIRM_TOKEN']],
    [{ APP_API_TOKEN: 'same-tok', APP_API_CONFIRM_TOKEN: 'same-tok' }, ['differ']],
  ];
  for (const [tokens, mentions] of cases) {
    const run = await launch(tokens);
    try {
      assert.equal(run.code, 1, `${JSON.stringify(Object.keys(tokens))} should exit 1, got ${JSON.stringify({ listening: run.listening, timedOut: run.timedOut })}`);
      const lines = run.stderr().trim().split('\n');
      assert.equal(lines.length, 1);
      const parsed = JSON.parse(lines[0]);
      assert.equal(parsed.ok, false);
      for (const m of mentions) assert.match(parsed.error.message, new RegExp(m));
      for (const v of Object.values(tokens)) if (v) assert.equal(run.output().includes(v), false, 'token leaked');
      assert.deepEqual(readdirSync(run.stateDir), [], 'fleet state touched before refusal');
      await assert.rejects(request(run.port), 'port should be closed');
    } finally {
      await run.stop();
    }
  }
});

test('A8: server.mjs with two distinct tokens starts; /health needs the Bearer and an allowed Host/Origin; tokens never reach logs or child processes', async () => {
  const tokens = { APP_API_TOKEN: 'a1-health-token', APP_API_CONFIRM_TOKEN: 'c2-health-token' };
  const probeDir = mkdtempSync(join(tmpdir(), 'ifa-auth-probe-'));
  const probeOut = join(probeDir, 'env.json');
  const probe = join(probeDir, 'probe.mjs');
  writeFileSync(
    probe,
    "import { writeFileSync } from 'node:fs';\n" +
      "writeFileSync(process.argv[2], JSON.stringify({ api: 'APP_API_TOKEN' in process.env, confirm: 'APP_API_CONFIRM_TOKEN' in process.env }));\n" +
      'process.stdout.write(JSON.stringify({ ok: true, answer: { probed: true } }));\n',
  );
  const run = await launch(tokens, { APP_API_AI_FALLBACK_CMD: `"${process.execPath}" "${probe}" "${probeOut}"` });
  try {
    assert.equal(run.listening, true, run.output());
    const p = run.port;
    assert.equal((await request(p)).status, 401);
    assert.equal((await request(p, { headers: bearer('wrong') })).status, 401);
    assert.equal((await request(p, { headers: bearer(tokens.APP_API_TOKEN), host: `evil.example:${p}` })).status, 403);
    assert.equal((await request(p, { headers: { ...bearer(tokens.APP_API_TOKEN), origin: 'http://evil.example' } })).status, 403);
    const ok = await request(p, { headers: bearer(tokens.APP_API_TOKEN) });
    assert.equal(ok.status, 200);
    assert.equal(ok.body.ok, true);
    const okOrigin = await request(p, { headers: { ...bearer(tokens.APP_API_TOKEN), origin: `http://127.0.0.1:${p}` } });
    assert.equal(okOrigin.status, 200);

    const ask = await request(p, {
      method: 'POST',
      path: '/v1/apps/coupang/ask',
      headers: bearer(tokens.APP_API_TOKEN),
      body: { instruction: '최근 주문 목록을 읽어줘' },
    });
    assert.equal(ask.status, 200, JSON.stringify(ask.body));
    assert.deepEqual(JSON.parse(readFileSync(probeOut, 'utf8')), { api: false, confirm: false });
    for (const v of Object.values(tokens)) assert.equal(run.output().includes(v), false, 'token leaked');
  } finally {
    await run.stop();
    rmSync(probeDir, { recursive: true, force: true });
  }
});

test('A11: every curl example in the README sends the Bearer; the confirm example also sends X-Confirm-Token', () => {
  const text = readFileSync(README, 'utf8');
  const commands = [];
  for (const block of text.match(/```bash\n[\s\S]*?```/g) || []) {
    const joined = block.replace(/\\\n\s*/g, ' ');
    for (const line of joined.split('\n')) if (line.trim().startsWith('curl ')) commands.push(line.trim());
  }
  assert.ok(commands.length >= 10, `found ${commands.length} curl examples`);
  for (const cmd of commands) {
    assert.match(cmd, /-H "Authorization: Bearer \$APP_API_TOKEN"/, cmd);
    if (cmd.includes('/confirm ')) assert.match(cmd, /-H "X-Confirm-Token: \$APP_API_CONFIRM_TOKEN"/, cmd);
  }
  assert.ok(commands.some((c) => c.includes('/confirm ')));
});

// Run a README bash block in its own process group (so it can be stopped) the way a paste reaches bash:
// the block and then the typed `input` arrive on one stdin, so a `read` that runs before the whole block
// is parsed swallows the block's next line instead of the token.
function runReadmeBlock(block, input, port, extraEnv = {}) {
  const script = block.replace(/^```bash\n|```$/g, '').replaceAll('8787', String(port));
  const env = { ...process.env, ...extraEnv };
  delete env.APP_API_TOKEN;
  delete env.APP_API_CONFIRM_TOKEN;
  delete env.APP_API_HOST;
  const child = spawn('/bin/bash', ['-s'], {
    cwd: resolve(__dirname, '..', '..'),
    env,
    detached: true,
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  child.stdin.end(script + input);
  return child;
}

// Real case: a user types both tokens into README section 3's two terminals; a token on a command line lands in shell history.
test('A14: pasting README section 3 into two fresh terminals starts the server and gives the caller only the Bearer; /health answers 200', async () => {
  const text = readFileSync(README, 'utf8');
  const section = text.slice(text.indexOf('## 3. HTTP App API'), text.indexOf('### 쿠팡'));
  const blocks = section.match(/```bash\n[\s\S]*?```/g) || [];
  const serverBlock = blocks.find((b) => b.includes('node app-api/server.mjs'));
  const callerBlock = blocks.find((b) => /^\s*curl .*\/health/m.test(b));
  assert.ok(serverBlock && callerBlock && serverBlock !== callerBlock, 'separate server and caller blocks');
  const reads = (block) => [...block.matchAll(/\bread -r (\w+)/g)].map((m) => m[1]);
  assert.deepEqual(reads(serverBlock), ['APP_API_TOKEN', 'APP_API_CONFIRM_TOKEN'], 'server tokens are typed at a prompt, in this order');
  assert.deepEqual(reads(callerBlock), ['APP_API_TOKEN'], 'the caller types only the Bearer token');
  assert.doesNotMatch(callerBlock, /APP_API_CONFIRM_TOKEN/, 'an agent started from the caller terminal never holds the approval token');
  for (const block of [serverBlock, callerBlock]) {
    assert.match(block, /stty -echo/, 'token input is not echoed');
    assert.doesNotMatch(block, /^[^#\n]*APP_API_(CONFIRM_)?TOKEN=/m, 'no token value on a command line');
  }
  const tokens = 'readme-api-token\nreadme-confirm-token\n';

  const port = await freePort();
  const stateDir = mkdtempSync(join(tmpdir(), 'ifa-auth-readme-'));
  const server = runReadmeBlock(serverBlock, tokens, port, { APP_API_PORT: String(port), IFA_FLEET_STATE_DIR: stateDir });
  try {
    let out = '';
    const ready = await new Promise((r) => {
      const timer = setTimeout(() => r(false), 10_000);
      server.stdout.on('data', (c) => {
        out += c;
        if (out.includes('"service":"ifa-app-api"')) {
          clearTimeout(timer);
          r(true);
        }
      });
      server.stderr.on('data', (c) => (out += c));
      server.on('exit', () => {
        clearTimeout(timer);
        r(false);
      });
    });
    assert.equal(ready, true, out);
    const caller = runReadmeBlock(callerBlock, 'readme-api-token\n', port);
    let body = '';
    caller.stdout.on('data', (c) => (body += c));
    const code = await new Promise((r) => caller.on('exit', r));
    assert.equal(code, 0);
    assert.equal(JSON.parse(body.trim().split('\n').pop()).ok, true, body);
  } finally {
    if (server.exitCode === null && server.signalCode === null) {
      const exited = new Promise((r) => server.once('exit', r));
      process.kill(-server.pid, 'SIGKILL');
      await exited;
    }
    rmSync(stateDir, { recursive: true, force: true });
  }
});

// Real case: the human approval token is typed only for the /confirm request, so no agent shell ever holds it.
test('A15: README asks for the approval token only inside the /confirm request', () => {
  const text = readFileSync(README, 'utf8');
  const blocks = text.match(/```bash\n[\s\S]*?```/g) || [];
  const confirmBlocks = blocks.filter((b) => b.includes('/confirm '));
  assert.equal(confirmBlocks.length, 1);
  const lines = confirmBlocks[0]
    .replace(/^```bash\n|```$/g, '')
    .split('\n')
    .map((l) => l.trim())
    .filter((l) => l && !l.startsWith('#'));
  assert.equal(lines[0], '(', 'the approval request is one subshell');
  assert.equal(lines.at(-1), ')', 'nothing follows the subshell for the prompt to swallow');
  assert.match(lines[1], /stty -echo; read -r APP_API_CONFIRM_TOKEN; stty echo/);
  for (const b of blocks.filter((x) => !x.includes('node app-api/server.mjs'))) {
    assert.doesNotMatch(b, /export [^\n]*APP_API_CONFIRM_TOKEN/, 'only the server process exports the approval token');
  }
});
