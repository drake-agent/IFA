import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
export const RECIPES_DIR = resolve(__dirname, '..', 'recipes');

const UDID_RE = /^[A-Za-z0-9-]{1,128}$/;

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

/**
 * Low-level runner that invokes the `ifa` CLI binary without a shell.
 * Exit codes from IFA:
 *   0 = ok
 *   1 = failed, nothing reached the phone (safe to retry)
 *   2 = outcome unknown (input may have reached the phone; inspect before retrying)
 */
export function createIfaRunner(options = {}) {
  const bin = options.bin || process.env.IFA_BIN || 'ifa';
  const recipesDir = options.recipesDir || RECIPES_DIR;
  // Exceeds IFA's default 300s script timeout so the daemon terminates the script cleanly first.
  const defaultTimeoutMs = options.timeoutMs || 320_000;
  const maxBufferBytes = options.maxBufferBytes || 2 * 1024 * 1024;

  function execIfa(argv, { timeoutMs = defaultTimeoutMs, env = process.env } = {}) {
    return new Promise((resolvePromise) => {
      const child = spawn(bin, argv, {
        stdio: ['ignore', 'pipe', 'pipe'],
        env,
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

      child.on('close', (code) => {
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
        if (!parsed) {
          parsed = {
            ok: false,
            outcome: code === 2 ? 'unknown' : 'not_sent',
            error: {
              code: 'invalid_ifa_output',
              message: stderr.trim() || trimmed || `ifa exited with code ${code}`,
            },
          };
        }
        resolvePromise({ exitCode: code ?? 1, parsed, stdout, stderr });
      });
    });
  }

  return {
    bin,
    recipesDir,

    async listDevices() {
      const res = await execIfa(['devices']);
      return res.parsed;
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
      const safeUdid = validateUdid(udid);
      const scriptPath = resolve(recipesDir, `${recipeName}.js`);
      const argv = [];
      if (safeUdid) argv.push('--udid', safeUdid);

      if (existsSync(scriptPath)) {
        argv.push('script', scriptPath);
      } else {
        argv.push('run', recipeName);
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
  };
}
