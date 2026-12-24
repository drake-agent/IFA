#!/usr/bin/env node
/**
 * Stdio MCP server exposing IFA Set-of-Mark (`som_*`), Human Takeover (`device_pause`/`resume`),
 * and Coupang / Toss / KakaoTalk App API tools.
 *
 * Register in Claude Code:
 *   claude mcp add ifa-apps -- node /abs/path/to/app-api/mcp-server.mjs
 */
import readline from 'node:readline';
import { createAppApiMcpHandler } from './lib/mcp.mjs';

const allowMcpConfirm = process.argv.includes('--allow-mcp-confirm');
let handler;
try {
  // Single writer per fleet state dir: the HTTP server takes the same lock.
  handler = createAppApiMcpHandler({ allowMcpConfirm, fleetOptions: { enforceProcessLock: true } });
} catch (err) {
  if (err?.code !== 'fleet_state_locked') throw err;
  console.error(
    JSON.stringify({ ok: false, error: { code: err.code, message: err.message, ownerPid: err.ownerPid } }),
  );
  process.exit(1);
}
const { handleMessage, fleet } = handler;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const controlTools = new Set(['device_pause', 'device_resume', 'fleet_resume']);
let pending = Promise.resolve();
let controls = Promise.resolve();

async function dispatch(msg) {
  let reply;
  try {
    reply = await handleMessage(msg);
  } catch {
    reply = { jsonrpc: '2.0', id: msg?.id ?? null, error: { code: -32603, message: 'internal error' } };
  }
  if (reply !== null) process.stdout.write(`${JSON.stringify(reply)}\n`);
}

// Allow active workers and buffered stdout to finish before releasing the lock.
process.once('exit', () => fleet.close());
for await (const line of rl) {
  if (!line.trim()) continue;
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    msg = null; // handleMessage returns a JSON-RPC parse error in sequence.
  }
  // Controls can interrupt slow calls, but never overtake one another.
  if (msg?.method === 'tools/call' && controlTools.has(msg.params?.name)) {
    controls = controls.then(() => dispatch(msg));
  } else {
    pending = Promise.all([pending, controls]).then(() => dispatch(msg));
  }
}
await Promise.all([pending, controls]);
