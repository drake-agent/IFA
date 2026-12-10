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
const { handleMessage, fleet } = createAppApiMcpHandler({ allowMcpConfirm });

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let pending = Promise.resolve();

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  pending = pending.then(async () => {
    let reply;
    try {
      const msg = JSON.parse(trimmed);
      reply = await handleMessage(msg);
    } catch {
      reply = { jsonrpc: '2.0', id: null, error: { code: -32700, message: 'parse error' } };
    }
    if (reply !== null) {
      process.stdout.write(`${JSON.stringify(reply)}\n`);
    }
  });
});

rl.on('close', () => {
  pending.finally(() => {
    fleet.close();
    process.exit(0);
  });
});
