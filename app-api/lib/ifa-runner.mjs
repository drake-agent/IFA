import { spawn } from 'node:child_process';
import { existsSync, writeFileSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { randomUUID } from 'node:crypto';
import { resolve, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { childEnv, env } from './settings.mjs';

const __dirname = dirname(fileURLToPath(import.meta.url));
export const RECIPES_DIR = resolve(__dirname, '..', 'recipes');

const UDID_RE = /^[A-Za-z0-9-]{1,128}$/;
const RECIPE_NAME_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;

/**
 * Validate a recipe name strictly: no path separators, dots, or traversal.
 */
export function validateRecipeName(recipeName) {
  if (typeof recipeName !== 'string' || !RECIPE_NAME_RE.test(recipeName)) {
    const err = new Error(
      'Recipe name must be 1..64 ASCII letters, digits, underscores, or hyphens (no paths or extensions)',
    );
    err.status = 400;
    err.code = 'invalid_request';
    throw err;
  }
  return recipeName;
}

// Missing identity represents any phone, never a particular registered device.
export function phoneKey(udid) {
  return (udid || 'default').toLowerCase();
}

/**
 * Validate a UDID strictly per spec/mcp.md: 1..128 ASCII letters, digits and hyphens.
 * Prevents path traversal when `ifa` constructs `<state>/<udid>.sock|.pid|.log`.
 */
export function validateUdid(udid) {
  if (udid === undefined || udid === null || udid === '') return null;
  if (typeof udid !== 'string' || !UDID_RE.test(udid)) {
    const err = new Error('UDID must contain only 1..128 ASCII letters, digits, and hyphens');
    err.status = 400;
    err.code = 'invalid_request';
    throw err;
  }
  return udid;
}

function unverifiedTyping(part) {
  const warning = part?.warning?.code ?? part?.warning;
  if (warning === 'value_unchanged' || warning === 'value_change_unknown') return part.value == null;
  // A verify recipe can also return { verified: false } without attempting input.
  return (part?.verified === false && part.value == null && (part.sent === true || 'value' in part)) ||
    warning === 'value_unreadable' || warning === 'clear_not_observed' || warning === 'value_empty';
}

// Normalize runner, script and adapter results before trusting a success flag.
// An explicit unknown always wins, including over a successful outer script.
export function outcomeOf(result) {
  if (result?.exitCode === 2 || result?.state === 'unknown' || result?.confirmation?.state === 'unknown') return 'unknown';
  for (const part of [result, result?.outputs, result?.answer, result?.output, result?.failed_call]) {
    if (part?.outcome === 'unknown' || part?.error?.outcome === 'unknown' ||
        part?.outcomeUnknown === true || part?.error?.outcomeUnknown === true || unverifiedTyping(part)) return 'unknown';
  }
  return result?.outcome ?? result?.error?.outcome;
}

export function runnerSucceeded(result) {
  return result?.ok === true && outcomeOf(result) !== 'unknown';
}

export function runnerError(result, code, message) {
  const error = result?.error;
  return {
    ...error,
    code: result?.reason?.code || error?.code || code,
    message: error?.message || result?.reason?.message || message,
    outcome: outcomeOf(result),
    ...(result?.reason ? { reason: result.reason } : {}),
    ...(result?.screen_summary ? { screenSummary: result.screen_summary } : {}),
    ...(result?.inputs_sent != null ? { inputs_sent: result.inputs_sent } : {}),
    ...(result?.clipboard_restored !== undefined ? { clipboard_restored: result.clipboard_restored } : {}),
  };
}

export function recipeCall(result) {
  const answer = result.outputs;
  if (runnerSucceeded(result)) return { state: 'succeeded', path: 'recipe', answer: answer ?? {} };
  const error = runnerError(result, 'recipe_failed', 'Recipe failed');
  const skipped = answer?.skippedReason && error.outcome === 'not_sent';
  const state = skipped
    ? 'skipped'
    : ['guarded_action', 'paused_for_human'].includes(error.code)
      ? 'needs_user_control'
      : 'failed';
  return { state, path: 'recipe', answer, error };
}

export function mayHaveSentInput(result) {
  if (result?.daemon_paused === true || result?.error?.daemon_paused === true) return true;
  const call = result.failed_call;
  // An unknown call stops the script, so every earlier call already settled.
  if (call) {
    if (call.outcome === 'unknown') return true;
    return call.outcome !== 'not_sent' &&
      ['type', 'key', 'tap', 'button', 'swipe', 'pinch', 'scroll', 'read_list'].includes(call.cmd);
  }
  // Every recipe launches first, and IFA counts launch itself as one input.
  if (result.inputs_sent != null) return result.inputs_sent > 1;
  // An adapter can report only script_failed when the target was never found before input.
  return result.exitCode === 2 || result.error?.code !== 'script_failed';
}

// A completed QuickJS script can still lack evidence of the requested action.
export async function runCheckedRecipe(runner, recipe, args, options) {
  const out = await runner.runRecipe(recipe, args, options);
  const answer = out.outputs;
  const unverified = () => {
    const error = out.error || answer?.error || { code: 'recipe_unverified', message: 'Check the phone before retrying.' };
    return { ...out, ok: false, exitCode: 2, outcome: 'unknown', error };
  };
  if (outcomeOf(out) === 'unknown') return unverified();
  if (!out.ok || !['kakao-send-prepare', 'kakao-send-confirm', 'kakao-send-cancel'].includes(recipe)) return out;
  if (out.error || answer?.error) return unverified();

  if (recipe === 'kakao-send-prepare') {
    const matches = args.stage !== 'draft' || answer?.typedValue === args.message;
    return answer?.prepared === true && matches ? out : unverified();
  }
  if (recipe === 'kakao-send-confirm') return answer?.sent === true ? out : unverified();
  if (args.clearInput === false || args.clearInput === 'false') return out;
  if (answer?.skippedReason) {
    const error = { code: answer.skippedReason, message: 'Draft cleanup skipped' };
    return { ...out, ok: false, exitCode: 1, outcome: 'not_sent', error };
  }
  return answer?.cleared === true ? out : unverified();
}

/**
 * Low-level runner that invokes the `ifa` CLI binary without a shell.
 * Exit codes from IFA:
 *   0 = ok
 *   1 = failed, nothing reached the phone (safe to retry)
 *   2 = outcome unknown (input may have reached the phone; inspect before retrying)
 */
export function createIfaRunner(options = {}) {
  const bin = options.bin || env('IFA_BIN');
  const recipesDir = options.recipesDir || RECIPES_DIR;
  const stateDir = options.stateDir || null;
  // Exceeds IFA's default 300s script timeout so the daemon terminates the script cleanly first.
  const defaultTimeoutMs = options.timeoutMs || 320_000;
  const maxBufferBytes = options.maxBufferBytes || 2 * 1024 * 1024;

  function execIfa(argv, { timeoutMs = defaultTimeoutMs, env = childEnv() } = {}) {
    const spawnEnv = stateDir ? { ...env, IFA_FLEET_STATE_DIR: stateDir } : env;
    return new Promise((resolvePromise) => {
      const child = spawn(bin, argv, {
        stdio: ['ignore', 'pipe', 'pipe'],
        env: spawnEnv,
      });

      let stdout = '';
      let stderr = '';
      let settled = false;

      const timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        child.kill('SIGTERM');
        setTimeout(() => child.kill('SIGKILL'), 2000).unref();
        resolvePromise({
          exitCode: 2,
          parsed: {
            ok: false,
            outcome: 'unknown',
            error: {
              code: 'runner_timeout',
              message: `ifa command exceeded ${timeoutMs}ms`,
              hint: 'Check the phone screen with `ifa read` before retrying.',
            },
          },
          stdout,
          stderr,
        });
      }, timeoutMs);

      child.stdout.on('data', (chunk) => {
        if (stdout.length < maxBufferBytes) {
          stdout += chunk.toString('utf8').slice(0, maxBufferBytes - stdout.length);
        }
      });
      child.stderr.on('data', (chunk) => {
        if (stderr.length < maxBufferBytes) {
          stderr += chunk.toString('utf8').slice(0, maxBufferBytes - stderr.length);
        }
      });

      child.on('error', (err) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolvePromise({
          exitCode: 1,
          parsed: {
            ok: false,
            outcome: 'not_sent',
            error: {
              code: 'ifa_spawn_failed',
              message: `failed to run ${bin}: ${err.message}`,
              hint: 'Install `ifa` on PATH or set IFA_BIN=/path/to/ifa.',
            },
          },
          stdout,
          stderr,
        });
      });

      child.on('close', (code, signal) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        const trimmed = stdout.trim();
        let parsed = null;
        if (trimmed) {
          try {
            parsed = JSON.parse(trimmed);
          } catch {
            const lastLine = trimmed.split('\n').at(-1);
            try {
              parsed = JSON.parse(lastLine);
            } catch {
              parsed = null;
            }
          }
        }
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
          parsed = {
            ok: false,
            error: {
              code: 'invalid_ifa_output',
              message: stderr.trim() || trimmed || (signal ? `ifa received ${signal}` : `ifa exited with code ${code}`),
            },
          };
        }
        // Only a clean failure can rule out input when the client reported no outcome.
        if (outcomeOf(parsed) == null && (code !== 0 || parsed.ok !== true)) {
          parsed.ok = false;
          parsed.outcome = code === 1 && signal == null ? 'not_sent' : 'unknown';
        }
        resolvePromise({ exitCode: code ?? 2, parsed, stdout, stderr });
      });
    });
  }

  return {
    bin,
    recipesDir,

    async listDevices({ ignoreSelected = false } = {}) {
      let env = childEnv();
      if (ignoreSelected) {
        env = { ...childEnv() };
        delete env.IFA_UDID;
        // Point IFA_CONFIG_DIR to a non-existent dir so config.toml's default `udid` does not filter other phones.
        env.IFA_CONFIG_DIR = join(tmpdir(), `ifa-no-config-${process.pid}`);
      }
      const res = await execIfa(['devices'], { env });
      return res.parsed;
    },

    async doctor({ udid, noTouchTest = true, fixWifi = false, timeoutMs = 130_000 } = {}) {
      const safeUdid = validateUdid(udid);
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('doctor');
      if (noTouchTest) argv.push('--no-touch-test');
      if (fixWifi) argv.push('--fix-wifi');
      const res = await execIfa(argv, { timeoutMs });
      return { exitCode: res.exitCode, ...res.parsed };
    },

    async apps({ udid } = {}) {
      const safeUdid = validateUdid(udid);
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('apps');
      const res = await execIfa(argv);
      return { exitCode: res.exitCode, ...res.parsed };
    },

    async readScreen({ udid, full = false } = {}) {
      const safeUdid = validateUdid(udid);
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('read');
      if (full) argv.push('--full');
      const res = await execIfa(argv);
      return res.parsed;
    },

    async screenshot({ udid, outputPath } = {}) {
      const safeUdid = validateUdid(udid);
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('screenshot');
      if (outputPath) argv.push('-o', outputPath);
      const res = await execIfa(argv);
      return { exitCode: res.exitCode, ...res.parsed };
    },

    async tapPoint({ udid, x, y, longMs = null, noWait = false } = {}) {
      const safeUdid = validateUdid(udid);
      if (!Number.isFinite(Number(x)) || !Number.isFinite(Number(y))) {
        throw Object.assign(new Error('tapPoint requires finite numeric x and y'), { status: 400, code: 'invalid_request' });
      }
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('tap', `${Number(x)},${Number(y)}`);
      if (longMs !== null && longMs !== undefined) argv.push('--long', String(Math.round(Number(longMs))));
      if (noWait) argv.push('--no-wait');
      const res = await execIfa(argv);
      return { exitCode: res.exitCode, ...res.parsed };
    },

    async typeText({ udid, text, clear = false, submit = false } = {}) {
      const safeUdid = validateUdid(udid);
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('type', String(text ?? ''));
      if (clear) argv.push('--clear');
      if (submit) argv.push('--submit');
      const res = await execIfa(argv);
      return { exitCode: res.exitCode, ...res.parsed };
    },

    async scroll({ udid, direction = 'down' } = {}) {
      const safeUdid = validateUdid(udid);
      const dir = direction === 'up' ? 'up' : 'down';
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);
      argv.push('scroll', dir);
      const res = await execIfa(argv);
      return { exitCode: res.exitCode, ...res.parsed };
    },

    async runRecipe(recipeName, args = {}, { udid, timeoutMs } = {}) {
      const safeRecipe = validateRecipeName(recipeName);
      const safeUdid = validateUdid(udid);
      const resolvedRecipesDir = resolve(recipesDir);
      const scriptPath = resolve(resolvedRecipesDir, `${safeRecipe}.js`);
      if (!scriptPath.startsWith(`${resolvedRecipesDir}/`) && !scriptPath.startsWith(`${resolvedRecipesDir}\\`)) {
        throw Object.assign(new Error('Recipe path escapes recipes directory'), {
          status: 400,
          code: 'invalid_request',
        });
      }
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);

      if (existsSync(scriptPath)) {
        argv.push('script', scriptPath);
      } else {
        argv.push('run', safeRecipe);
      }

      for (const [key, val] of Object.entries(args)) {
        if (val === undefined || val === null) continue;
        if (key.includes('=') || key.includes('\0')) {
          throw new Error(`Invalid recipe argument key: ${key}`);
        }
        const strVal = typeof val === 'object' ? JSON.stringify(val) : String(val);
        argv.push('--arg', `${key}=${strVal}`);
      }

      const res = await execIfa(argv, { timeoutMs });
      return {
        exitCode: res.exitCode,
        ...res.parsed,
      };
    },

    async runScriptCode(code, args = {}, { udid, timeoutMs } = {}) {
      const safeUdid = validateUdid(udid);
      if (typeof code !== 'string' || !code.trim()) {
        throw Object.assign(new Error('runScriptCode requires non-empty code'), { status: 400, code: 'invalid_request' });
      }
      const tmpPath = join(tmpdir(), `ifa-fleet-script-${randomUUID()}.js`);
      writeFileSync(tmpPath, code, { mode: 0o600 });
      try {
        const argv = [];
        if (safeUdid) argv.push('--udid', safeUdid);
        argv.push('script', tmpPath);
        for (const [key, val] of Object.entries(args || {})) {
          if (val === undefined || val === null) continue;
          if (key.includes('=') || key.includes('\0')) {
            throw new Error(`Invalid script argument key: ${key}`);
          }
          const strVal = typeof val === 'object' ? JSON.stringify(val) : String(val);
          argv.push('--arg', `${key}=${strVal}`);
        }
        const res = await execIfa(argv, { timeoutMs });
        return {
          exitCode: res.exitCode,
          ...res.parsed,
        };
      } finally {
        try {
          unlinkSync(tmpPath);
        } catch {
          // ignore cleanup failure
        }
      }
    },
  };
}
