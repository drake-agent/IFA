#!/usr/bin/env node
/**
 * Standalone Set-of-Mark (`--som`) CLI on top of `ifa`, inspired by `agent-iphone`.
 *
 * Examples:
 *   node app-api/som-cli.mjs observe --som --ocr --out /tmp/som.png
 *   node app-api/som-cli.mjs tap @e4 --observe-after --som
 *   node app-api/som-cli.mjs type @e3 "생수 2L" --submit --observe-after --som
 *   node app-api/som-cli.mjs scroll down --observe-after --som
 *   node app-api/som-cli.mjs wait-auth --timeout 30000 --som
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { createIfaRunner, validateUdid } from './lib/ifa-runner.mjs';
import { PauseController } from './lib/pause.mjs';
import { SomStore } from './lib/som.mjs';
import { SomController } from './lib/som-controller.mjs';
import { LIMITS } from './lib/settings.mjs';

const STATE_DIR = join(tmpdir(), 'ifa-som-cli-state');

function statePath(udid) {
  mkdirSync(STATE_DIR, { recursive: true, mode: 0o700 });
  const key = (udid || 'default').replace(/[^A-Za-z0-9_-]/g, '_');
  return join(STATE_DIR, `${key}.json`);
}

function loadSnapshotIntoStore(store, udid) {
  const file = statePath(udid);
  if (!existsSync(file)) return;
  try {
    const parsed = JSON.parse(readFileSync(file, 'utf8'));
    if (parsed && parsed.snapshotId && Array.isArray(parsed.marks)) {
      store.byDevice.set((udid || 'default').toLowerCase(), parsed);
    }
  } catch {
    // Ignore corrupt cache.
  }
}

function persistSnapshotFromStore(store, udid) {
  const file = statePath(udid);
  const entry = store.byDevice.get((udid || 'default').toLowerCase());
  if (entry) {
    writeFileSync(file, JSON.stringify(entry), { mode: 0o600 });
  }
}

function parseCli(argv) {
  const cmd = argv[0] || '';
  const pos = [];
  const flags = {
    udid: null,
    som: false,
    ocr: false,
    icons: false,
    visionMode: 'auto',
    observeAfter: false,
    clear: false,
    submit: false,
    out: null,
    timeout: LIMITS.defaultWaitMs,
    help: false,
  };
  for (let i = 1; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--udid' && argv[i + 1]) flags.udid = argv[++i];
    else if (a === '--som') flags.som = true;
    else if (a === '--ocr') flags.ocr = true;
    else if (a === '--icons') flags.icons = true;
    else if (a === '--vision-mode' && argv[i + 1]) flags.visionMode = argv[++i];
    else if (a === '--observe-after') flags.observeAfter = true;
    else if (a === '--clear') flags.clear = true;
    else if (a === '--submit') flags.submit = true;
    else if ((a === '--out' || a === '-o') && argv[i + 1]) flags.out = resolve(argv[++i]);
    else if (a === '--timeout' && argv[i + 1]) flags.timeout = Number(argv[++i]);
    else if (a === '-h' || a === '--help') flags.help = true;
    else pos.push(a);
  }
  return { cmd, pos, flags };
}

function usage() {
  console.error(`Usage:
  node app-api/som-cli.mjs observe [--som] [--ocr] [--icons] [--vision-mode auto|apple-vision|paddleocr|tesseract] [--out <file.png>] [--udid <UDID>]
  node app-api/som-cli.mjs tap <@eN|000N> [--observe-after] [--som] [--ocr] [--icons] [--udid <UDID>]
  node app-api/som-cli.mjs type <@eN|000N> <text> [--clear] [--submit] [--observe-after] [--som]
  node app-api/som-cli.mjs scroll <up|down> [--observe-after] [--som] [--ocr]
  node app-api/som-cli.mjs wait-auth [--timeout <ms>] [--som] [--ocr]`);
}

const { cmd, pos, flags } = parseCli(process.argv.slice(2));
if (!cmd || cmd === '-h' || cmd === '--help' || flags.help) {
  usage();
  process.exit(0);
}

const udid = validateUdid(flags.udid);
const runner = createIfaRunner();
const somStore = new SomStore({ defaultTtlMs: 120_000 });
const pauseController = new PauseController();
const controller = new SomController({ runner, pauseController, somStore });
loadSnapshotIntoStore(somStore, udid);

let result;
if (cmd === 'observe') {
  result = await controller.observe({
    udid,
    som: flags.som || Boolean(flags.out),
    ocr: flags.ocr,
    icons: flags.icons,
    visionMode: flags.visionMode,
    outputPath: flags.out,
  });
} else if (cmd === 'tap') {
  if (!pos[0]) {
    usage();
    process.exit(1);
  }
  result = await controller.tap({
    udid,
    target: pos[0],
    observeAfter: flags.observeAfter,
    som: flags.som || flags.observeAfter,
    ocr: flags.ocr,
    icons: flags.icons,
  });
} else if (cmd === 'type') {
  if (!pos[0] || pos[1] === undefined) {
    usage();
    process.exit(1);
  }
  result = await controller.type({
    udid,
    target: pos[0],
    text: pos[1],
    clear: flags.clear,
    submit: flags.submit,
    observeAfter: flags.observeAfter,
    som: flags.som || flags.observeAfter,
    ocr: flags.ocr,
  });
} else if (cmd === 'scroll') {
  result = await controller.scroll({
    udid,
    direction: pos[0] || 'down',
    observeAfter: flags.observeAfter || true,
    som: flags.som || flags.observeAfter,
    ocr: flags.ocr,
  });
} else if (cmd === 'wait-auth') {
  result = await controller.waitAuth({
    udid,
    timeoutMs: flags.timeout,
    som: flags.som,
    ocr: flags.ocr,
  });
} else {
  usage();
  process.exit(1);
}

persistSnapshotFromStore(somStore, udid);
console.log(JSON.stringify(result, null, 2));
process.exit(result.state === 'succeeded' ? 0 : 1);
