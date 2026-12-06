import { createHash, randomUUID } from 'node:crypto';
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { join, resolve, sep } from 'node:path';
import { RECIPES_DIR, validateRecipeName, validateUdid } from './ifa-runner.mjs';
import { PauseController } from './pause.mjs';

const DEFAULT_STATE_DIR = join(homedir(), '.local', 'state', 'ifa', 'fleet');

/**
 * Recipes that MUST NEVER run through Fleet directly because they bypass
 * human confirmation stores (e.g. KakaoTalk 2-step X-Confirm-Token flow).
 */
export const BLOCKED_FLEET_RECIPES = new Set(['kakao-send-confirm']);

const ALLOWED_SOM_ACTIONS = new Set(['observe', 'tap', 'type', 'scroll']);

function ensureDir(dir) {
  mkdirSync(dir, { recursive: true, mode: 0o700 });
}

function writeJsonAtomic(filePath, value) {
  const tmp = `${filePath}.${randomUUID()}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, filePath);
}

function readJsonSafe(filePath, fallback) {
  if (!existsSync(filePath)) return fallback;
  try {
    return JSON.parse(readFileSync(filePath, 'utf8'));
  } catch {
    return fallback;
  }
}

function canonicalStringify(value) {
  if (value === null || typeof value !== 'object') return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(canonicalStringify).join(',')}]`;
  const keys = Object.keys(value).sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalStringify(value[k])}`).join(',')}}`;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function isPidAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 1) return false;
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return err?.code === 'EPERM';
  }
}

function extractCauseCode(result) {
  return result?.reason?.code || result?.error?.code || 'step_failed';
}

function isAuthOrLockScreen(reading) {
  const elements = reading?.elements || [];
  const text = elements
    .map((e) => `${e?.label || ''} ${e?.value || ''} ${e?.title || ''}`)
    .join(' ');
  return /(Face ID|Touch ID|암호 입력|Enter Passcode|Passcode|인증번호|본인인증|CAPTCHA|보안문자)/i.test(text);
}

function fingerprintReading(reading) {
  const apps = (reading?.apps || []).map((a) => a?.bundle_id || a?.name || '').join(',');
  const elems = (reading?.elements || [])
    .slice(0, 40)
    .map((e) => `${e?.role || ''}:${e?.label || ''}:${e?.value || ''}`)
    .join('|');
  return createHash('sha1').update(`${apps}#${elems}`).digest('hex').slice(0, 12);
}

function validateGatewayUrl(rawUrl, allowedHosts = null) {
  let parsed;
  try {
    parsed = new URL(String(rawUrl));
  } catch {
    throw Object.assign(new Error('`network.gatewayCheckUrl` must be a valid http(s) URL'), {
      status: 400,
      code: 'invalid_request',
    });
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw Object.assign(new Error('`network.gatewayCheckUrl` must use http: or https:'), {
      status: 400,
      code: 'invalid_request',
    });
  }
  if (parsed.username || parsed.password) {
    throw Object.assign(new Error('`network.gatewayCheckUrl` must not embed credentials'), {
      status: 400,
      code: 'invalid_request',
    });
  }
  if (Array.isArray(allowedHosts) && allowedHosts.length > 0) {
    const hostLower = parsed.hostname.toLowerCase();
    const ok = allowedHosts.some((h) => String(h).trim().toLowerCase() === hostLower);
    if (!ok) {
      throw Object.assign(
        new Error(`gateway host "${parsed.hostname}" is not in allowedGatewayHosts`),
        { status: 403, code: 'gateway_host_not_allowed' },
      );
    }
  }
  return parsed.toString();
}

function assertRecipeAllowed(recipeName, { allowedRecipes = null, blockedRecipes = BLOCKED_FLEET_RECIPES, forVerify = false } = {}) {
  const safe = validateRecipeName(recipeName);
  if (blockedRecipes.has(safe) || /confirm/i.test(safe)) {
    throw Object.assign(
      new Error(`Recipe "${safe}" is blocked in Fleet — use the dedicated 2-step confirmation endpoint instead`),
      { status: 403, code: 'recipe_blocked_in_fleet' },
    );
  }
  if (forVerify && /(send|post|publish|confirm|buy|pay|transfer)/i.test(safe)) {
    throw Object.assign(
      new Error(`Verify step recipe "${safe}" must be read-only`),
      { status: 403, code: 'verify_recipe_must_be_readonly' },
    );
  }
  if (allowedRecipes && !allowedRecipes.has(safe)) {
    throw Object.assign(
      new Error(`Recipe "${safe}" is not in the server's Fleet recipe allowlist`),
      { status: 403, code: 'recipe_not_allowed' },
    );
  }
  return safe;
}

/**
 * Normalize and validate a workflow spec into an ordered list of typed steps:
 * - script   (SAME — deterministic QuickJS recipe, or inline code when trusted operator enables allowInlineCode)
 * - decision (DECISION — human or model choice)
 * - som      (Set-of-Mark observe/tap/type/scroll action)
 * - verify   (Post-condition confirmation — must specify concrete check, read-only)
 */
export function normalizeWorkflow(input, policy = {}) {
  const {
    allowInlineCode = false,
    allowedRecipes = null,
    blockedRecipes = BLOCKED_FLEET_RECIPES,
  } = policy;

  if (!input || typeof input !== 'object') {
    throw Object.assign(new Error('workflow must be an object'), { status: 400, code: 'invalid_request' });
  }
  const name = typeof input.name === 'string' && input.name.trim()
    ? input.name.trim()
    : input.recipe
      ? String(input.recipe)
      : 'workflow';

  let rawSteps = Array.isArray(input.steps) ? input.steps : null;
  if (!rawSteps) {
    if (!input.recipe && !input.code) {
      throw Object.assign(new Error('workflow requires `steps` array, or `recipe` / `code`'), {
        status: 400,
        code: 'invalid_request',
      });
    }
    rawSteps = [
      {
        id: 'run',
        kind: 'script',
        recipe: input.recipe || null,
        code: input.code || null,
        args: input.args || {},
        fallback: input.fallback || 'none',
        visionInstruction: input.visionInstruction || null,
      },
    ];
    if (input.verify) {
      rawSteps.push({
        id: 'verify',
        kind: 'verify',
        ...(typeof input.verify === 'object' ? input.verify : { expectText: String(input.verify) }),
      });
    }
  }

  if (rawSteps.length === 0) {
    throw Object.assign(new Error('workflow `steps` must not be empty'), { status: 400, code: 'invalid_request' });
  }

  const steps = rawSteps.map((s, idx) => {
    if (!s || typeof s !== 'object') {
      throw Object.assign(new Error(`workflow step ${idx} must be an object`), {
        status: 400,
        code: 'invalid_request',
      });
    }
    const kind = s.kind || 'script';
    if (!['script', 'decision', 'som', 'verify'].includes(kind)) {
      throw Object.assign(new Error(`unsupported step kind: ${kind}`), { status: 400, code: 'invalid_request' });
    }
    const id = typeof s.id === 'string' && s.id.trim() ? s.id.trim() : `step-${idx + 1}`;
    const args = s.args && typeof s.args === 'object' && !Array.isArray(s.args) ? { ...s.args } : {};

    if (kind === 'script') {
      if (s.code) {
        if (!allowInlineCode) {
          throw Object.assign(
            new Error('Inline QuickJS `code` steps are disabled by default (operator must enable allowInlineCode)'),
            { status: 403, code: 'inline_code_disabled' },
          );
        }
        if (typeof s.code !== 'string' || !s.code.trim()) {
          throw Object.assign(new Error(`step "${id}" code must be a non-empty string`), {
            status: 400,
            code: 'invalid_request',
          });
        }
      } else if (s.recipe) {
        assertRecipeAllowed(s.recipe, { allowedRecipes, blockedRecipes, forVerify: false });
      } else {
        throw Object.assign(new Error(`script step "${id}" requires \`recipe\` (or \`code\` when enabled)`), {
          status: 400,
          code: 'invalid_request',
        });
      }
      if (s.fallback !== undefined && s.fallback !== 'none' && s.fallback !== 'vision') {
        throw Object.assign(new Error(`step "${id}" fallback must be "none" or "vision"`), {
          status: 400,
          code: 'invalid_request',
        });
      }
    }

    if (kind === 'som') {
      const action = s.action || 'observe';
      if (!ALLOWED_SOM_ACTIONS.has(action)) {
        throw Object.assign(
          new Error(`unsupported som step action "${action}" (supported: observe, tap, type, scroll)`),
          { status: 400, code: 'invalid_request' },
        );
      }
      if (action === 'tap' && !s.target) {
        throw Object.assign(new Error(`som tap step "${id}" requires \`target\``), {
          status: 400,
          code: 'invalid_request',
        });
      }
      if (action === 'type' && typeof s.text !== 'string') {
        throw Object.assign(new Error(`som type step "${id}" requires string \`text\``), {
          status: 400,
          code: 'invalid_request',
        });
      }
    }

    if (kind === 'verify') {
      if (s.code) {
        throw Object.assign(new Error('Verify steps cannot run arbitrary inline `code`; use expectText/expectApp or a read-only recipe'), {
          status: 403,
          code: 'verify_inline_code_disallowed',
        });
      }
      if (s.recipe) {
        assertRecipeAllowed(s.recipe, { allowedRecipes, blockedRecipes, forVerify: true });
      }
      const hasCondition = Boolean(
        s.recipe ||
          (typeof s.expectText === 'string' && s.expectText.length > 0) ||
          (typeof s.expectApp === 'string' && s.expectApp.length > 0),
      );
      if (!hasCondition) {
        throw Object.assign(
          new Error(`verify step "${id}" must specify at least one condition (expectText, expectApp, or read-only recipe)`),
          { status: 400, code: 'verify_condition_required' },
        );
      }
    }

    return {
      ...s,
      id,
      kind,
      args,
    };
  });

  if (input.requireVerify === true && !steps.some((s) => s.kind === 'verify')) {
    throw Object.assign(
      new Error('workflow requires at least one `verify` step (requireVerify=true)'),
      { status: 400, code: 'verify_step_required' },
    );
  }

  return {
    name,
    requireVerify: input.requireVerify === true,
    pauseOnError: input.pauseOnError !== false,
    checkNetwork: input.checkNetwork !== false,
    checkEveryStep: input.checkEveryStep === true,
    steps,
  };
}

/**
 * Compute a tamper-evident hash over the workflow steps, execution policy
 * (checkNetwork / checkEveryStep), AND the on-disk content of every referenced recipe file.
 */
export function computeWorkflowHash(workflow, { recipesDir = RECIPES_DIR, policy = {} } = {}) {
  const normalized = normalizeWorkflow(workflow, policy);
  const recipeHashes = {};
  const resolvedRecipesDir = recipesDir ? resolve(recipesDir) : null;

  if (resolvedRecipesDir) {
    for (const s of normalized.steps) {
      if (!s.recipe) continue;
      if (recipeHashes[s.recipe] !== undefined) continue;
      const filePath = resolve(resolvedRecipesDir, `${s.recipe}.js`);
      if (filePath.startsWith(`${resolvedRecipesDir}${sep}`) && existsSync(filePath)) {
        recipeHashes[s.recipe] = createHash('sha256').update(readFileSync(filePath)).digest('hex');
      } else {
        recipeHashes[s.recipe] = null;
      }
    }
  }

  return createHash('sha256')
    .update(
      canonicalStringify({
        name: normalized.name,
        checkNetwork: normalized.checkNetwork,
        checkEveryStep: normalized.checkEveryStep,
        steps: normalized.steps,
        recipeHashes,
      }),
    )
    .digest('hex')
    .slice(0, 24);
}

/**
 * Multi-iPhone Fleet Manager:
 * - Independent per-iPhone FIFO queue + persistent per-iPhone JSONL log
 * - Serializes with legacy HTTP/MCP commands on the same CallQueue per UDID
 * - Fault isolation: a stuck iPhone auto-pauses ONLY itself (with server-named screenshot)
 *   while every other iPhone keeps running uninterrupted
 * - Hybrid execution: deterministic QuickJS scripts + step-level SoM/Vision recovery + read-only verify
 * - Network egress IP pinning check (start vs. end of session)
 * - Canary-first rollout (verify on 1 phone -> fan out to N) & one-change experiment runner
 */
export class FleetManager {
  constructor(options = {}) {
    this.runner = options.runner;
    this.callQueue = options.callQueue || null;
    this.pauseController = options.pauseController || new PauseController();
    this.somController = options.somController || null;
    this.visionHandler = options.visionHandler || null;
    this.decisionHandler = options.decisionHandler || null;
    this.networkChecker = options.networkChecker || null;
    this.stateDir = options.stateDir || process.env.IFA_FLEET_STATE_DIR || DEFAULT_STATE_DIR;
    this.maxStoredJobs = options.maxStoredJobs || 1000;
    this.captureScreenshotOnStuck = options.captureScreenshotOnStuck !== false;

    // Security policy controls
    this.allowInlineCode =
      options.allowInlineCode === true || process.env.IFA_FLEET_ALLOW_INLINE_CODE === '1';
    this.allowedRecipes = options.allowedRecipes ? new Set(options.allowedRecipes) : null;
    this.blockedRecipes = new Set([
      ...BLOCKED_FLEET_RECIPES,
      ...(Array.isArray(options.blockedRecipes) ? options.blockedRecipes : []),
    ]);
    this.allowedGatewayHosts =
      options.allowedGatewayHosts ||
      (process.env.IFA_FLEET_GATEWAY_HOSTS
        ? process.env.IFA_FLEET_GATEWAY_HOSTS.split(',').map((s) => s.trim()).filter(Boolean)
        : null);
    this.allowGatewayUrls =
      options.allowGatewayUrls === true ||
      Boolean(this.allowedGatewayHosts && this.allowedGatewayHosts.length > 0);
    this.enforceProcessLock = options.enforceProcessLock === true;
    this.autoStartWorkers = options.autoStartWorkers !== false;

    this.logsDir = join(this.stateDir, 'logs');
    this.artifactsDir = join(this.stateDir, 'artifacts');
    this.devicesPath = join(this.stateDir, 'devices.json');
    this.statePath = join(this.stateDir, 'state.json');
    this.lockPath = join(this.stateDir, 'fleet.lock');

    ensureDir(this.stateDir);
    ensureDir(this.logsDir);
    ensureDir(this.artifactsDir);

    if (this.enforceProcessLock) {
      this._acquireProcessLock();
    }

    /** @type {Map<string, object>} key = udid.toLowerCase() */
    this.devices = new Map();
    /** @type {Map<string, object>} key = jobId */
    this.jobs = new Map();
    /** @type {Map<string, string[]>} key = udid.toLowerCase() -> queued jobIds */
    this.deviceQueues = new Map();
    /** @type {Map<string, string>} key = udid.toLowerCase() -> currently active/paused jobId */
    this.activeJobs = new Map();
    /** @type {Map<string, object>} key = canaryId */
    this.canaries = new Map();

    // Runtime-only worker state
    this._workers = new Map();
    this._jobWaiters = new Map();
    this._rrCursor = 0;

    this._loadFromDisk();

    if (this.autoStartWorkers) {
      this._kickRecoveredQueues();
    }
  }

  _workflowPolicy() {
    return {
      allowInlineCode: this.allowInlineCode,
      allowedRecipes: this.allowedRecipes,
      blockedRecipes: this.blockedRecipes,
    };
  }

  _recipesDir() {
    return this.runner?.recipesDir || RECIPES_DIR;
  }

  _acquireProcessLock() {
    const existing = readJsonSafe(this.lockPath, null);
    if (existing && existing.pid && existing.pid !== process.pid && isPidAlive(existing.pid)) {
      throw Object.assign(
        new Error(
          `Fleet state at ${this.stateDir} is already owned by live process PID ${existing.pid}. Use --server to talk to the running server instead of opening a second local FleetManager.`,
        ),
        { status: 409, code: 'fleet_state_locked', ownerPid: existing.pid },
      );
    }
    writeJsonAtomic(this.lockPath, { pid: process.pid, startedAt: new Date().toISOString() });
  }

  close() {
    const existing = readJsonSafe(this.lockPath, null);
    if (existing && existing.pid === process.pid) {
      try {
        unlinkSync(this.lockPath);
      } catch {
        // ignore
      }
    }
  }

  _key(udid) {
    return String(udid).toLowerCase();
  }

  _logPath(udid) {
    const safe = validateUdid(udid);
    if (!safe) throw Object.assign(new Error('valid UDID required for log path'), { status: 400, code: 'invalid_request' });
    return join(this.logsDir, `${safe}.jsonl`);
  }

  _log(udid, event, detail = {}) {
    if (!udid) return;
    const entry = {
      ts: new Date().toISOString(),
      udid,
      event,
      ...detail,
    };
    try {
      ensureDir(this.logsDir);
      appendFileSync(this._logPath(udid), `${JSON.stringify(entry)}\n`, { mode: 0o600 });
    } catch {
      // Logging must never crash worker execution
    }
  }

  _saveDevices() {
    ensureDir(this.stateDir);
    writeJsonAtomic(this.devicesPath, {
      version: 1,
      devices: Array.from(this.devices.values()),
    });
  }

  _saveState() {
    ensureDir(this.stateDir);
    if (this.jobs.size > this.maxStoredJobs) {
      for (const [id, job] of this.jobs) {
        if (this.jobs.size <= this.maxStoredJobs) break;
        if (job.state === 'done' || job.state === 'failed' || job.state === 'cancelled') {
          this.jobs.delete(id);
        }
      }
    }
    const queuesObj = {};
    for (const [k, q] of this.deviceQueues) queuesObj[k] = q;
    const activeObj = {};
    for (const [k, id] of this.activeJobs) activeObj[k] = id;
    const pausedObj = {};
    for (const [k, dev] of this.devices) {
      const st = this.pauseController.status(dev.udid);
      if (st.paused) pausedObj[k] = st;
    }

    writeJsonAtomic(this.statePath, {
      version: 1,
      jobs: Array.from(this.jobs.values()),
      deviceQueues: queuesObj,
      activeJobs: activeObj,
      paused: pausedObj,
      canaries: Array.from(this.canaries.values()),
    });
  }

  _loadFromDisk() {
    const devData = readJsonSafe(this.devicesPath, null);
    if (devData && Array.isArray(devData.devices)) {
      for (const d of devData.devices) {
        if (d?.udid && validateUdid(d.udid)) {
          this.devices.set(this._key(d.udid), d);
        }
      }
    }

    const stData = readJsonSafe(this.statePath, null);
    if (!stData) return;

    if (Array.isArray(stData.jobs)) {
      for (const j of stData.jobs) {
        if (!j?.jobId) continue;
        // Safety on crash recovery: never blindly re-run an in-flight job whose input may have reached the phone.
        if (j.state === 'running') {
          j.state = 'paused_stuck';
          j.stuckReason = 'interrupted_before_completion';
          j.stuckOutcomeUnknown = true;
          j.updatedAt = new Date().toISOString();
        }
        this.jobs.set(j.jobId, j);
      }
    }
    if (stData.deviceQueues && typeof stData.deviceQueues === 'object') {
      for (const [k, q] of Object.entries(stData.deviceQueues)) {
        if (Array.isArray(q)) {
          this.deviceQueues.set(k, q.filter((id) => this.jobs.has(id)));
        }
      }
    }
    if (stData.activeJobs && typeof stData.activeJobs === 'object') {
      for (const [k, id] of Object.entries(stData.activeJobs)) {
        if (this.jobs.has(id)) {
          this.activeJobs.set(k, id);
          const job = this.jobs.get(id);
          if (job.state === 'paused_stuck') {
            this.pauseController.pause(job.udid, {
              reason: job.stuckReason || 'Paused before restart',
            });
          }
        }
      }
    }
    if (stData.paused && typeof stData.paused === 'object') {
      for (const [, st] of Object.entries(stData.paused)) {
        if (st?.udid && st.paused) {
          this.pauseController.pause(st.udid, { reason: st.reason || 'Paused' });
        }
      }
    }
    if (Array.isArray(stData.canaries)) {
      for (const c of stData.canaries) {
        if (c?.canaryId) this.canaries.set(c.canaryId, c);
      }
    }
  }

  _kickRecoveredQueues() {
    for (const [k, q] of this.deviceQueues) {
      if (!q || q.length === 0) continue;
      if (this.activeJobs.has(k)) continue;
      const dev = this.devices.get(k);
      const udid = dev?.udid || this.jobs.get(q[0])?.udid;
      if (!udid) continue;
      if (this.pauseController.status(udid).paused) continue;
      queueMicrotask(() => this._kickDeviceWorker(udid));
    }
  }

  /**
   * Register or update a managed iPhone slot (alias, tags, proxy/network rules).
   */
  registerDevice(
    { udid, alias = null, tags = [], network = null, ready = true, connection = null, model = null, iosVersion = null } = {},
    { trustedOperator = false } = {},
  ) {
    const safeUdid = validateUdid(udid);
    if (!safeUdid) {
      throw Object.assign(new Error('`udid` is required'), { status: 400, code: 'invalid_request' });
    }

    let validatedNetwork = null;
    if (network !== null && network !== undefined) {
      if (typeof network !== 'object' || Array.isArray(network)) {
        throw Object.assign(new Error('`network` must be an object'), { status: 400, code: 'invalid_request' });
      }
      validatedNetwork = {
        expectedRegion: network.expectedRegion ? String(network.expectedRegion).trim() : null,
        expectedIp: network.expectedIp ? String(network.expectedIp).trim() : null,
        gatewayCheckUrl: null,
      };
      if (network.gatewayCheckUrl) {
        if (!trustedOperator && !this.allowGatewayUrls) {
          throw Object.assign(
            new Error(
              'Setting `network.gatewayCheckUrl` via untrusted API is disabled (configure IFA_FLEET_GATEWAY_HOSTS or register locally)',
            ),
            { status: 403, code: 'gateway_url_not_allowed' },
          );
        }
        validatedNetwork.gatewayCheckUrl = validateGatewayUrl(
          network.gatewayCheckUrl,
          trustedOperator ? null : this.allowedGatewayHosts,
        );
      }
    }

    const key = this._key(safeUdid);
    const existing = this.devices.get(key);
    const nextAlias = alias || existing?.alias || `phone-${String(this.devices.size + 1).padStart(2, '0')}`;
    const cleanTags = Array.isArray(tags)
      ? Array.from(new Set(tags.map((t) => String(t).trim()).filter(Boolean)))
      : existing?.tags || [];

    const record = {
      udid: safeUdid,
      alias: String(nextAlias).trim(),
      tags: cleanTags,
      network: network !== null ? validatedNetwork : existing?.network || null,
      connection: connection ?? existing?.connection ?? null,
      model: model ?? existing?.model ?? null,
      iosVersion: iosVersion ?? existing?.iosVersion ?? null,
      ready: ready ?? existing?.ready ?? false,
      lastSeenAt: new Date().toISOString(),
    };
    this.devices.set(key, record);
    if (!this.deviceQueues.has(key)) this.deviceQueues.set(key, []);
    this._saveDevices();
    this._log(safeUdid, 'device_registered', { alias: record.alias, tags: record.tags });
    return { ...record };
  }

  /**
   * Discover ALL connected iPhones via `ifa devices` (ignoring default IFA_UDID/config udid)
   * and sync them into the fleet registry.
   */
  async syncDevices() {
    if (!this.runner || typeof this.runner.listDevices !== 'function') {
      throw Object.assign(new Error('IFA runner with listDevices() is required'), {
        status: 500,
        code: 'runner_missing',
      });
    }
    const res = await this.runner.listDevices({ ignoreSelected: true });
    if (!res || res.ok === false) {
      return { ok: false, error: res?.error || { code: 'discovery_failed', message: 'ifa devices failed' } };
    }
    const seenKeys = new Set();
    const synced = [];
    for (const d of res.devices || []) {
      if (!d?.udid) continue;
      const key = this._key(d.udid);
      seenKeys.add(key);
      const existing = this.devices.get(key);
      const rec = this.registerDevice(
        {
          udid: d.udid,
          alias: existing?.alias,
          tags: existing?.tags || [],
          network: null, // preserve existing network config
          ready: d.ready === true,
          connection: d.connection || null,
          model: d.model || null,
          iosVersion: d.ios_version || null,
        },
        { trustedOperator: true },
      );
      synced.push(rec);
    }
    for (const [k, dev] of this.devices) {
      if (!seenKeys.has(k)) {
        dev.ready = false;
      }
    }
    this._saveDevices();
    return { ok: true, count: synced.length, devices: synced };
  }

  /**
   * Resolve a device by UDID or alias.
   */
  resolveDevice(ref) {
    if (!ref || typeof ref !== 'string') return null;
    const lower = ref.trim().toLowerCase();
    if (this.devices.has(lower)) return this.devices.get(lower);
    for (const dev of this.devices.values()) {
      if (dev.alias.toLowerCase() === lower) return dev;
    }
    try {
      const safe = validateUdid(ref.trim());
      if (safe) {
        return this.registerDevice({ udid: safe, ready: true });
      }
    } catch {
      return null;
    }
    return null;
  }

  /**
   * Pick a free (least-busy, ready, unpaused) iPhone, optionally filtered by tag.
   */
  pickFreeDevice({ tag = null } = {}) {
    const candidates = Array.from(this.devices.values()).filter((d) => {
      if (!d.ready) return false;
      if (tag && !(d.tags || []).includes(tag)) return false;
      if (this.pauseController.status(d.udid).paused) return false;
      const activeId = this.activeJobs.get(this._key(d.udid));
      if (activeId) {
        const activeJob = this.jobs.get(activeId);
        if (activeJob?.state === 'paused_stuck') return false;
      }
      return true;
    });
    if (candidates.length === 0) return null;

    candidates.sort((a, b) => {
      const ka = this._key(a.udid);
      const kb = this._key(b.udid);
      const loadA = (this.activeJobs.has(ka) ? 1 : 0) + (this.deviceQueues.get(ka)?.length || 0);
      const loadB = (this.activeJobs.has(kb) ? 1 : 0) + (this.deviceQueues.get(kb)?.length || 0);
      if (loadA !== loadB) return loadA - loadB;
      return a.alias.localeCompare(b.alias);
    });

    const minLoad =
      (this.activeJobs.has(this._key(candidates[0].udid)) ? 1 : 0) +
      (this.deviceQueues.get(this._key(candidates[0].udid))?.length || 0);
    const tied = candidates.filter((d) => {
      const k = this._key(d.udid);
      const load = (this.activeJobs.has(k) ? 1 : 0) + (this.deviceQueues.get(k)?.length || 0);
      return load === minLoad;
    });
    const picked = tied[this._rrCursor % tied.length];
    this._rrCursor += 1;
    return picked;
  }

  /**
   * Read per-device structured JSONL log entries (newest last).
   */
  readDeviceLogs(deviceRef, { limit = 100 } = {}) {
    const dev = this.resolveDevice(deviceRef);
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    const logPath = this._logPath(dev.udid);
    if (!existsSync(logPath)) return { udid: dev.udid, alias: dev.alias, entries: [] };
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
    return { udid: dev.udid, alias: dev.alias, logPath, count: entries.length, entries };
  }

  /**
   * Live Fleet Status Board: one row per iPhone showing queue, active progress, and stuck/paused state.
   */
  getStatus() {
    const rows = [];
    const summary = {
      total: 0,
      free: 0,
      running: 0,
      paused: 0,
      offline: 0,
      queuedJobs: 0,
      completedJobs: 0,
    };

    const sorted = Array.from(this.devices.values()).sort((a, b) => a.alias.localeCompare(b.alias));
    for (const dev of sorted) {
      const key = this._key(dev.udid);
      const queueIds = this.deviceQueues.get(key) || [];
      const activeId = this.activeJobs.get(key) || null;
      const activeJob = activeId ? this.jobs.get(activeId) || null : null;
      const pause = this.pauseController.status(dev.udid);

      const devJobs = Array.from(this.jobs.values()).filter((j) => this._key(j.udid) === key);
      const doneCount = devJobs.filter((j) => j.state === 'done').length;
      const lastJob = devJobs.at(-1) || null;

      let state = 'free';
      let detail = 'queue empty';
      if (pause.paused || activeJob?.state === 'paused_stuck') {
        state = 'paused';
        detail = activeJob?.stuckReason || pause.reason || 'paused';
      } else if (activeJob && activeJob.state === 'running') {
        state = 'running';
        const stepPos = Math.min(activeJob.currentStepIndex + 1, activeJob.workflow.steps.length);
        detail = `job ${stepPos}/${activeJob.workflow.steps.length} (${activeJob.workflow.name})`;
      } else if (!dev.ready) {
        state = 'offline';
        detail = 'not ready';
      } else if (queueIds.length > 0) {
        state = 'running';
        detail = `${queueIds.length} queued`;
      } else if (doneCount > 0 && lastJob?.state === 'done') {
        state = 'free';
        detail = `last ${lastJob.workflow.steps.length}/${lastJob.workflow.steps.length} done`;
      }

      summary.total += 1;
      summary[state] = (summary[state] || 0) + 1;
      summary.queuedJobs += queueIds.length;
      summary.completedJobs += doneCount;

      rows.push({
        alias: dev.alias,
        udid: dev.udid,
        tags: dev.tags || [],
        ready: dev.ready,
        state,
        detail,
        queueDepth: queueIds.length,
        completedCount: doneCount,
        activeJob: activeJob
          ? {
              jobId: activeJob.jobId,
              name: activeJob.workflow.name,
              state: activeJob.state,
              step: `${Math.min(activeJob.currentStepIndex + 1, activeJob.workflow.steps.length)}/${activeJob.workflow.steps.length}`,
              stuckReason: activeJob.stuckReason || null,
              stuckOutcomeUnknown: Boolean(activeJob.stuckOutcomeUnknown),
              screenshotPath: activeJob.stuckScreenshotPath || null,
            }
          : null,
        pause: pause.paused ? pause : null,
        network: dev.network
          ? {
              expectedRegion: dev.network.expectedRegion || null,
              lastIp: dev.lastNetwork?.ip || null,
              lastRegion: dev.lastNetwork?.region || null,
            }
          : null,
      });
    }

    return {
      ok: true,
      timestamp: new Date().toISOString(),
      summary,
      devices: rows,
    };
  }

  getJob(jobId) {
    return this.jobs.get(jobId) || null;
  }

  listJobs({ udid = null, limit = 50 } = {}) {
    let arr = Array.from(this.jobs.values());
    if (udid) {
      const k = this._key(udid);
      arr = arr.filter((j) => this._key(j.udid) === k);
    }
    return arr.slice(-limit).reverse();
  }

  /**
   * Enqueue a workflow job onto a specific iPhone (by udid/alias) or the least-busy free iPhone ('any_free').
   */
  enqueue({ device = 'any_free', tag = null, workflow, metadata = null } = {}) {
    const policy = this._workflowPolicy();
    const normalized = normalizeWorkflow(workflow, policy);
    const targetDev =
      !device || device === 'any_free' ? this.pickFreeDevice({ tag }) : this.resolveDevice(device);

    if (!targetDev) {
      throw Object.assign(
        new Error(
          !device || device === 'any_free'
            ? 'No ready, unpaused iPhone is available in the fleet'
            : `Unknown iPhone: ${device}`,
        ),
        { status: 404, code: 'no_available_device' },
      );
    }

    const jobId = `job_${randomUUID().slice(0, 12)}`;
    const now = new Date().toISOString();
    const job = {
      jobId,
      udid: targetDev.udid,
      alias: targetDev.alias,
      workflow: normalized,
      workflowHash: computeWorkflowHash(normalized, { recipesDir: this._recipesDir(), policy }),
      metadata: metadata || null,
      state: 'queued',
      currentStepIndex: 0,
      stepResults: [],
      sessionNetwork: null,
      stuckReason: null,
      stuckOutcomeUnknown: false,
      stuckScreenshotPath: null,
      error: null,
      previousErrors: [],
      createdAt: now,
      startedAt: null,
      finishedAt: null,
      updatedAt: now,
    };

    const key = this._key(targetDev.udid);
    this.jobs.set(jobId, job);
    if (!this.deviceQueues.has(key)) this.deviceQueues.set(key, []);
    this.deviceQueues.get(key).push(jobId);
    this._saveState();
    this._log(targetDev.udid, 'job_enqueued', {
      jobId,
      workflow: normalized.name,
      steps: normalized.steps.length,
    });

    this._kickDeviceWorker(targetDev.udid);
    return { ...job };
  }

  /**
   * Wait until a job reaches a terminal or paused_stuck state (or timeoutMs elapses).
   */
  async waitForJob(jobId, { timeoutMs = 60_000 } = {}) {
    const job = this.jobs.get(jobId);
    if (!job) {
      throw Object.assign(new Error(`Unknown jobId: ${jobId}`), { status: 404, code: 'job_not_found' });
    }
    if (['done', 'failed', 'cancelled', 'paused_stuck'].includes(job.state)) {
      return { ...job };
    }
    return new Promise((resolveWait) => {
      let timer;
      const done = (updated) => {
        clearTimeout(timer);
        resolveWait({ ...updated });
      };
      if (!this._jobWaiters.has(jobId)) this._jobWaiters.set(jobId, []);
      this._jobWaiters.get(jobId).push(done);
      timer = setTimeout(() => {
        const list = this._jobWaiters.get(jobId) || [];
        const idx = list.indexOf(done);
        if (idx >= 0) list.splice(idx, 1);
        resolveWait({ ...(this.jobs.get(jobId) || job) });
      }, timeoutMs);
    });
  }

  _notifyWaiters(job) {
    const list = this._jobWaiters.get(job.jobId);
    if (!list || list.length === 0) return;
    this._jobWaiters.delete(job.jobId);
    for (const fn of list) fn(job);
  }

  pauseDevice(deviceRef, { reason = 'Paused by operator' } = {}) {
    const dev = this.resolveDevice(deviceRef);
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    const state = this.pauseController.pause(dev.udid, { reason });
    this._log(dev.udid, 'device_paused', { reason });
    this._saveState();
    return { alias: dev.alias, ...state };
  }

  /**
   * Called by legacy /v1/devices/:udid/resume and MCP device_resume so that
   * resuming via legacy endpoints never orphans a Fleet paused_stuck job or queue.
   */
  handleExternalResume(udid, { action = 'retry', confirmUnknown = false } = {}) {
    let targetUdid = udid;
    if (!targetUdid) {
      // If called on 'default' (no udid) and exactly one Fleet device is registered/paused, resolve it.
      const pausedKeys = Array.from(this.devices.values()).filter(
        (d) => this.pauseController.status(d.udid).paused || this.activeJobs.has(this._key(d.udid)),
      );
      if (pausedKeys.length === 1) {
        targetUdid = pausedKeys[0].udid;
      } else {
        return null;
      }
    }
    const key = this._key(targetUdid);
    const hasFleetWork = this.activeJobs.has(key) || (this.deviceQueues.get(key)?.length || 0) > 0;
    if (!hasFleetWork && !this.devices.has(key)) return null;
    return this.resumeDevice(targetUdid, { action, confirmUnknown });
  }

  /**
   * Resume a paused/stuck iPhone without affecting any other phone.
   * action: 'retry' (re-run stuck step), 'skip' (skip stuck step), 'abort' (fail stuck job and continue queue).
   * If the stuck step had outcome=unknown (or crash recovery), retrying requires explicit `confirmUnknown: true`.
   */
  resumeDevice(deviceRef, { action = 'retry', confirmUnknown = false } = {}) {
    const dev = this.resolveDevice(deviceRef);
    if (!dev) {
      throw Object.assign(new Error(`Unknown device: ${deviceRef}`), { status: 404, code: 'device_not_found' });
    }
    if (!['retry', 'skip', 'abort'].includes(action)) {
      throw Object.assign(new Error('resume action must be retry, skip, or abort'), {
        status: 400,
        code: 'invalid_request',
      });
    }

    const key = this._key(dev.udid);
    const activeId = this.activeJobs.get(key);
    const activeJob = activeId ? this.jobs.get(activeId) : null;

    if (
      activeJob &&
      activeJob.state === 'paused_stuck' &&
      activeJob.stuckOutcomeUnknown &&
      action === 'retry' &&
      confirmUnknown !== true
    ) {
      throw Object.assign(
        new Error(
          'Cannot blindly retry a step with outcome=unknown (input may have reached the phone). Inspect the screen first, then pass confirmUnknown=true, or resume with action="skip" / "abort".',
        ),
        { status: 409, code: 'unknown_outcome_confirmation_required' },
      );
    }

    const res = this.pauseController.resume(dev.udid);
    let affectedJob = null;

    if (activeJob && activeJob.state === 'paused_stuck') {
      affectedJob = activeJob;
      // Archive previous failure into history and clear current error/screenshot fields
      if (activeJob.error || activeJob.stuckReason) {
        if (!Array.isArray(activeJob.previousErrors)) activeJob.previousErrors = [];
        activeJob.previousErrors.push({
          at: activeJob.updatedAt || new Date().toISOString(),
          reason: activeJob.stuckReason,
          error: activeJob.error,
          screenshotPath: activeJob.stuckScreenshotPath || null,
          resolvedBy: action,
        });
      }
      activeJob.stuckReason = null;
      activeJob.stuckOutcomeUnknown = false;
      activeJob.stuckScreenshotPath = null;
      activeJob.error = null;
      activeJob.updatedAt = new Date().toISOString();

      if (action === 'abort') {
        activeJob.state = 'failed';
        activeJob.error = { code: 'aborted_after_stuck', message: 'Job aborted by operator on resume' };
        activeJob.finishedAt = new Date().toISOString();
        this.activeJobs.delete(key);
        this._notifyWaiters(activeJob);
      } else {
        if (action === 'skip' && activeJob.currentStepIndex < activeJob.workflow.steps.length) {
          const skippedStep = activeJob.workflow.steps[activeJob.currentStepIndex];
          activeJob.stepResults.push({
            stepId: skippedStep?.id || `step-${activeJob.currentStepIndex + 1}`,
            kind: skippedStep?.kind || 'script',
            ok: true,
            skipped: true,
            at: new Date().toISOString(),
          });
          activeJob.currentStepIndex += 1;
        }
        activeJob.state = 'queued';
        const q = this.deviceQueues.get(key) || [];
        if (!q.includes(activeJob.jobId)) q.unshift(activeJob.jobId);
        this.deviceQueues.set(key, q);
        this.activeJobs.delete(key);
      }
    }

    this._log(dev.udid, 'device_resumed', { action, jobId: affectedJob?.jobId || null });
    this._saveState();
    this._kickDeviceWorker(dev.udid);

    return {
      alias: dev.alias,
      ...res,
      action,
      job: affectedJob ? { jobId: affectedJob.jobId, state: affectedJob.state } : null,
    };
  }

  _kickDeviceWorker(udid) {
    const key = this._key(udid);
    if (this._workers.has(key)) return;
    if (this.pauseController.status(udid).paused) return;

    const workerPromise = this._runDeviceLoop(udid)
      .catch(() => {})
      .finally(() => {
        this._workers.delete(key);
        const q = this.deviceQueues.get(key) || [];
        if (q.length > 0 && !this.pauseController.status(udid).paused && !this.activeJobs.has(key)) {
          this._kickDeviceWorker(udid);
        }
      });

    this._workers.set(key, workerPromise);
  }

  async _runWithDeviceLock(udid, fn) {
    if (this.callQueue && typeof this.callQueue.runExclusive === 'function') {
      return this.callQueue.runExclusive(udid, fn);
    }
    return fn();
  }

  async _runDeviceLoop(udid) {
    const key = this._key(udid);
    while (true) {
      if (this.pauseController.status(udid).paused) return;
      const queue = this.deviceQueues.get(key) || [];
      if (queue.length === 0) return;

      const jobId = queue.shift();
      const job = this.jobs.get(jobId);
      if (!job || job.state === 'cancelled') continue;

      this.activeJobs.set(key, jobId);
      try {
        await this._executeJob(job);
      } catch (err) {
        // Never leave a job orphaned in `running` or leave waiters hanging!
        await this._pauseStuck(job, {
          code: err?.code || 'worker_exception',
          message: err?.message || String(err),
          stepId: job.workflow.steps[job.currentStepIndex]?.id || null,
          outcomeUnknown: true,
        });
      }

      if (job.state === 'paused_stuck') {
        this._saveState();
        this._notifyWaiters(job);
        return;
      }

      this.activeJobs.delete(key);
      this._saveState();
      this._notifyWaiters(job);
    }
  }

  async _checkDeviceNetwork(dev, stage) {
    const netCfg = dev?.network;
    if (!netCfg) return { ok: true, skipped: true };

    let info = null;
    if (typeof this.networkChecker === 'function') {
      info = await this.networkChecker({ udid: dev.udid, alias: dev.alias, network: netCfg, stage });
    } else if (netCfg.gatewayCheckUrl) {
      const checkUrl = new URL(netCfg.gatewayCheckUrl);
      checkUrl.searchParams.set('udid', dev.udid);
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 5000);
      try {
        // Block redirects to prevent SSRF redirect bypasses
        const resp = await fetch(checkUrl, {
          signal: controller.signal,
          redirect: 'error',
          headers: { 'x-ifa-udid': dev.udid },
        });
        if (!resp.ok) {
          return {
            ok: false,
            code: 'network_gateway_error',
            message: `Gateway check HTTP ${resp.status}`,
          };
        }
        info = await resp.json();
      } catch (err) {
        return {
          ok: false,
          code: 'network_gateway_unreachable',
          message: `Gateway check failed: ${err.message}`,
        };
      } finally {
        clearTimeout(timer);
      }
    } else {
      return { ok: true, skipped: true };
    }

    const ip = info?.ip ? String(info.ip).trim() : null;
    const region = info?.region ? String(info.region).trim() : null;
    if (!ip) {
      return { ok: false, code: 'network_ip_missing', message: 'Network check did not return an IP' };
    }

    dev.lastNetwork = { ip, region, checkedAt: new Date().toISOString() };
    this._saveDevices();
    this._log(dev.udid, 'network_check', { stage, ip, region });

    if (netCfg.expectedIp && ip !== netCfg.expectedIp) {
      return {
        ok: false,
        code: 'ip_mismatch',
        message: `Expected IP ${netCfg.expectedIp}, got ${ip}`,
        ip,
        region,
      };
    }
    if (netCfg.expectedRegion) {
      if (!region) {
        return {
          ok: false,
          code: 'region_missing',
          message: `Expected region ${netCfg.expectedRegion}, but network check omitted region`,
          ip,
          region: null,
        };
      }
      if (region.toLowerCase() !== netCfg.expectedRegion.toLowerCase()) {
        return {
          ok: false,
          code: 'region_mismatch',
          message: `Expected region ${netCfg.expectedRegion}, got ${region}`,
          ip,
          region,
        };
      }
    }
    return { ok: true, ip, region };
  }

  async _pauseStuck(job, { code, message, stepId = null, outcomeUnknown = false }) {
    const dev = this.devices.get(this._key(job.udid));
    let screenshotPath = null;
    if (this.captureScreenshotOnStuck && this.runner && typeof this.runner.screenshot === 'function') {
      // Strictly server-generated filename — never interpolate caller-supplied stepId into path!
      const safeFilename = `${job.udid}-${job.jobId}-${randomUUID().slice(0, 8)}.png`;
      const resolvedArtifacts = resolve(this.artifactsDir);
      const outPath = resolve(resolvedArtifacts, safeFilename);
      if (outPath.startsWith(`${resolvedArtifacts}${sep}`)) {
        try {
          const shot = await this._runWithDeviceLock(job.udid, () =>
            this.runner.screenshot({ udid: job.udid, outputPath: outPath }),
          );
          if (shot?.ok && existsSync(outPath)) {
            screenshotPath = outPath;
          }
        } catch {
          // Best-effort artifact capture
        }
      }
    }

    job.state = 'paused_stuck';
    job.stuckReason = `${code}: ${message}`;
    job.stuckOutcomeUnknown = Boolean(outcomeUnknown);
    job.stuckScreenshotPath = screenshotPath;
    job.error = { code, message, stepId, outcomeUnknown: Boolean(outcomeUnknown) };
    job.updatedAt = new Date().toISOString();

    this.pauseController.pause(job.udid, {
      reason: job.stuckReason,
    });

    this._log(job.udid, 'device_paused_stuck', {
      jobId: job.jobId,
      alias: dev?.alias || job.alias,
      stepIndex: job.currentStepIndex,
      stepId,
      code,
      message,
      outcomeUnknown: Boolean(outcomeUnknown),
      screenshotPath,
    });
    this._saveState();
  }

  async _executeJob(job) {
    const dev = this.devices.get(this._key(job.udid));
    job.state = 'running';
    if (!job.startedAt) job.startedAt = new Date().toISOString();
    job.updatedAt = new Date().toISOString();
    this._saveState();
    this._log(job.udid, 'job_started', {
      jobId: job.jobId,
      workflow: job.workflow.name,
      fromStep: job.currentStepIndex,
    });

    // Slide 03: Pre-session network/IP pin check (only if steps remain or no startIp yet)
    if (job.workflow.checkNetwork && dev?.network && !job.sessionNetwork?.startIp) {
      const preNet = await this._checkDeviceNetwork(dev, 'start');
      if (!preNet.ok) {
        await this._pauseStuck(job, { code: preNet.code, message: preNet.message, stepId: 'network-start' });
        return;
      }
      if (!preNet.skipped) {
        job.sessionNetwork = { startIp: preNet.ip, region: preNet.region, samples: [preNet.ip] };
        this._saveState();
      }
    }

    const steps = job.workflow.steps;
    for (let i = job.currentStepIndex; i < steps.length; i += 1) {
      if (this.pauseController.status(job.udid).paused) {
        job.currentStepIndex = i;
        job.state = 'paused_stuck';
        job.stuckReason = this.pauseController.status(job.udid).reason || 'Paused mid-job';
        return;
      }

      job.currentStepIndex = i;
      const step = steps[i];
      this._log(job.udid, 'step_started', { jobId: job.jobId, stepIndex: i, stepId: step.id, kind: step.kind });

      // Serialize each step on the shared per-UDID CallQueue lock so legacy SoM/App API never overlaps!
      const outcome = await this._runWithDeviceLock(job.udid, () => this._executeStep(job, step));
      job.stepResults.push({
        stepId: step.id,
        kind: step.kind,
        ok: outcome.ok,
        via: outcome.via || step.kind,
        output: outcome.output ?? null,
        error: outcome.ok ? null : { code: outcome.code, message: outcome.message },
        at: new Date().toISOString(),
      });
      job.updatedAt = new Date().toISOString();

      if (!outcome.ok) {
        this._log(job.udid, 'step_failed', {
          jobId: job.jobId,
          stepId: step.id,
          code: outcome.code,
          message: outcome.message,
        });
        if (job.workflow.pauseOnError || outcome.mustPause) {
          await this._pauseStuck(job, {
            code: outcome.code,
            message: outcome.message,
            stepId: step.id,
            outcomeUnknown: Boolean(outcome.outcomeUnknown),
          });
          return;
        }
        job.state = 'failed';
        job.error = { code: outcome.code, message: outcome.message, stepId: step.id };
        job.finishedAt = new Date().toISOString();
        this._log(job.udid, 'job_failed', { jobId: job.jobId, code: outcome.code, message: outcome.message });
        return;
      }

      // Advance step cursor & persist IMMEDIATELY after step succeeds, BEFORE any subsequent network check!
      // That way a failed post-step/end network check + retry NEVER re-executes an already-succeeded step.
      job.currentStepIndex = i + 1;
      this._saveState();
      this._log(job.udid, 'step_succeeded', { jobId: job.jobId, stepId: step.id, via: outcome.via || step.kind });

      if (job.workflow.checkNetwork && job.workflow.checkEveryStep && dev?.network && job.sessionNetwork?.startIp) {
        const midNet = await this._checkDeviceNetwork(dev, `after:${step.id}`);
        if (!midNet.ok) {
          await this._pauseStuck(job, { code: midNet.code, message: midNet.message, stepId: step.id });
          return;
        }
        if (midNet.ip && midNet.ip !== job.sessionNetwork.startIp) {
          await this._pauseStuck(job, {
            code: 'ip_changed_mid_session',
            message: `IP changed mid-session: ${job.sessionNetwork.startIp} -> ${midNet.ip}`,
            stepId: step.id,
          });
          return;
        }
      }
    }

    // Slide 03: End-of-session IP pin verification ("same region. same IP. whole session.")
    if (job.workflow.checkNetwork && dev?.network && job.sessionNetwork?.startIp) {
      const endNet = await this._checkDeviceNetwork(dev, 'end');
      if (!endNet.ok) {
        await this._pauseStuck(job, { code: endNet.code, message: endNet.message, stepId: 'network-end' });
        return;
      }
      if (endNet.ip && endNet.ip !== job.sessionNetwork.startIp) {
        await this._pauseStuck(job, {
          code: 'ip_changed_mid_session',
          message: `IP changed mid-session: ${job.sessionNetwork.startIp} -> ${endNet.ip}`,
          stepId: 'network-end',
        });
        return;
      }
      job.sessionNetwork.endIp = endNet.ip;
      job.sessionNetwork.stable = true;
    }

    job.currentStepIndex = steps.length;
    job.state = 'done';
    job.error = null;
    job.stuckReason = null;
    job.stuckScreenshotPath = null;
    job.finishedAt = new Date().toISOString();
    job.updatedAt = job.finishedAt;
    this._log(job.udid, 'job_done', {
      jobId: job.jobId,
      workflow: job.workflow.name,
      steps: steps.length,
    });
  }

  async _executeStep(job, step) {
    const udid = job.udid;

    if (step.kind === 'script') {
      const res = step.code
        ? await this.runner.runScriptCode(step.code, step.args, { udid })
        : await this.runner.runRecipe(step.recipe, step.args, { udid });

      if (res?.ok) {
        return { ok: true, via: 'script', output: res.outputs ?? res };
      }

      const code = extractCauseCode(res);
      const message = res?.error?.message || res?.reason?.message || 'Script step failed';
      const isUnknown = res?.outcome === 'unknown';
      const isGuarded = code === 'guarded_action';

      // Never auto-recover on guarded money actions or outcome=unknown (input may have fired).
      if (step.fallback === 'vision' && !isUnknown && !isGuarded) {
        if (typeof this.visionHandler !== 'function') {
          return {
            ok: false,
            mustPause: true,
            code: 'vision_handler_not_configured',
            message: `Step "${step.id}" requested fallback="vision", but no visionHandler is configured (original error: ${message})`,
          };
        }
        let observation = null;
        if (this.somController && typeof this.somController.observe === 'function') {
          try {
            const obs = await this.somController.observe({ udid, som: true, ocr: true, icons: true });
            observation = obs?.answer || obs;
          } catch {
            observation = null;
          }
        }
        const recovered = await this.visionHandler({
          udid,
          job,
          step,
          error: { code, message },
          observation,
        });
        this._log(udid, 'step_vision_fallback', {
          jobId: job.jobId,
          stepId: step.id,
          ok: Boolean(recovered?.ok),
          retryStep: Boolean(recovered?.retryStep),
        });
        if (recovered?.ok) {
          if (recovered.retryStep) {
            const retryRes = step.code
              ? await this.runner.runScriptCode(step.code, step.args, { udid })
              : await this.runner.runRecipe(step.recipe, step.args, { udid });
            if (retryRes?.ok) {
              return { ok: true, via: 'vision+script', output: retryRes.outputs ?? retryRes };
            }
            return {
              ok: false,
              mustPause: true,
              outcomeUnknown: retryRes?.outcome === 'unknown',
              code: extractCauseCode(retryRes),
              message: retryRes?.error?.message || 'Script retry failed after vision recovery',
            };
          }
          return { ok: true, via: 'vision', output: recovered.output ?? recovered };
        }
        return {
          ok: false,
          mustPause: true,
          code: recovered?.code || 'vision_recovery_failed',
          message: recovered?.message || `Vision recovery failed after: ${message}`,
        };
      }

      return {
        ok: false,
        mustPause: isUnknown || isGuarded,
        outcomeUnknown: isUnknown,
        code,
        message,
      };
    }

    if (step.kind === 'decision') {
      if (typeof this.decisionHandler !== 'function') {
        return {
          ok: false,
          mustPause: true,
          code: 'human_decision_required',
          message: step.instruction || `Step "${step.id}" requires a human or model decision`,
        };
      }
      const res = await this.decisionHandler({ udid, job, step });
      if (res?.ok) {
        return { ok: true, via: 'decision', output: res.output ?? res };
      }
      return {
        ok: false,
        mustPause: true,
        code: res?.code || 'decision_failed',
        message: res?.message || 'Decision step failed',
      };
    }

    if (step.kind === 'som') {
      if (!this.somController) {
        return { ok: false, mustPause: true, code: 'som_unavailable', message: 'SoM controller not configured' };
      }
      const action = step.action || 'observe';
      if (action === 'tap') {
        const res = await this.somController.tap({ udid, target: step.target, observeAfter: step.observeAfter === true });
        if (res.state === 'succeeded') return { ok: true, via: 'som', output: res.answer };
        return {
          ok: false,
          mustPause: true,
          outcomeUnknown: res.error?.outcome === 'unknown',
          code: res.error?.code || 'som_tap_failed',
          message: res.error?.message || 'SoM tap failed',
        };
      }
      if (action === 'type') {
        const res = await this.somController.type({
          udid,
          target: step.target ?? null,
          text: step.text,
          clear: step.clear === true,
          submit: step.submit === true,
          observeAfter: step.observeAfter === true,
        });
        if (res.state === 'succeeded') return { ok: true, via: 'som', output: res.answer };
        return {
          ok: false,
          mustPause: true,
          outcomeUnknown: res.error?.outcome === 'unknown',
          code: res.error?.code || 'som_type_failed',
          message: res.error?.message || 'SoM type failed',
        };
      }
      if (action === 'scroll') {
        const res = await this.somController.scroll({
          udid,
          direction: step.direction === 'up' ? 'up' : 'down',
          observeAfter: step.observeAfter !== false,
        });
        if (res.state === 'succeeded') return { ok: true, via: 'som', output: res.answer };
        return {
          ok: false,
          mustPause: true,
          outcomeUnknown: res.error?.outcome === 'unknown',
          code: res.error?.code || 'som_scroll_failed',
          message: res.error?.message || 'SoM scroll failed',
        };
      }
      if (action === 'observe') {
        const obs = await this.somController.observe({ udid, som: true, ocr: step.ocr !== false, icons: step.icons === true });
        if (obs.state === 'succeeded') return { ok: true, via: 'som', output: obs.answer };
        return {
          ok: false,
          mustPause: true,
          code: obs.error?.code || 'som_observe_failed',
          message: obs.error?.message || 'SoM observe failed',
        };
      }
      return { ok: false, mustPause: true, code: 'invalid_som_action', message: `Unsupported SoM action: ${action}` };
    }

    if (step.kind === 'verify') {
      const retries = Math.max(0, Number(step.retries ?? 2));
      const delayMs = Math.max(0, Number(step.delayMs ?? 500));
      let lastReason = 'Post-condition verification failed';
      let lastFp = null;
      let sameFpCount = 0;

      for (let attempt = 0; attempt <= retries; attempt += 1) {
        if (attempt > 0 && delayMs > 0) await sleep(delayMs);

        if (step.recipe) {
          const res = await this.runner.runRecipe(step.recipe, step.args, { udid });
          const causeCode = extractCauseCode(res);
          // NEVER retry when outcome is unknown or guarded!
          if (res?.outcome === 'unknown' || causeCode === 'guarded_action') {
            return {
              ok: false,
              mustPause: true,
              outcomeUnknown: res?.outcome === 'unknown',
              code: causeCode,
              message: res?.error?.message || 'Verification recipe returned uncertain/guarded outcome; stopped without retry',
            };
          }
          const outputs = res?.outputs ?? {};
          // Require EXPLICIT boolean confirmation (`verified === true` or `live === true`)
          const verified = res?.ok && (outputs.verified === true || outputs.live === true);
          if (verified) {
            this._log(udid, 'verify_passed', { jobId: job.jobId, stepId: step.id, attempt });
            return { ok: true, via: 'verify', output: outputs };
          }
          lastReason =
            res?.error?.message ||
            outputs?.reason ||
            'Verification recipe did not return explicit `verified: true` or `live: true`';
          continue;
        }

        const reading = await this.runner.readScreen({ udid });
        if (!reading?.ok) {
          if (reading?.outcome === 'unknown') {
            return {
              ok: false,
              mustPause: true,
              outcomeUnknown: true,
              code: extractCauseCode(reading),
              message: reading?.error?.message || 'Screen read returned outcome=unknown during verification',
            };
          }
          lastReason = reading?.error?.message || 'Could not read screen for verification';
          continue;
        }
        if (isAuthOrLockScreen(reading)) {
          return {
            ok: false,
            mustPause: true,
            code: 'auth_screen_detected',
            message: 'Authentication or lock screen detected during verification',
          };
        }
        const fp = fingerprintReading(reading);
        if (fp === lastFp) sameFpCount += 1;
        else {
          lastFp = fp;
          sameFpCount = 0;
        }

        const texts = (reading.elements || [])
          .map((e) => `${e?.label || ''} ${e?.value || ''} ${e?.title || ''}`)
          .join('\n');
        const apps = (reading.apps || []).map((a) => `${a?.bundle_id || ''} ${a?.name || ''}`).join('\n');

        const textOk = !step.expectText || texts.includes(step.expectText);
        const appOk = !step.expectApp || apps.toLowerCase().includes(String(step.expectApp).toLowerCase());
        if (textOk && appOk) {
          this._log(udid, 'verify_passed', { jobId: job.jobId, stepId: step.id, attempt });
          return {
            ok: true,
            via: 'verify',
            output: { verified: true, matchedText: step.expectText || null, matchedApp: step.expectApp || null },
          };
        }
        lastReason = `Expected ${[
          step.expectText ? `text "${step.expectText}"` : null,
          step.expectApp ? `app "${step.expectApp}"` : null,
        ]
          .filter(Boolean)
          .join(' and ')} not found on screen${sameFpCount >= 2 ? ' (screen unchanged)' : ''}`;
      }

      this._log(udid, 'verify_failed', { jobId: job.jobId, stepId: step.id, reason: lastReason });
      return { ok: false, mustPause: true, code: 'verify_failed', message: lastReason };
    }

    return { ok: false, mustPause: true, code: 'unsupported_step', message: `Unsupported step kind: ${step.kind}` };
  }

  /**
   * Slide 06: "check on 1. copy to 20. not the other way."
   * Runs doctor + full workflow on ONE canary iPhone and issues a tamper-evident canary receipt.
   */
  async runCanary({ device, workflow, runDoctor = true, requireVerify = false, timeoutMs = 120_000 } = {}) {
    const dev = this.resolveDevice(device);
    if (!dev) {
      throw Object.assign(new Error(`Unknown canary device: ${device}`), { status: 404, code: 'device_not_found' });
    }
    const policy = this._workflowPolicy();
    const normalized = normalizeWorkflow({ ...workflow, requireVerify }, policy);
    const workflowHash = computeWorkflowHash(normalized, { recipesDir: this._recipesDir(), policy });

    let doctorResult = null;
    if (runDoctor && this.runner && typeof this.runner.doctor === 'function') {
      doctorResult = await this.runner.doctor({ udid: dev.udid, noTouchTest: true });
      if (!doctorResult?.ok || doctorResult?.ready === false) {
        this._log(dev.udid, 'canary_failed', { stage: 'doctor', workflow: normalized.name });
        return {
          ok: false,
          stage: 'doctor',
          error: doctorResult?.error || { code: 'doctor_not_ready', message: 'Canary device failed ifa doctor' },
          doctor: doctorResult,
        };
      }
    }

    const job = this.enqueue({
      device: dev.udid,
      workflow: normalized,
      metadata: { canary: true },
    });
    const finalJob = await this.waitForJob(job.jobId, { timeoutMs });

    if (finalJob.state !== 'done') {
      this._log(dev.udid, 'canary_failed', { stage: 'workflow', jobId: finalJob.jobId, state: finalJob.state });
      return {
        ok: false,
        stage: 'workflow',
        job: finalJob,
        error: finalJob.error || { code: 'canary_workflow_failed', message: `Canary ended in state ${finalJob.state}` },
      };
    }

    const canary = {
      canaryId: `canary_${randomUUID().slice(0, 10)}`,
      udid: dev.udid,
      alias: dev.alias,
      workflowName: normalized.name,
      workflowHash,
      doctorChecked: runDoctor,
      verified: normalized.steps.some((s) => s.kind === 'verify'),
      jobId: finalJob.jobId,
      passedAt: new Date().toISOString(),
    };
    this.canaries.set(canary.canaryId, canary);
    this._saveState();
    this._log(dev.udid, 'canary_passed', { canaryId: canary.canaryId, workflowHash });

    return { ok: true, canary, job: finalJob };
  }

  /**
   * Slide 06: Fan out a canary-verified workflow across N iPhones.
   * Refuses unless `canaryId` passed for the exact same workflow + policy + recipe file hashes.
   * Deduplicates targets by UDID and rejects explicit empty `devices: []`.
   */
  rollout({ canaryId, workflow, devices = null, tag = null, skipCanaryDevice = false } = {}) {
    if (!canaryId || !this.canaries.has(canaryId)) {
      throw Object.assign(
        new Error('rollout requires a valid passed `canaryId` — verify on 1 iPhone first'),
        { status: 400, code: 'canary_required' },
      );
    }
    const canary = this.canaries.get(canaryId);
    const policy = this._workflowPolicy();
    const normalized = normalizeWorkflow(workflow, policy);
    const hash = computeWorkflowHash(normalized, { recipesDir: this._recipesDir(), policy });
    if (canary.workflowHash !== hash) {
      throw Object.assign(
        new Error('workflow, execution policy, or recipe file changed since canary passed — re-run canary on 1 iPhone before rollout'),
        { status: 409, code: 'canary_hash_mismatch' },
      );
    }

    let rawTargets = [];
    if (devices !== null && devices !== undefined) {
      if (!Array.isArray(devices) || devices.length === 0) {
        throw Object.assign(new Error('`devices` must be a non-empty array of device aliases/UDIDs (or omitted)'), {
          status: 400,
          code: 'invalid_request',
        });
      }
      for (const ref of devices) {
        const d = this.resolveDevice(ref);
        if (!d) {
          throw Object.assign(new Error(`Unknown rollout target device: ${ref}`), {
            status: 404,
            code: 'device_not_found',
          });
        }
        rawTargets.push(d);
      }
    } else {
      rawTargets = Array.from(this.devices.values()).filter((d) => {
        if (!d.ready) return false;
        if (tag && !(d.tags || []).includes(tag)) return false;
        if (this.pauseController.status(d.udid).paused) return false;
        return true;
      });
    }

    // Deduplicate targets by canonical lowercase UDID
    const seen = new Set();
    let targets = [];
    for (const d of rawTargets) {
      const k = this._key(d.udid);
      if (seen.has(k)) continue;
      seen.add(k);
      targets.push(d);
    }

    if (skipCanaryDevice) {
      targets = targets.filter((d) => this._key(d.udid) !== this._key(canary.udid));
    }
    if (targets.length === 0) {
      throw Object.assign(new Error('No eligible target iPhones for rollout'), {
        status: 400,
        code: 'no_rollout_targets',
      });
    }

    const dispatched = targets.map((d) =>
      this.enqueue({
        device: d.udid,
        workflow: normalized,
        metadata: { rollout: true, canaryId },
      }),
    );

    return {
      ok: true,
      canaryId,
      workflowName: normalized.name,
      count: dispatched.length,
      jobs: dispatched.map((j) => ({ jobId: j.jobId, alias: j.alias, udid: j.udid, state: j.state })),
    };
  }

  /**
   * Slide 05: "one change. one run. then the next."
   * Requires exclusive access to an idle, unpaused iPhone.
   * Never auto-resumes on unknown/guarded/auth/manual pause, stops on timeout,
   * and reverts each change after its run so every variation starts from baseline.
   */
  async runExperiment({ device, workflow, changes = [], stopOnFail = true, timeoutMs = 120_000 } = {}) {
    const dev = this.resolveDevice(device);
    if (!dev) {
      throw Object.assign(new Error(`Unknown experiment device: ${device}`), { status: 404, code: 'device_not_found' });
    }
    const key = this._key(dev.udid);
    if (
      this.pauseController.status(dev.udid).paused ||
      this.activeJobs.has(key) ||
      (this.deviceQueues.get(key)?.length || 0) > 0
    ) {
      throw Object.assign(
        new Error('Experiment requires an idle, unpaused iPhone with an empty queue'),
        { status: 409, code: 'device_busy_or_paused' },
      );
    }

    const baseNormalized = normalizeWorkflow({ ...workflow, pauseOnError: false }, this._workflowPolicy());
    const runs = [];

    const executeOne = async (runIndex, label, wf) => {
      const started = Date.now();
      const job = this.enqueue({ device: dev.udid, workflow: wf, metadata: { experimentRun: runIndex, label } });
      const finalJob = await this.waitForJob(job.jobId, { timeoutMs });

      // Never proceed if the job is still running (timeout) or hit an unsafe pause condition!
      const timedOut = finalJob.state === 'running' || finalJob.state === 'queued';
      const unsafePause = finalJob.state === 'paused_stuck';
      return {
        run: runIndex,
        label,
        ok: finalJob.state === 'done',
        state: timedOut ? 'timeout' : finalJob.state,
        jobId: finalJob.jobId,
        error: timedOut
          ? { code: 'experiment_timeout', message: `Experiment run exceeded ${timeoutMs}ms` }
          : finalJob.error || null,
        elapsedMs: Date.now() - started,
        mustStop: timedOut || unsafePause,
      };
    };

    const baseline = await executeOne(1, 'nothing changed (baseline)', baseNormalized);
    runs.push({ ...baseline, mustStop: undefined });
    if (!baseline.ok) {
      return { ok: false, failedAt: baseline.label, stoppedForSafety: baseline.mustStop, runs };
    }

    for (let idx = 0; idx < changes.length; idx += 1) {
      const ch = changes[idx];
      const label = ch.label || `change-${idx + 1}`;
      if (typeof ch.apply === 'function') {
        await ch.apply({ udid: dev.udid, alias: dev.alias });
      }
      const patchedWorkflow = {
        ...baseNormalized,
        steps: baseNormalized.steps.map((s) =>
          ch.patchArgs ? { ...s, args: { ...s.args, ...ch.patchArgs } } : s,
        ),
      };
      const result = await executeOne(idx + 2, label, patchedWorkflow);
      runs.push({ ...result, mustStop: undefined });

      // Always restore baseline state between variations unless explicitly kept
      if (typeof ch.revert === 'function' && !ch.keepChange) {
        await ch.revert({ udid: dev.udid, alias: dev.alias });
      }
      if (result.mustStop) {
        return { ok: false, failedAt: label, stoppedForSafety: true, runs };
      }
      if (!result.ok && stopOnFail) {
        return { ok: false, failedAt: label, stoppedForSafety: false, runs };
      }
    }

    return { ok: runs.every((r) => r.ok), failedAt: null, stoppedForSafety: false, runs };
  }
}
