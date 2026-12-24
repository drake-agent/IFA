import { spawn } from 'node:child_process';
import { setTimeout as delay } from 'node:timers/promises';
import { childEnv, env } from './settings.mjs';

/**
 * Words that indicate a money/purchase/send mutation in free-form `/ask` instructions.
 * Matches PhoneUse's read-only guard for open-ended `/ask` calls.
 */
const DISALLOWED_ASK_RE =
  /(구매|결제|주문\s*해|주문\s*하|송금|이체|보내|전송|답장|메시지\s*(?:써|남겨|보내|전달)|충전|출금|환전|매수|매도|선물\s*해|구독\s*해|buy\b|purchase\b|checkout\b|place\s+order|pay\b|transfer\b|wire\s+money|send\b|reply\b|respond\s+to|text\s+|dm\b|message\s+to)/i;

const ALLOWED_SCHEMA_KEYWORDS = new Set([
  'type',
  'properties',
  'required',
  'items',
  'enum',
  'const',
  'minimum',
  'maximum',
  'minLength',
  'maxLength',
  'minItems',
  'maxItems',
  'additionalProperties',
  'description',
]);

const ALLOWED_TYPES = new Set(['null', 'boolean', 'number', 'integer', 'string', 'array', 'object']);
const FORBIDDEN_PROP_NAMES = new Set(['__proto__', 'constructor', 'prototype']);

function deepEqual(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) {
    return a.length === b.length && a.every((v, i) => deepEqual(v, b[i]));
  }
  if (typeof a === 'object') {
    const ka = Object.keys(a);
    const kb = Object.keys(b);
    return ka.length === kb.length && ka.every((k) => Object.prototype.hasOwnProperty.call(b, k) && deepEqual(a[k], b[k]));
  }
  return false;
}

export function checkReadOnlyInstruction(instruction) {
  if (typeof instruction !== 'string' || !instruction.trim()) {
    return { ok: false, code: 'invalid_request', message: '`instruction` must be a non-empty string' };
  }
  if (instruction.length > 2000) {
    return { ok: false, code: 'invalid_request', message: '`instruction` exceeds 2000 characters' };
  }
  const m = instruction.match(DISALLOWED_ASK_RE);
  if (m) {
    return {
      ok: false,
      needsUserControl: true,
      code: 'needs_user_control',
      message: `Read-only /ask refused instruction containing "${m[0]}". Use the 2-step confirmation flow for KakaoTalk send, or act on the phone yourself for payments.`,
    };
  }
  return { ok: true };
}

/**
 * Validate a PhoneUse-style `answerShape` JSON Schema object.
 */
export function validateAnswerShapeSchema(schema, depth = 0, keyCounter = { count: 0 }) {
  if (depth > 6) return 'answerShape exceeds max depth of 6';
  if (!schema || typeof schema !== 'object' || Array.isArray(schema)) {
    return 'answerShape must be a JSON Schema object';
  }
  if (depth === 0 && JSON.stringify(schema).length > 4096) {
    return 'answerShape exceeds 4096 bytes';
  }
  for (const key of Object.keys(schema)) {
    keyCounter.count += 1;
    if (keyCounter.count > 200) return 'answerShape exceeds 200 keys';
    if (!ALLOWED_SCHEMA_KEYWORDS.has(key)) {
      return `answerShape contains unsupported keyword "${key}"`;
    }
  }
  if (schema.type !== undefined) {
    const types = Array.isArray(schema.type) ? schema.type : [schema.type];
    if (types.length === 0 || !types.every((t) => typeof t === 'string' && ALLOWED_TYPES.has(t))) {
      return 'answerShape.type must be a valid JSON Schema type name (or array of them)';
    }
  }
  if (schema.enum !== undefined) {
    if (!Array.isArray(schema.enum) || schema.enum.length === 0) {
      return 'answerShape.enum must be a non-empty array';
    }
  }
  if (schema.additionalProperties !== undefined && typeof schema.additionalProperties !== 'boolean') {
    return 'answerShape.additionalProperties must be a boolean';
  }
  if (schema.properties !== undefined) {
    if (!schema.properties || typeof schema.properties !== 'object' || Array.isArray(schema.properties)) {
      return 'answerShape.properties must be an object';
    }
    for (const [prop, sub] of Object.entries(schema.properties)) {
      if (FORBIDDEN_PROP_NAMES.has(prop)) {
        return `answerShape property "${prop}" is forbidden`;
      }
      const err = validateAnswerShapeSchema(sub, depth + 1, keyCounter);
      if (err) return err;
    }
  }
  if (schema.required !== undefined) {
    if (!Array.isArray(schema.required) || !schema.required.every((r) => typeof r === 'string')) {
      return 'answerShape.required must be an array of strings';
    }
    if (schema.properties) {
      for (const req of schema.required) {
        if (!(req in schema.properties)) {
          return `answerShape required property "${req}" is not listed in properties`;
        }
      }
    }
  }
  if (schema.items !== undefined) {
    const err = validateAnswerShapeSchema(schema.items, depth + 1, keyCounter);
    if (err) return err;
  }
  return null;
}

/**
 * Validate a JSON value against a validated `answerShape` schema.
 */
export function validateAnswerAgainstShape(value, schema, path = '$') {
  if (!schema) return null;
  if (schema.const !== undefined && !deepEqual(value, schema.const)) {
    return `${path} must equal ${JSON.stringify(schema.const)}`;
  }
  if (schema.enum !== undefined && !schema.enum.some((opt) => deepEqual(opt, value))) {
    return `${path} must be one of ${JSON.stringify(schema.enum)}`;
  }
  if (schema.type) {
    const types = Array.isArray(schema.type) ? schema.type : [schema.type];
    const ok = types.some((t) => {
      if (t === 'null') return value === null;
      if (t === 'array') return Array.isArray(value);
      if (t === 'object') return value !== null && typeof value === 'object' && !Array.isArray(value);
      if (t === 'integer') return typeof value === 'number' && Number.isInteger(value);
      return typeof value === t;
    });
    if (!ok) return `${path} expected type ${types.join('|')}`;
  }
  if (typeof value === 'string') {
    if (schema.minLength !== undefined && value.length < schema.minLength) return `${path} shorter than minLength`;
    if (schema.maxLength !== undefined && value.length > schema.maxLength) return `${path} longer than maxLength`;
  }
  if (typeof value === 'number') {
    if (schema.minimum !== undefined && value < schema.minimum) return `${path} below minimum`;
    if (schema.maximum !== undefined && value > schema.maximum) return `${path} above maximum`;
  }
  if (Array.isArray(value)) {
    if (schema.minItems !== undefined && value.length < schema.minItems) return `${path} fewer than minItems`;
    if (schema.maxItems !== undefined && value.length > schema.maxItems) return `${path} more than maxItems`;
    if (schema.items) {
      for (let i = 0; i < value.length; i += 1) {
        const err = validateAnswerAgainstShape(value[i], schema.items, `${path}[${i}]`);
        if (err) return err;
      }
    }
  }
  if (value && typeof value === 'object' && !Array.isArray(value)) {
    const props = schema.properties || {};
    if (schema.required) {
      for (const req of schema.required) {
        if (!(req in value)) return `${path}.${req} is required`;
      }
    }
    for (const [k, v] of Object.entries(value)) {
      if (Object.prototype.hasOwnProperty.call(props, k)) {
        const err = validateAnswerAgainstShape(v, props[k], `${path}.${k}`);
        if (err) return err;
      } else if (schema.additionalProperties === false) {
        return `${path}.${k} is not allowed`;
      }
    }
  }
  return null;
}

// A shell can exit before its pipeline. Wait for the process group, including
// workers that close their pipes or ignore SIGTERM, before releasing the phone.
async function stopProcessGroup(pid) {
  if (!pid) return;
  try {
    for (const signal of ['SIGTERM', 'SIGKILL']) {
      process.kill(-pid, signal);
      for (let i = 0; i < 10; i++) {
        await delay(10);
        process.kill(-pid, 0);
      }
    }
  } catch (err) {
    if (err.code !== 'ESRCH') throw err;
  }
}

/**
 * Default pluggable AI fallback adapter.
 * If `APP_API_AI_FALLBACK_CMD` is set (e.g. a local script/agent runner using `ifa mcp`),
 * passes the fallback request JSON on stdin and expects a JSON response `{ ok, answer, error }` on stdout.
 * Enforces a hard timeout and output buffer limit so a hung/noisy child cannot deadlock a phone queue.
 */
export function createCommandFallback(
  cmd = env('APP_API_AI_FALLBACK_CMD'),
  { timeoutMs = 120_000, maxOutputBytes = 256 * 1024 } = {},
) {
  if (!cmd) return null;
  return async function runAiFallback(payload) {
    return new Promise((resolve) => {
      const posix = process.platform !== 'win32';
      const child = spawn(cmd, { shell: true, detached: posix, stdio: ['pipe', 'pipe', 'pipe'], env: childEnv() });
      let out = '';
      let err = '';
      let settled = false;

      const timer = setTimeout(async () => {
        if (settled) return;
        settled = true;
        const error = { code: 'ai_fallback_timeout', message: `AI fallback exceeded ${timeoutMs}ms` };
        if (posix) {
          try {
            await stopProcessGroup(child.pid);
          } catch (err) {
            error.message += ` (process group cleanup failed: ${err.code})`;
          }
        } else {
          child.kill('SIGTERM');
          setTimeout(() => child.kill('SIGKILL'), 2000).unref();
        }
        resolve({ ok: false, outcome: payload.readOnly === true ? 'not_sent' : 'unknown', error });
      }, timeoutMs);

      child.stdout.on('data', (c) => {
        if (out.length < maxOutputBytes) {
          out += c.toString('utf8').slice(0, maxOutputBytes - out.length);
        }
      });
      child.stderr.on('data', (c) => {
        if (err.length < maxOutputBytes) {
          err += c.toString('utf8').slice(0, maxOutputBytes - err.length);
        }
      });
      child.on('error', (e) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        resolve({ ok: false, error: { code: 'ai_fallback_failed', message: e.message } });
      });
      child.on('close', (code) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (code !== 0) {
          resolve({
            ok: false,
            error: { code: 'ai_fallback_failed', message: err.trim() || `fallback exited with ${code}` },
          });
          return;
        }
        try {
          resolve(JSON.parse(out.trim()));
        } catch {
          resolve({ ok: false, error: { code: 'ai_fallback_invalid_json', message: out.trim() || 'empty fallback output' } });
        }
      });
      // A child can exit before draining stdin. Its close event reports the command result.
      child.stdin.on('error', () => {});
      child.stdin.end(JSON.stringify(payload));
    });
  };
}
