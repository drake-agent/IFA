// Run with IFA_UDID set. Personal labels and results travel over pipes, never argv.
import { spawnSync } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, lstatSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { env } from './lib/settings.mjs';

const recipe = new URL('./recipes/naverpay-spending.js', import.meta.url);
function invoke(command, input) {
  const result = spawnSync(env('IFA_BIN'), command, { input, encoding: 'utf8', maxBuffer: 32 << 20 });
  if (result.error || !result.stdout) throw Error('IFA unavailable');
  try { return JSON.parse(result.stdout); } catch { throw Error('Invalid IFA response'); }
}
export async function run(args, call = invoke, pause = delay) {
  let prompts = 0;
  let deadline = 0;
  let resume;
  for (;;) {
    const ready = call(['ready']);
    if (!ready.ready && !ready.failing?.includes('unlocked')) throw Error('Phone not ready');
    if (deadline && Date.now() >= deadline) throw Error('Authentication timed out');
    if (ready.ready) {
      const screen = deadline ? call(['read']) : null;
      if (!deadline || (screen?.ok && !screen.elements.some(e =>
        /비밀번호\s*(?:입력|인증)|비밀번호를\s*입력|Face ID|잠금 해제/.test(e.label)))) {
        const options = { ...args, checkpoint: true, resume };
        if (deadline) {
          delete options.cursor;
          delete options.resume;
        }
        const source = 'Object.assign(args, ' + JSON.stringify(options) + ');\n' + readFileSync(recipe, 'utf8');
        const result = call(['script', '-'], source);
        if (!result.ok || result.outcome === 'unknown') {
          if (result.outcome === 'unknown') throw Error('Unknown outcome. Inspect the screen before resuming.');
          throw Error('IFA stopped. Inspect the phone.');
        }
        if (result.outputs.resume) {
          resume = result.outputs.resume;
          deadline = 0;
          continue;
        }
        if (!result.outputs.needsOwner) return { ...result.outputs, prompts: prompts + (result.outputs.prompts ?? 0) };
      }
    }
    if (!deadline) {
      console.error('Waiting for the owner to authenticate on the phone');
      deadline = Date.now() + 600000;
      prompts++;
    }
    await pause(3000);
  }
}
function previous(month) {
  const date = new Date(month + '-01T00:00:00Z');
  date.setUTCMonth(date.getUTCMonth() - 1);
  return date.toISOString().slice(0, 7);
}
export function privateStore(dir) {
  mkdirSync(dir, { mode: 0o700, recursive: true });
  const info = lstatSync(dir);
  if (!info.isDirectory() || info.mode & 0o077) throw Error('Use a private directory');
  function path(type, key) {
    const id = createHash('sha256').update(key).digest('hex').slice(0, 24);
    return join(dir, type + '-' + id + '.json');
  }
  return {
    get(type, key) {
      const file = path(type, key);
      if (!existsSync(file)) return null;
      const stat = lstatSync(file);
      if (!stat.isFile() || stat.mode & 0o077) throw Error('Unsafe checkpoint');
      return JSON.parse(readFileSync(file, 'utf8'));
    },
    put(type, key, value) {
      const temporary = join(dir, '.' + randomUUID());
      writeFileSync(temporary, JSON.stringify(value) + '\n', { mode: 0o600, flag: 'wx' });
      renameSync(temporary, path(type, key));
    },
  };
}

export async function collectCards({ from, to, store, execute = run, report = console.error }) {
  const today = new Date(Date.now() + 9 * 3600000).toISOString().slice(0, 7);
  if (![from, to].every(m => /^\d{4}-(0[1-9]|1[0-2])$/.test(m)) || from > to || to > today) {
    throw Error('Expected a past or current YYYY-MM range');
  }
  const { names } = await execute({ inventory: true });
  const cards = [];
  for (const name of names) {
    let cursor;
    let unavailable = false;
    for (let m = to; m >= from; m = previous(m)) {
      const type = 'card-' + m;
      const saved = store.get(type, name);
      let card = saved?.cards[0];
      if (m === today || !card?.complete || card.month !== m || card.name !== name) {
        const data = unavailable ? null : await execute({ from: m, to: m, piece: name, cursor });
        card = data?.cards[0] ?? { name, month: m, last4: null, totalKRW: null, sumKRW: null, matchesKRW: null,
          count: 0, complete: false, status: 'not_available', transactions: [] };
        if (card.name !== name || card.month !== m) throw Error('Unexpected card or month');
        unavailable = card.status === 'not_available';
        const { month, status, totalKRW, sumKRW, matchesKRW } = card;
        store.put(type, name, data ?? { app: 'naverpay', readOnly: true, accounts: [], cards: [card],
          coverage: [{ name, month, status, totalKRW, sumKRW, matchesKRW }] });
        cursor = m;
        report(m, card.status, card.count, matchesKRW, data?.prompts ?? 0);
      }
      cards.push(card);
    }
  }
  return cards.sort((a, b) => a.month.localeCompare(b.month));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [dir, from, to] = process.argv.slice(2);
  if (!env('IFA_UDID') || !dir) throw Error('Set IFA_UDID and supply DIRECTORY FROM TO');
  try {
    await collectCards({ from, to, store: privateStore(dir) });
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
