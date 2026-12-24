import { randomUUID } from 'node:crypto';
import {
  appendFileSync,
  existsSync,
  linkSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { join } from 'node:path';
import { validateUdid } from './ifa-runner.mjs';

export function ensureDir(dir) {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
}

export function writeJsonAtomic(filePath, value) {
  const tmp = `${filePath}.${randomUUID()}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, filePath);
}

export function readJsonSafe(filePath, fallback) {
  if (!existsSync(filePath)) return fallback;
  try {
    return JSON.parse(readFileSync(filePath, 'utf8'));
  } catch {
    return fallback;
  }
}

export function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === 'EPERM';
  }
}

export function readLiveLock(lockPath) {
  const lock = readJsonSafe(lockPath, null);
  return isPidAlive(lock?.pid) ? lock : null;
}

// Deleting a dead owner's lock is a check and then an unlink, so one process at a time may do it: a slower one would
// delete the lock a faster one just took. SQLite's file lock ends with its process, so a killed reclaimer blocks nobody.
function reclaimDeadLock(candidate, lockPath) {
  const guardPath = `${lockPath}.reclaim`;
  writeFileSync(guardPath, '', { flag: 'a', mode: 0o600 });
  const { DatabaseSync } = process.getBuiltinModule('node:sqlite');
  const guard = new DatabaseSync(guardPath);
  try {
    guard.exec('PRAGMA busy_timeout = 5000; BEGIN EXCLUSIVE');
    const existing = readJsonSafe(lockPath, null);
    if (existing && !isPidAlive(existing.pid)) unlinkSync(lockPath);
    linkSync(candidate, lockPath);
  } finally {
    guard.close();
  }
}

export function acquireProcessLock(lockPath, stateDir) {
  // Publish a complete lock without replacing a concurrent writer's claim.
  const candidate = `${lockPath}.${randomUUID()}.tmp`;
  const lock = { pid: process.pid, startedAt: new Date().toISOString() };
  writeFileSync(candidate, JSON.stringify(lock), { mode: 0o600 });
  try {
    const existing = readJsonSafe(lockPath, null);
    if (existing && !isPidAlive(existing.pid)) reclaimDeadLock(candidate, lockPath);
    else linkSync(candidate, lockPath);
  } catch (err) {
    if (err.code !== 'EEXIST') throw err;
    const ownerPid = readLiveLock(lockPath)?.pid;
    throw Object.assign(
      new Error(`Fleet state at ${stateDir} is locked. Use --server to talk to the running server.`),
      { status: 409, code: 'fleet_state_locked', ownerPid },
    );
  } finally {
    unlinkSync(candidate);
  }
}

export function releaseProcessLock(lockPath) {
  const existing = readJsonSafe(lockPath, null);
  if (existing && existing.pid === process.pid) {
    try {
      unlinkSync(lockPath);
    } catch {
      // ignore
    }
  }
}

export function deviceLogPath(logsDir, udid) {
  const safe = validateUdid(udid);
  if (!safe) {
    throw Object.assign(new Error('valid UDID required for log path'), { status: 400, code: 'invalid_request' });
  }
  return join(logsDir, `${safe}.jsonl`);
}

export function appendDeviceLog(logsDir, udid, event, detail = {}) {
  if (!udid) return;
  const entry = {
    ts: new Date().toISOString(),
    udid,
    event,
    ...detail,
  };
  try {
    ensureDir(logsDir);
    appendFileSync(deviceLogPath(logsDir, udid), `${JSON.stringify(entry)}\n`, { mode: 0o600 });
  } catch {
    // Logging must never crash worker execution
  }
}

export function readDeviceLogFile(logsDir, udid, { limit = 100 } = {}) {
  const logPath = deviceLogPath(logsDir, udid);
  if (!existsSync(logPath)) return { logPath, entries: [] };
  const lines = readFileSync(logPath, 'utf8')
    .split('\n')
    .filter(Boolean);
  const sliced = lines.slice(-Math.max(1, Math.min(2000, Number(limit) || 100)));
  const entries = sliced.map((l) => {
    try {
      return JSON.parse(l);
    } catch {
      return { raw: l };
    }
  });
  return { logPath, entries };
}
