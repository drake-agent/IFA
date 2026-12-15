import { homedir, tmpdir } from 'node:os';
import { join } from 'node:path';

/**
 * The one app-api module that touches `process.env`, and the home of the wait and timeout limits every
 * surface shares. Values are read when asked for, not at import, so a caller sees the environment as it
 * is at that moment. app-api/README.md lists the same variables; app-api/test/structure.test.mjs keeps
 * the two in step.
 */

/**
 * Every environment variable app-api reads: its default (null = unset) and what it changes. The Python
 * sidecar and install-recipes.sh read theirs from the environment they inherit; they are listed here too.
 */
export const ENV = Object.freeze({
  APP_API_TOKEN: { default: null, about: 'Bearer token every HTTP request needs; fleet-cli sends it to --server' },
  APP_API_CONFIRM_TOKEN: { default: null, about: 'X-Confirm-Token a human sends to /confirm' },
  APP_API_HOST: { default: '127.0.0.1', about: 'address server.mjs listens on and accepts as Host' },
  APP_API_PORT: { default: '8787', about: 'port server.mjs listens on' },
  APP_API_SERVER: { default: null, about: 'running server fleet-cli talks to instead of driving phones itself' },
  APP_API_AI_FALLBACK_CMD: { default: null, about: 'shell command run when a recipe fails or for /ask' },
  IFA_BIN: { default: 'ifa', about: 'path of the ifa binary' },
  IFA_FLEET_STATE_DIR: {
    default: join(homedir(), '.local', 'state', 'ifa', 'fleet'),
    about: 'folder for fleet jobs and per-phone logs',
  },
  IFA_FLEET_ALLOW_INLINE_CODE: { default: null, about: '1 lets fleet jobs carry inline script code' },
  IFA_FLEET_GATEWAY_HOSTS: { default: null, about: 'comma list of hosts fleet gateway URLs may point to' },
  IFA_SOM_VISION_CMD: { default: null, about: 'shell command that replaces the built-in OCR and icon pass' },
  IFA_APPLE_VISION_TIMEOUT_MS: { default: '2500', about: 'Apple Vision OCR timeout before the next backend' },
  IFA_DISABLE_APPLE_VISION: { default: null, about: '1 skips Apple Vision OCR' },
  IFA_PADDLE_OCR_LANG: { default: 'korean', about: 'PaddleOCR language the vision sidecar asks for' },
  TESSERACT_BIN: { default: null, about: 'tesseract binary the vision sidecar runs; unset finds it on PATH' },
  IFA_CONFIG_DIR: {
    default: join(homedir(), '.config', 'ifa'),
    about: 'ifa config folder; install-recipes.sh copies the recipes into its scripts folder',
  },
  PYTHON_BIN: { default: 'python3', about: 'Python for the SoM renderer and vision sidecar' },
  XDG_CACHE_HOME: {
    default: join(homedir() || tmpdir(), '.cache'),
    about: 'cache root; the built Apple Vision helper goes in ifa-som under it',
  },
});

const MINUTE_MS = 60 * 1000;

/** Wait and timeout limits in milliseconds. */
export const LIMITS = Object.freeze({
  /** Longest a call waits for its phone queue, a fleet job, or a Face ID unlock. */
  maxWaitMs: 120_000,
  /** Wait for the phone queue or an unlock when the caller names none. */
  defaultWaitMs: 30_000,
  /** A Kakao send confirmation lives at least this long ... */
  confirmTtlMinMs: 15_000,
  /** ... and at most this long. */
  confirmTtlMaxMs: 30 * MINUTE_MS,
  /** Canary run timeout when the caller names none. */
  canaryTimeoutMs: 120_000,
  /** Timeout of each experiment run when the caller names none. */
  experimentTimeoutMs: 120_000,
});

/** The value of `name`, or `fallback` (its ENV default unless given) when unset or empty. */
export function env(name, fallback = ENV[name]?.default) {
  if (!Object.hasOwn(ENV, name)) throw new Error(`${name} is not in settings ENV`);
  return process.env[name] || fallback;
}

/**
 * Read both server tokens once and remove them from the process environment, so no child started
 * afterwards (the ifa runner, the AI fallback) inherits either.
 */
export function takeServerTokens() {
  const tokens = { apiToken: env('APP_API_TOKEN', ''), confirmToken: env('APP_API_CONFIRM_TOKEN', '') };
  delete process.env.APP_API_TOKEN;
  delete process.env.APP_API_CONFIRM_TOKEN;
  return tokens;
}

/** The environment a child process gets: this process's own, after takeServerTokens in the server. */
export function childEnv() {
  return process.env;
}
