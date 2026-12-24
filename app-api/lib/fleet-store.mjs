import { randomUUID } from 'node:crypto';
import {
  accessSync,
  appendFileSync,
  constants as fsConstants,
  existsSync,
  linkSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { join } from 'node:path';
import { phoneKey, validateUdid } from './ifa-runner.mjs';

const STRICT_UTF8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
const MAX_JSON_DEPTH = 128;
const LOCK_SLEEP_BUF = new Int32Array(new SharedArrayBuffer(4));
const HELD_WRITE_LOCKS = new Set();

export function statStamp(filePath) {
  try {
    const st = lstatSync(filePath, { bigint: true });
    return `${st.dev}:${st.ino}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`;
  } catch (err) {
    if (err?.code === 'ENOENT') return null;
    throw err;
  }
}

export function withStateWriteLock(statePath, fn, { timeoutMs = 5000 } = {}) {
  const lockFile = `${statePath}.wlock`;
  if (HELD_WRITE_LOCKS.has(lockFile)) return fn();
  const payload = JSON.stringify({ pid: process.pid, at: Date.now() });
  const deadline = Date.now() + timeoutMs;
  const candidate = `${lockFile}.${randomUUID()}.tmp`;
  try {
    // Write full lock payload to a temp file before linking so ENOSPC/EFBIG never leaves an empty .wlock behind.
    writeFileSync(candidate, payload, { mode: 0o600 });
    while (true) {
      try {
        linkSync(candidate, lockFile);
        break;
      } catch (err) {
        if (err?.code !== 'EEXIST') throw err;
        const existing = readJsonSafe(lockFile, null);
        const deadOwner = existing && Number.isInteger(existing.pid) && !isPidAlive(existing.pid);
        let staleCorrupt = false;
        if (!existing) {
          try {
            staleCorrupt = Date.now() - lstatSync(lockFile).mtimeMs > 1000;
          } catch {
            staleCorrupt = false;
          }
        }
        if (deadOwner || staleCorrupt) {
          try {
            reclaimDeadLock(candidate, lockFile);
            break;
          } catch (reclaimErr) {
            if (reclaimErr?.code === 'EEXIST') continue;
            throw reclaimErr;
          }
        }
        if (Date.now() >= deadline) {
          throw Object.assign(new Error(`Timed out waiting for Fleet state write lock (${lockFile})`), {
            status: 503,
            code: 'fleet_state_busy',
          });
        }
        Atomics.wait(LOCK_SLEEP_BUF, 0, 0, 5);
      }
    }
  } finally {
    try {
      unlinkSync(candidate);
    } catch {
      // ignore
    }
  }
  HELD_WRITE_LOCKS.add(lockFile);
  try {
    return fn();
  } finally {
    HELD_WRITE_LOCKS.delete(lockFile);
    try {
      unlinkSync(lockFile);
    } catch {
      // ignore
    }
  }
}

function isHex4(raw, i) {
  if (i + 4 > raw.length) return false;
  for (let j = 0; j < 4; j += 1) {
    const c = raw.charCodeAt(i + j);
    const hex = (c >= 48 && c <= 57) || (c >= 65 && c <= 70) || (c >= 97 && c <= 102);
    if (!hex) return false;
  }
  return true;
}

function assertStrictJson(raw) {
  const stack = [];
  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (ch === '{') {
      stack.push({ kind: '{', keys: new Set(), expectKey: true, currentKey: null });
      if (stack.length >= MAX_JSON_DEPTH) throw new Error('Fleet state JSON nesting exceeds limit');
    } else if (ch === '[') {
      stack.push({ kind: '[', expectKey: false, currentKey: null });
      if (stack.length >= MAX_JSON_DEPTH) throw new Error('Fleet state JSON nesting exceeds limit');
    } else if (ch === '}' || ch === ']') {
      stack.pop();
    } else if (ch === ',') {
      const top = stack[stack.length - 1];
      if (top?.kind === '{') {
        top.expectKey = true;
        top.currentKey = null;
      }
    } else if (ch === ':') {
      const top = stack[stack.length - 1];
      if (top?.kind === '{') top.expectKey = false;
    } else if (ch === '"') {
      const start = i;
      i += 1;
      while (i < raw.length && raw[i] !== '"') {
        if (raw[i] === '\\') {
          if (raw[i + 1] === 'u') {
            if (!isHex4(raw, i + 2)) throw new Error('Invalid unicode escape in Fleet state JSON');
            const code = parseInt(raw.slice(i + 2, i + 6), 16);
            if (code >= 0xd800 && code <= 0xdbff) {
              if (raw[i + 6] !== '\\' || raw[i + 7] !== 'u' || !isHex4(raw, i + 8)) {
                throw new Error('Invalid lone high surrogate in Fleet state JSON');
              }
              const low = parseInt(raw.slice(i + 8, i + 12), 16);
              if (low < 0xdc00 || low > 0xdfff) {
                throw new Error('Invalid surrogate pair in Fleet state JSON');
              }
              i += 12;
              continue;
            }
            if (code >= 0xdc00 && code <= 0xdfff) {
              throw new Error('Invalid lone low surrogate in Fleet state JSON');
            }
            i += 6;
            continue;
          }
          i += 2;
          continue;
        }
        i += 1;
      }
      const top = stack[stack.length - 1];
      if (top?.kind === '{' && top.expectKey) {
        const key = JSON.parse(raw.slice(start, i + 1));
        if (top.keys.has(key)) throw new Error('Duplicate key in Fleet state JSON');
        top.keys.add(key);
        top.currentKey = key;
        top.expectKey = false;
      }
    } else if (ch === '-' || (ch >= '0' && ch <= '9')) {
      const start = i;
      while (i + 1 < raw.length && /[0-9eE.+\-]/.test(raw[i + 1])) i += 1;
      const token = raw.slice(start, i + 1);
      const num = Number(token);
      if (!Number.isFinite(num) || Math.abs(num) > 1e308) {
        throw new Error('Invalid out-of-range number in Fleet state JSON');
      }
      if (
        stack.length === 3 &&
        stack[0].kind === '{' &&
        stack[0].currentKey === 'paused' &&
        stack[1].kind === '{' &&
        stack[2].kind === '{' &&
        stack[2].currentKey === 'ownerPid' &&
        !/^[1-9][0-9]*$/.test(token)
      ) {
        throw new Error('Invalid Fleet pause ownerPid');
      }
    }
  }
}

export function sanitizeJsonValue(value, depth = 0, limit = 64) {
  if (typeof value === 'string') return value.toWellFormed();
  if (typeof value === 'number') return Number.isFinite(value) && Math.abs(value) <= 1e308 ? value : null;
  if (Array.isArray(value)) {
    if (depth + 1 > limit) {
      throw Object.assign(new Error('JSON nesting exceeds allowed depth'), { status: 400, code: 'invalid_request' });
    }
    return value.map((item) => sanitizeJsonValue(item, depth + 1, limit));
  }
  if (value && typeof value === 'object') {
    if (depth + 1 > limit) {
      throw Object.assign(new Error('JSON nesting exceeds allowed depth'), { status: 400, code: 'invalid_request' });
    }
    const out = {};
    for (const [k, v] of Object.entries(value)) {
      if (v === undefined) continue;
      out[k.toWellFormed()] = sanitizeJsonValue(v, depth + 1, limit);
    }
    return out;
  }
  return value;
}

export function ensureDir(dir) {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
}

export function assertFileReplaceable(filePath) {
  let st;
  try {
    st = lstatSync(filePath);
  } catch (err) {
    if (err?.code === 'ENOENT') return;
    throw err;
  }
  if ((st.mode & 0o222) === 0) {
    throw Object.assign(new Error(`EACCES: permission denied, file is read-only '${filePath}'`), {
      code: 'EACCES',
    });
  }
  accessSync(filePath, fsConstants.W_OK);
}

export function writeJsonAtomic(filePath, value, { expectedStamp } = {}) {
  assertFileReplaceable(filePath);
  const safe = sanitizeJsonValue(value, 0, MAX_JSON_DEPTH - 1);
  const tmp = `${filePath}.${randomUUID()}.tmp`;
  try {
    writeFileSync(tmp, `${JSON.stringify(safe, null, 2)}\n`, { mode: 0o600 });
    if (expectedStamp !== undefined && statStamp(filePath) !== expectedStamp) {
      try {
        unlinkSync(tmp);
      } catch {
        // ignore
      }
      return false;
    }
    renameSync(tmp, filePath);
    return true;
  } catch (err) {
    try {
      unlinkSync(tmp);
    } catch {
      // ignore
    }
    throw err;
  }
}

export function readJsonSafe(filePath, fallback) {
  if (!existsSync(filePath)) return fallback;
  try {
    return JSON.parse(readFileSync(filePath, 'utf8'));
  } catch {
    return fallback;
  }
}

/**
 * Read and strictly validate Fleet's `state.json`. Returns `null` only when the
 * file does not exist; throws on unreadable files, invalid JSON, or malformed
 * `paused` entries so callers fail closed without overwriting state.
 */
export function readValidatedFleetState(filePath) {
  try {
    lstatSync(filePath);
  } catch (err) {
    if (err?.code === 'ENOENT') return null;
    throw err;
  }
  const bytes = readFileSync(filePath);
  const raw = STRICT_UTF8.decode(bytes);
  assertStrictJson(raw);
  const state = JSON.parse(raw);
  if (!state || typeof state !== 'object' || Array.isArray(state)) {
    throw new Error('Invalid Fleet state root');
  }
  if (!Object.hasOwn(state, 'paused') || !state.paused || typeof state.paused !== 'object' || Array.isArray(state.paused)) {
    throw new Error('Invalid Fleet pause map');
  }
  const seenKeys = new Set();
  for (const [k, entry] of Object.entries(state.paused)) {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry) || typeof entry.paused !== 'boolean') {
      throw new Error('Invalid Fleet pause entry');
    }
    const isDefault = k.toLowerCase() === 'default';
    if (!isDefault) {
      if (!k) throw new Error('Invalid empty Fleet pause key');
      validateUdid(k);
    }
    const normKey = k.toLowerCase();
    if (seenKeys.has(normKey)) {
      throw new Error('Duplicate normalized Fleet pause key');
    }
    seenKeys.add(normKey);
    if (Object.hasOwn(entry, 'udid')) {
      if (entry.udid === null) {
        if (!isDefault) throw new Error('Invalid null udid on named Fleet pause entry');
      } else if (typeof entry.udid !== 'string' || isDefault) {
        throw new Error('Invalid or mismatched Fleet pause udid');
      } else {
        validateUdid(entry.udid);
        if (phoneKey(entry.udid) !== phoneKey(k)) {
          throw new Error('Invalid or mismatched Fleet pause udid');
        }
      }
    }
    if (Object.hasOwn(entry, 'persistent') && typeof entry.persistent !== 'boolean') {
      throw new Error('Invalid Fleet pause persistent flag');
    }
    if (
      Object.hasOwn(entry, 'ownerPid') &&
      (!Number.isInteger(entry.ownerPid) || entry.ownerPid <= 0 || entry.ownerPid > 0x7fffffff)
    ) {
      throw new Error('Invalid Fleet pause ownerPid');
    }
    if (Object.hasOwn(entry, 'reason') && entry.reason !== null && typeof entry.reason !== 'string') {
      throw new Error('Invalid Fleet pause reason');
    }
    if (Object.hasOwn(entry, 'pausedAt') && entry.pausedAt !== null && typeof entry.pausedAt !== 'string') {
      throw new Error('Invalid Fleet pause pausedAt');
    }
  }
  return state;
}

export function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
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
    const deadOwner = existing && !isPidAlive(existing.pid);
    let staleCorrupt = false;
    if (!existing) {
      try {
        staleCorrupt = Date.now() - lstatSync(lockPath).mtimeMs > 1000;
      } catch {
        staleCorrupt = false;
      }
    }
    if (deadOwner || staleCorrupt) unlinkSync(lockPath);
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

function conflictError(code, message, extra) {
  return Object.assign(new Error(message), { status: 409, code, ...extra });
}

export function findDiskJob(diskState, jobId) {
  return Array.isArray(diskState?.jobs) ? diskState.jobs.find((j) => j?.jobId === jobId) || null : null;
}

export function buildSingleKeyPauseMap(diskPaused, key, snap, deletePauseKey = null) {
  const nextPaused = {};
  for (const [k, st] of Object.entries(diskPaused || {})) {
    const norm = phoneKey(k.toLowerCase() === 'default' ? null : (st?.udid || k));
    if (norm === key) continue;
    nextPaused[k] = st;
  }
  if (deletePauseKey) delete snap[deletePauseKey];
  if (Object.hasOwn(snap, key)) nextPaused[key] = snap[key];
  return nextPaused;
}

export function mergeResumedMap(diskResumed, markResumedKey = null) {
  const next = {};
  if (diskResumed && typeof diskResumed === 'object' && !Array.isArray(diskResumed)) {
    for (const [k, v] of Object.entries(diskResumed)) {
      if (typeof v === 'string' && v) next[k] = v;
    }
  }
  if (markResumedKey) next[markResumedKey] = `${Date.now()}:${randomUUID()}`;
  return next;
}

export function isRunningJobOwned(diskState, spec) {
  const dj = findDiskJob(diskState, spec.jobId);
  const diskActiveId = diskState?.activeJobs?.[spec.activeKey];
  const owned = Boolean(
    dj &&
      dj.state === 'running' &&
      diskActiveId === spec.jobId &&
      (spec.claimId === undefined || dj.claimId === spec.claimId) &&
      (spec.expectedStepIndex === undefined || dj.currentStepIndex === spec.expectedStepIndex),
  );
  return { owned, diskJob: dj };
}

export function assertResumeCommitAllowed(diskState, resumeCommit, terminalStates, activePause = null) {
  if (resumeCommit.abortIfPausedKey && activePause) {
    throw conflictError('paused_for_human', `Device ${resumeCommit.abortIfPausedKey} was paused concurrently`);
  }
  const dj = findDiskJob(diskState, resumeCommit.jobId);
  if (!dj || terminalStates.has(dj.state)) {
    throw conflictError('job_already_terminal', `Job ${resumeCommit.jobId} is already ${dj ? dj.state : 'gone'} on disk`);
  }
  if (dj.state !== 'paused_stuck') {
    throw conflictError('job_not_stuck', `Job ${resumeCommit.jobId} is ${dj.state}, not paused_stuck`);
  }
  if (resumeCommit.expectedStepIndex !== undefined && dj.currentStepIndex !== resumeCommit.expectedStepIndex) {
    throw conflictError(
      'job_state_changed',
      `Job ${resumeCommit.jobId} advanced from step ${resumeCommit.expectedStepIndex} to ${dj.currentStepIndex}`,
    );
  }
  if (dj.stuckOutcomeUnknown && resumeCommit.action === 'retry' && resumeCommit.confirmUnknown !== true) {
    throw conflictError(
      'unknown_outcome_confirmation_required',
      'Cannot blindly retry a step with outcome=unknown (input may have reached the phone). Inspect the screen first, then pass confirmUnknown=true, or resume with action="skip" / "abort".',
    );
  }
  if (dj.stuckOutcomeUnknown && resumeCommit.expectedUnknown === false && resumeCommit.confirmUnknown !== true) {
    throw conflictError(
      'unknown_outcome_confirmation_required',
      'Job entered an unverified unknown state concurrently. Re-inspect before resuming.',
    );
  }
  const diskActiveId = diskState.activeJobs?.[resumeCommit.clearActiveKey];
  if (diskActiveId && diskActiveId !== resumeCommit.jobId) {
    throw conflictError('active_job_changed', `Active job on ${resumeCommit.clearActiveKey} changed to ${diskActiveId}`);
  }
}

export function mergeFleetStateForSave({
  diskState,
  jobs,
  maxStoredJobs,
  evictedJobIds,
  dirtyJobIds,
  activeJobs,
  ownedActiveKeys,
  deviceQueues,
  canaries,
  terminalStates,
  claimJob,
  finalizeJob,
  resumeCommit,
  prependQueue,
  newJobId,
}) {
  const evictIds = new Set();
  if (jobs.size > maxStoredJobs) {
    let remaining = jobs.size;
    for (const [id, job] of jobs) {
      if (remaining <= maxStoredJobs) break;
      if (terminalStates.has(job.state)) {
        evictIds.add(id);
        remaining -= 1;
      }
    }
  }
  const mergedJobs = new Map();
  if (Array.isArray(diskState?.jobs)) {
    for (const dj of diskState.jobs) {
      if (!dj?.jobId || evictIds.has(dj.jobId) || evictedJobIds.has(dj.jobId)) continue;
      mergedJobs.set(dj.jobId, dj);
    }
  }
  for (const [id, j] of jobs) {
    if (evictIds.has(id)) continue;
    const diskJob = mergedJobs.get(id);
    if (claimJob && id === claimJob.jobId) {
      mergedJobs.set(id, { ...j, ...claimJob.patch });
      continue;
    }
    if (finalizeJob && id === finalizeJob.jobId) {
      mergedJobs.set(id, diskJob && terminalStates.has(diskJob.state) ? diskJob : { ...j, ...finalizeJob.patch });
      continue;
    }
    if (resumeCommit && id === resumeCommit.jobId) {
      mergedJobs.set(id, { ...j, ...resumeCommit.patch });
      continue;
    }
    if (!diskJob) {
      if (!diskState || id === newJobId) mergedJobs.set(id, j);
    } else if (!dirtyJobIds.has(id)) {
      mergedJobs.set(id, diskJob);
    } else if (terminalStates.has(diskJob.state) && !terminalStates.has(j.state)) {
      mergedJobs.set(id, diskJob);
    } else {
      const localTs = Date.parse(j.updatedAt) || 0;
      const diskTs = Date.parse(diskJob.updatedAt) || 0;
      mergedJobs.set(id, localTs >= diskTs ? j : diskJob);
    }
  }
  const clearActiveKey = finalizeJob?.activeKey ?? resumeCommit?.clearActiveKey ?? null;
  const clearJobId = finalizeJob?.jobId ?? resumeCommit?.jobId ?? null;
  const activeObj = {};
  if (diskState?.activeJobs && typeof diskState.activeJobs === 'object') {
    for (const [k, id] of Object.entries(diskState.activeJobs)) {
      if (clearActiveKey === k && clearJobId === id) continue;
      const diskJob = mergedJobs.get(id);
      if (diskJob && (diskJob.state === 'running' || diskJob.state === 'paused_stuck')) activeObj[k] = id;
    }
  }
  if (claimJob) activeObj[claimJob.activeKey] = claimJob.jobId;
  for (const [k, id] of activeJobs) {
    if (clearActiveKey === k && clearJobId === id) continue;
    const j = mergedJobs.get(id);
    if (!j || (j.state !== 'running' && j.state !== 'paused_stuck')) continue;
    if (!Object.hasOwn(activeObj, k)) {
      activeObj[k] = id;
    } else if (activeObj[k] !== id && ownedActiveKeys.has(k) && dirtyJobIds.has(id)) {
      const diskJob = mergedJobs.get(activeObj[k]);
      if ((Date.parse(j.updatedAt) || 0) >= (Date.parse(diskJob?.updatedAt) || 0)) activeObj[k] = id;
    }
  }
  const queuesObj = {};
  if (diskState?.deviceQueues && typeof diskState.deviceQueues === 'object') {
    for (const [k, q] of Object.entries(diskState.deviceQueues)) {
      if (!Array.isArray(q)) continue;
      queuesObj[k] = q.filter((id) => {
        if (evictedJobIds.has(id) || activeObj[k] === id) return false;
        const j = mergedJobs.get(id);
        return j && j.state === 'queued';
      });
    }
  }
  for (const [k, q] of deviceQueues) {
    const target = queuesObj[k] ? [...queuesObj[k]] : [];
    for (const id of q) {
      if (activeObj[k] === id || target.includes(id)) continue;
      const j = mergedJobs.get(id);
      if (j && j.state === 'queued') target.push(id);
    }
    queuesObj[k] = target;
  }
  if (Array.isArray(prependQueue)) {
    for (const { key: pk, jobId: pid } of prependQueue) {
      const j = mergedJobs.get(pid);
      if (!j || j.state !== 'queued' || activeObj[pk] === pid) continue;
      const q = (queuesObj[pk] || []).filter((id) => id !== pid);
      q.unshift(pid);
      queuesObj[pk] = q;
    }
  }
  if (resumeCommit?.enqueueKey && resumeCommit?.enqueueJobId) {
    const q = (queuesObj[resumeCommit.enqueueKey] || []).filter((id) => id !== resumeCommit.enqueueJobId);
    q.unshift(resumeCommit.enqueueJobId);
    queuesObj[resumeCommit.enqueueKey] = q;
  }
  const mergedCanaries = new Map();
  if (Array.isArray(diskState?.canaries)) {
    for (const dc of diskState.canaries) {
      if (dc?.canaryId) mergedCanaries.set(dc.canaryId, dc);
    }
  }
  for (const [cid, c] of canaries) mergedCanaries.set(cid, c);
  return {
    evictIds,
    jobs: Array.from(mergedJobs.values()),
    deviceQueues: queuesObj,
    activeJobs: activeObj,
    canaries: Array.from(mergedCanaries.values()),
  };
}

function cleanOwnerIds(ownerIds) {
  return Array.isArray(ownerIds) ? ownerIds.filter((id) => typeof id === 'string' && id) : [];
}

export function mergeDiskPausesIntoController({
  diskPaused,
  pauseController,
  syncedPauseKeys,
  ignorePauseKey = null,
  expiredDefault = null,
}) {
  const defaultKey = phoneKey(null);
  const diskPausedKeys = new Set();
  for (const [k, st] of Object.entries(diskPaused)) {
    const key = phoneKey(k.toLowerCase() === 'default' ? null : (st.udid || k));
    if (ignorePauseKey === key) continue;
    if (key === defaultKey && !st.persistent) {
      if (st.ownerPid && !isPidAlive(st.ownerPid)) continue;
      if (
        expiredDefault &&
        st.ownerPid === expiredDefault.ownerPid &&
        (st.pausedAt || null) === expiredDefault.pausedAt
      ) {
        continue;
      }
    }
    if (!st.paused) continue;
    diskPausedKeys.add(key);
    const existing = pauseController.pausedDevices.get(key);
    if (!existing) {
      const udid = key === defaultKey ? null : (st.udid || k);
      const entry = {
        udid,
        paused: true,
        reason: String(st.reason || 'Human takeover requested'),
        pausedAt: st.pausedAt || new Date().toISOString(),
      };
      if (key === defaultKey) {
        if (st.persistent) entry.persistent = true;
        else {
          entry.ownerPid = st.ownerPid ?? null;
          const cleanIds = cleanOwnerIds(st.ownerIds);
          if (cleanIds.length) entry.ownerIds = cleanIds;
        }
      }
      pauseController.pausedDevices.set(key, entry);
      syncedPauseKeys.add(key);
    } else if (key === defaultKey && st.persistent && !existing.persistent) {
      existing.persistent = true;
      delete existing.ownerPid;
      delete existing.ownerIds;
      if (st.pausedAt) existing.pausedAt = st.pausedAt;
      if (st.reason) existing.reason = String(st.reason);
      syncedPauseKeys.add(key);
    } else if (key === defaultKey && existing.persistent && !st.persistent && syncedPauseKeys.has(key)) {
      delete existing.persistent;
      existing.ownerPid = st.ownerPid ?? null;
      const diskIds = cleanOwnerIds(st.ownerIds);
      if (diskIds.length) existing.ownerIds = diskIds;
      else delete existing.ownerIds;
      if (st.pausedAt) existing.pausedAt = st.pausedAt;
      if (st.reason) existing.reason = String(st.reason);
      syncedPauseKeys.add(key);
    } else if (key === defaultKey && !existing.persistent) {
      const currentOwner = existing.ownerPid === undefined ? process.pid : existing.ownerPid;
      const diskIds = cleanOwnerIds(st.ownerIds);
      const curIds = cleanOwnerIds(existing.ownerIds);
      const ownersChanged = diskIds.length !== curIds.length || diskIds.some((id, i) => id !== curIds[i]);
      const supersededByDisk =
        ownersChanged ||
        (st.pausedAt && st.pausedAt !== existing.pausedAt) ||
        (st.reason && String(st.reason) !== existing.reason);
      if (!st.ownerPid && currentOwner !== null) {
        existing.ownerPid = null;
        delete existing.ownerIds;
        if (st.pausedAt) existing.pausedAt = st.pausedAt;
        if (st.reason) existing.reason = String(st.reason);
        syncedPauseKeys.add(key);
      } else if (
        (supersededByDisk && (!st.ownerPid || isPidAlive(st.ownerPid))) ||
        (st.ownerPid && st.ownerPid !== currentOwner && st.ownerPid !== process.pid && isPidAlive(st.ownerPid))
      ) {
        existing.ownerPid = st.ownerPid ?? null;
        if (diskIds.length) existing.ownerIds = diskIds;
        else delete existing.ownerIds;
        if (st.pausedAt) existing.pausedAt = st.pausedAt;
        if (st.reason) existing.reason = String(st.reason);
        syncedPauseKeys.add(key);
      }
    }
  }
  for (const key of Array.from(pauseController.pausedDevices.keys())) {
    if (key !== ignorePauseKey && syncedPauseKeys.has(key) && !diskPausedKeys.has(key)) {
      pauseController.pausedDevices.delete(key);
      syncedPauseKeys.delete(key);
    }
  }
}

export function applyDefaultPauseOwner(diskDefault, snapDefault, curMem, addDefaultOwnerId) {
  if (diskDefault?.paused && diskDefault.persistent && !snapDefault.persistent) {
    snapDefault.persistent = true;
    delete snapDefault.ownerPid;
    delete snapDefault.ownerIds;
    if (curMem) {
      curMem.persistent = true;
      delete curMem.ownerPid;
      delete curMem.ownerIds;
    }
    return;
  }
  if (snapDefault.persistent) return;
  const externalLive =
    diskDefault?.paused &&
    !diskDefault.persistent &&
    (!diskDefault.ownerPid || (diskDefault.ownerPid !== process.pid && isPidAlive(diskDefault.ownerPid)));
  const untrackedSamePid =
    diskDefault?.paused && !diskDefault.persistent && diskDefault.ownerPid === process.pid && !Array.isArray(diskDefault.ownerIds);
  if (externalLive || untrackedSamePid) {
    delete snapDefault.ownerPid;
    delete snapDefault.ownerIds;
    if (curMem) {
      curMem.ownerPid = null;
      delete curMem.ownerIds;
    }
    return;
  }
  const prevIds =
    diskDefault?.paused && !diskDefault.persistent && diskDefault.ownerPid === process.pid ? cleanOwnerIds(diskDefault.ownerIds) : [];
  const mergedIds = Array.from(new Set([...prevIds, addDefaultOwnerId]));
  snapDefault.ownerPid = process.pid;
  snapDefault.ownerIds = mergedIds;
  if (curMem) {
    curMem.ownerPid = process.pid;
    curMem.ownerIds = mergedIds;
  }
}

export function releaseDefaultPauseOwner(diskPaused, ownerId) {
  const cur = diskPaused?.default;
  if (!cur || !cur.paused || cur.persistent || cur.ownerPid !== process.pid) return null;
  const ids = cleanOwnerIds(cur.ownerIds);
  if (!ids.includes(ownerId)) return null;
  const remaining = ids.filter((id) => id !== ownerId);
  const nextPaused = { ...(diskPaused || {}) };
  if (remaining.length > 0) {
    nextPaused.default = { ...cur, ownerIds: remaining };
  } else {
    delete nextPaused.default;
  }
  return nextPaused;
}
