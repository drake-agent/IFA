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
export async function run(args, call = invoke, pause = delay, onPage = () => {}) {
  let prompts = 0;
  let deadline = 0;
  let resume;
  for (;;) {
    const ready = call(['ready']);
    if (!ready.ready && ready.failing?.length === 1 && ready.failing[0] === 'accessibility') {
      throw Error('Timed out reading accessibility. Resume from the last saved page.');
    }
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
          delete options.bankAnchor;
        }
        const source = 'Object.assign(args, ' + JSON.stringify(options) + ');\n' + readFileSync(recipe, 'utf8');
        const result = call(['script', '-'], source);
        if (!result.ok || result.outcome === 'unknown') {
          if (result.outcome === 'unknown') {
            const reason = ['Unverified list movement', 'Account list changed during pause', 'Incomplete bank row',
              'Naver Pay requested a pause', 'Card list changed between reads', 'Unknown Naver Pay page',
              'No account detail', 'Account not visible', 'Expected a unique visible navigation target',
              'Did not return to assets', 'Cannot return to month navigation', 'Card identity or month not verified',
              'Listed card changed', 'Listed card unavailable', 'Card did not open', 'Unverified navigation',
              'Unverified scroll', 'Wrong group month'].find(s => result.error?.message?.includes(s));
            throw Error('Unknown outcome. Inspect the screen before resuming. ' +
              (reason ?? result.reason?.code ?? result.error?.code ?? ''));
          }
          throw Error('IFA stopped. Inspect the phone.');
        }
        if (result.outputs.bankTransactions) onPage(result.outputs, !options.resume, options.bankAnchor);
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
function seoulTime(ms) {
  return new Date(ms + 9 * 3600000).toISOString().replace('Z', '+09:00');
}
function reusable(data, month, current) {
  if (month >= previous(current) || !data?.readAt) return false;
  const end = new Date(month + '-01T00:00:00Z');
  end.setUTCMonth(end.getUTCMonth() + 1);
  // Ten complete days after the end of the last local calendar day.
  const cutoff = end.getTime() + (10 * 24 - 9) * 3600000;
  return Date.parse(data.readAt) >= cutoff;
}
export function privateStore(dir, now = Date.now) {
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
      const saved = JSON.parse(readFileSync(file, 'utf8'));
      saved.readAt ??= seoulTime(stat.mtimeMs);
      return saved;
    },
    put(type, key, value) {
      const temporary = join(dir, '.' + randomUUID());
      const data = { ...value, readAt: seoulTime(now()) };
      writeFileSync(temporary, JSON.stringify(data) + '\n', { mode: 0o600, flag: 'wx' });
      renameSync(temporary, path(type, key));
    },
  };
}

export function listedCards(list) {
  if (!list.complete || !list.members?.length || list.members.length !== list.expected) {
    throw Error('Incomplete card list. Refusing to treat a preview as the inventory.');
  }
  return list.members.map((r, position) => {
    const same = x => x.type === r.type && x.name === r.name && x.closed === r.closed;
    const occurrence = list.members.slice(0, position).filter(same).length;
    const key = !r.closed && list.members.filter(x => x.name === r.name && !x.closed).length === 1 ?
      r.name : JSON.stringify([r.type, r.name, r.closed, occurrence]);
    return { ...r, position, key, id: 'card-' + (position + 1) };
  });
}
export async function collectCards({ from, to, store, execute = run, report = console.error, now = Date.now }) {
  const today = seoulTime(now()).slice(0, 7);
  if (![from, to].every(m => /^\d{4}-(0[1-9]|1[0-2])$/.test(m)) || from > to || to > today) {
    throw Error('Expected a past or current YYYY-MM range');
  }
  const members = listedCards(await execute({ inventory: true }));
  const cards = [];
  for (const member of members) {
    cards.push(...await collectMember({ from, to, store, execute, report, member, today }));
  }
  return cards.sort((a, b) => a.month.localeCompare(b.month));
}
export async function collectMember({ from, to, store, execute = run, report = console.error, member,
  today = seoulTime(Date.now()).slice(0, 7) }) {
  const { name, key } = member;
  const cards = [];
  let cursor;
  let unavailable = false;
  for (let m = to; m >= from; m = previous(m)) {
    const type = 'card-' + m;
    const saved = store.get(type, key);
    let card = saved?.cards[0];
    if (!reusable(saved, m, today) || !card?.complete || card.month !== m || card.name !== name) {
      const data = unavailable ? null : await execute({ from: m, to: m, piece: name, member, cursor });
      card = data?.cards[0] ?? { name, month: m, last4: null, totalKRW: null, sumKRW: null, matchesKRW: null,
        count: 0, complete: false, status: 'not_available', transactions: [] };
      if (card.name !== name || card.month !== m) throw Error('Unexpected card or month');
      unavailable = card.status === 'not_available';
      const { month, status, totalKRW, sumKRW, matchesKRW } = card;
      const identity = { id: member.id, closed: member.closed, last4: card.last4 ?? null };
      Object.assign(card, identity);
      card.cardType = member.type;
      card.cardKey = key;
      const output = data ?? { app: 'naverpay', readOnly: true, accounts: [], cards: [card],
        coverage: [{ name, month, status, totalKRW, sumKRW, matchesKRW }] };
      store.put(type, key, { ...output, ...identity });
      cursor = m;
      report(m, card.status, card.count, matchesKRW, data?.prompts ?? 0);
    }
    cards.push(card);
  }
  return cards.reverse();
}

// The phone lists newest first. A missing balance cannot prove a join.
export function bankMonths(target, identity, rows, from, to, reachedPrior, priorJoined, footer) {
  const result = [];
  const broken = new Set();
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i];
    const newer = rows[i - 1];
    const expected = newer ? newer.balanceAfter - newer.amount : target.balance;
    if (r.balanceAfter == null || newer?.balanceAfter === null || r.balanceAfter !== expected) broken.add(i);
  }
  const oldest = rows.at(-1)?.date.slice(0, 7);
  const newest = rows[0]?.date.slice(0, 7);
  for (let m = to; m >= from; m = previous(m)) {
    const inMonth = rows.filter(r => r.date.startsWith(m));
    const breaks = [...broken].filter(i =>
      rows[i].date.startsWith(m) || rows[i - 1]?.date.startsWith(m)).length +
      Number(m === oldest && reachedPrior === true && !priorJoined);
    const inPeriod = footer && footer.start <= m + '-01' && footer.end.slice(0, 7) >= m;
    const covered = reachedPrior || inPeriod || oldest && m > oldest && m <= newest;
    const status = breaks ? 'partial' : covered ? (inMonth.length ? 'complete' : 'empty') :
      inMonth.length ? 'partial' : 'not_available';
    result.push({ app: 'naverpay', readOnly: true, ...identity, month: m, footer, bankTransactions: inMonth,
      status, complete: status === 'complete' || status === 'empty', breaks });
  }
  return result.reverse();
}
export async function collectBank({ target, from, to, store, execute = run, bankAnchor, now = Date.now }) {
  const current = seoulTime(now()).slice(0, 7);
  let rows = [];
  let files;
  await execute({ bankTarget: target, from, to, bankAnchor }, invoke, delay, (part, first, anchor) => {
    if (first) {
      rows = [];
      if (anchor) {
        const key = JSON.stringify([part.account, part.bank, part.last4]);
        for (let m = to; m >= from; m = previous(m)) {
          const saved = store.get(target.group + '-' + m, key);
          if (saved) rows.push(...saved.bankTransactions);
        }
        if (rows.at(-1)?.rawLabel !== anchor.labels.at(-1)) throw Error('Bank checkpoint changed');
      }
    }
    const { account, bank, last4 } = part;
    rows.push(...part.bankTransactions);
    const balance = part.opening === undefined ? target.balance : part.opening;
    files = bankMonths({ balance }, { id: target.id, closed: target.closed ?? false, account, bank, last4: last4 ?? null }, rows, from, to,
      part.reachedPrior, part.priorJoined, part.footer);
    for (const file of files) {
      if (part.resume && !file.bankTransactions.length) continue;
      const type = target.group + '-' + file.month;
      const key = JSON.stringify([account, bank, last4]);
      const existing = store.get(type, key);
      if (existing?.complete && reusable(existing, file.month, current)) {
        Object.assign(file, existing);
        continue;
      }
      if (existing?.complete && !file.complete && part.resume) continue;
      if (!file.complete && existing?.bankTransactions.length > file.bankTransactions.length) continue;
      store.put(type, key, file);
    }
    if (part.stopped) throw Error('Bank list stopped at ' + part.stopped);
  });
  return files;
}
export async function collectBalances(store, execute = run) {
  const result = await execute({ balances: true });
  if (!result.complete) throw Error('Incomplete balance list');
  for (const item of result.accounts) {
    const key = JSON.stringify([item.group, item.name, item.institutionIcon, item.last4, item.position]);
    const { id, closed = false, last4 = null } = item;
    store.put('balance', key, { app: 'naverpay', readOnly: true, id, closed, last4, accounts: [item] });
  }
  return result.accounts;
}
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [dir, from, to, scope = 'all'] = process.argv.slice(2);
  if (!env('IFA_UDID') || !dir) throw Error('Set IFA_UDID and supply DIRECTORY FROM TO');
  try {
    const store = privateStore(dir);
    if (!['all', 'cards', 'banks', 'balances', 'bills'].includes(scope)) throw Error('Unknown scope');
    if (scope === 'cards' || scope === 'all') await collectCards({ from, to, store });
    if (scope === 'banks' || scope === 'all') {
      const { accounts, complete } = await run({ bankInventory: true });
      if (!complete) throw Error('Incomplete account directory');
      for (const target of accounts.filter(a => a.group === 'bank')) {
        const files = await collectBank({ target, from, to, store });
        for (const file of files) console.error(file.month, file.status, file.bankTransactions.length, file.breaks);
      }
    }
    if (scope === 'balances' || scope === 'all') await collectBalances(store);
    if (scope === 'bills' || scope === 'all') {
      const data = await run({ bills: true });
      store.put('bills', 'upcoming', data);
      if (!data.complete) throw Error('Incomplete bill list');
    }
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
