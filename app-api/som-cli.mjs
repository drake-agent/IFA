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
import { randomUUID } from 'node:crypto';
import { existsSync, readdirSync, renameSync, rmSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { ensureDir, readJsonSafe, writeJsonAtomic } from './lib/fleet-store.mjs';
import { createIfaRunner, phoneKey, validateUdid } from './lib/ifa-runner.mjs';
import { pausedCall, StandalonePauseController } from './lib/pause.mjs';
import { SomStore } from './lib/som.mjs';
import { SomController } from './lib/som-controller.mjs';

const STATE_DIR = join(tmpdir(), 'ifa-som-cli-state');

function consumeSnapshots(store, file, udid) {
  const claim = `${file}.${process.pid}.${randomUUID()}.claim`;
  try {
    renameSync(file, claim);
  } catch (err) {
    if (err.code === 'ENOENT') return;
    throw err;
  }
  try {
    const entry = readJsonSafe(claim, null);
    if (entry?.udid != null && typeof entry.udid !== 'string') return;
    if (!entry?.snapshotId || !Array.isArray(entry.marks) || phoneKey(entry.udid) !== phoneKey(udid)) return;
    if (!Number.isFinite(entry.expiresAtMs)) return;
    store.byDevice.set(phoneKey(udid), entry);
    if (store.now() >= entry.expiresAtMs) return;
  } finally {
    unlinkSync(claim);
  }

  // Default and named marks can refer to the same phone.
  const names = udid ? [`${phoneKey(null)}.json`] : readdirSync(STATE_DIR);
  for (const name of names) {
    const other = join(STATE_DIR, name);
    if (other !== file && /^[a-z0-9-]{1,128}\.json$/i.test(name)) rmSync(other, { force: true });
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
    timeout: 30_000,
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

if (!['observe', 'tap', 'type', 'scroll', 'wait-auth'].includes(cmd) ||
    ((cmd === 'tap' || cmd === 'type') && !pos[0]) || (cmd === 'type' && pos[1] === undefined)) {
  usage();
  process.exit(1);
}

const udid = validateUdid(flags.udid);
const somStore = new SomStore({ defaultTtlMs: 120_000 });
const pauseController = new StandalonePauseController();
const controller = new SomController({ runner: createIfaRunner(), pauseController, somStore });
ensureDir(STATE_DIR);
const file = join(STATE_DIR, `${phoneKey(udid)}.json`);

const { som, ocr, icons, observeAfter } = flags;
const view = { udid, ocr, som: som || observeAfter, observeAfter };

function runCommand() {
  if (cmd === 'observe') {
    return controller.observe({ udid, som: som || Boolean(flags.out), ocr, icons, visionMode: flags.visionMode, outputPath: flags.out });
  }
  if (cmd === 'wait-auth') return controller.waitAuth({ udid, timeoutMs: flags.timeout, som, ocr });

  const refused = pausedCall(pauseController, udid);
  if (refused) return refused;
  consumeSnapshots(somStore, file, udid);
  if (cmd === 'tap') return controller.tap({ ...view, target: pos[0], icons });
  if (cmd === 'type') {
    return controller.type({ ...view, target: pos[0], text: pos[1], clear: flags.clear, submit: flags.submit });
  }
  return controller.scroll({ ...view, direction: pos[0] || 'down', observeAfter: true, requireSnapshot: true });
}

const isInput = cmd === 'tap' || cmd === 'type' || cmd === 'scroll';
let result;
if (!isInput) {
  result = await runCommand();
} else {
  const refused = pausedCall(pauseController, udid);
  if (refused) {
    result = refused;
  } else if (!existsSync(file)) {
    result = {
      state: 'failed',
      path: 'som',
      error: { code: 'no_active_snapshot', message: 'No active SoM snapshot for this phone. Run observe first.' },
    };
  } else {
    result = await pauseController.withWriteLock(udid, runCommand);
  }
}
const observation = cmd === 'observe' ? result.answer : result.answer?.observation;
if (result.state === 'succeeded' && observation?.snapshotId) {
  const entry = somStore.getLatest(udid);
  if (entry?.snapshotId === observation.snapshotId) writeJsonAtomic(file, entry);
}
console.log(JSON.stringify(result, null, 2));
process.exit(result.state === 'succeeded' ? 0 : 1);
