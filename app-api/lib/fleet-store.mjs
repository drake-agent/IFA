import { randomUUID } from 'node:crypto';
import {
  appendFileSync,
  existsSync,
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

export function acquireProcessLock(lockPath, stateDir) {
  const existing = readJsonSafe(lockPath, null);
  if (existing && existing.pid && existing.pid !== process.pid && isPidAlive(existing.pid)) {
    throw Object.assign(
      new Error(
        `Fleet state at ${stateDir} is already owned by live process PID ${existing.pid}. Use --server to talk to the running server instead of opening a second local FleetManager.`,
      ),
      { status: 409, code: 'fleet_state_locked', ownerPid: existing.pid },
    );
  }
  writeJsonAtomic(lockPath, { pid: process.pid, startedAt: new Date().toISOString() });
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
