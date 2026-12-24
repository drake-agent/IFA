import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { createCommandFallback } from '../lib/fallback.mjs';

test('AI fallback reports command failure when the child exits before reading a large request', async () => {
  const fallback = createCommandFallback('exit 1');
  const marks = Array.from({ length: 120 }, (_, id) => ({ id, label: 'x'.repeat(8192) }));
  const result = await fallback({ readOnly: true, observation: { marks } });
  assert.equal(result.ok, false);
  assert.equal(result.error.code, 'ai_fallback_failed');
});

test('AI fallback timeout stops a POSIX pipeline including workers ignoring SIGTERM', {
  skip: process.platform === 'win32',
}, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'ifa-fallback-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const started = join(dir, 'started');
  const late = join(dir, 'late');
  const script = `
    const fs = require("node:fs");
    process.on("SIGTERM", () => {});
    fs.writeFileSync(process.argv[1], "");
    setTimeout(() => fs.writeFileSync(process.argv[2], ""), 800);
  `;
  const node = JSON.stringify(process.execPath);
  const command = `${node} -e '${script}' "${started}" "${late}" | ${node} -e 'process.stdin.resume()'`;
  const fallback = createCommandFallback(command, { timeoutMs: 300 });
  const result = await fallback({ readOnly: false });
  assert.equal(result.error.code, 'ai_fallback_timeout');
  assert.equal(result.outcome, 'unknown');
  assert.ok(existsSync(started), 'the worker started before timeout');
  await delay(1050);
  assert.equal(existsSync(late), false);
});
