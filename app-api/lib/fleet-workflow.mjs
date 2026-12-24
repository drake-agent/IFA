import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { resolve, sep } from 'node:path';
import { RECIPES_DIR, validateRecipeName } from './ifa-runner.mjs';

/**
 * Recipes that MUST NEVER run through Fleet directly because they bypass
 * human confirmation stores (e.g. KakaoTalk 2-step X-Confirm-Token flow).
 */
export const BLOCKED_FLEET_RECIPES = new Set(['kakao-send-confirm']);

export const ALLOWED_SOM_ACTIONS = new Set(['observe', 'tap', 'type', 'scroll']);

function canonicalStringify(value) {
  if (value === null || typeof value !== 'object') return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(canonicalStringify).join(',')}]`;
  const keys = Object.keys(value).sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalStringify(value[k])}`).join(',')}}`;
}

export function isAuthOrLockScreen(reading) {
  const elements = reading?.elements || [];
  const text = elements
    .map((e) => `${e?.label || ''} ${e?.value || ''} ${e?.title || ''}`)
    .join(' ');
  return /(Face ID|Touch ID|암호 입력|Enter Passcode|Passcode|인증번호|본인인증|CAPTCHA|보안문자)/i.test(text);
}

export function fingerprintReading(reading) {
  const apps = (reading?.apps || []).map((a) => a?.bundle_id || a?.name || '').join(',');
  const elems = (reading?.elements || [])
    .slice(0, 40)
    .map((e) => `${e?.role || ''}:${e?.label || ''}:${e?.value || ''}`)
    .join('|');
  return createHash('sha1').update(`${apps}#${elems}`).digest('hex').slice(0, 12);
}

export function validateGatewayUrl(rawUrl, allowedHosts = null) {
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

export function assertRecipeAllowed(
  recipeName,
  { allowedRecipes = null, blockedRecipes = BLOCKED_FLEET_RECIPES, forVerify = false } = {},
) {
  const safe = validateRecipeName(recipeName);
  if (blockedRecipes.has(safe) || /confirm/i.test(safe)) {
    throw Object.assign(
      new Error(`Recipe "${safe}" is blocked in Fleet — use the dedicated 2-step confirmation endpoint instead`),
      { status: 403, code: 'recipe_blocked_in_fleet' },
    );
  }
  if (forVerify && /(send|post|publish|confirm|buy|pay|transfer)/i.test(safe)) {
    throw Object.assign(new Error(`Verify step recipe "${safe}" must be read-only`), {
      status: 403,
      code: 'verify_recipe_must_be_readonly',
    });
  }
  if (allowedRecipes && !allowedRecipes.has(safe)) {
    throw Object.assign(new Error(`Recipe "${safe}" is not in the server's Fleet recipe allowlist`), {
      status: 403,
      code: 'recipe_not_allowed',
    });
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
  const name =
    typeof input.name === 'string' && input.name.trim()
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
        // Validate before CLI string conversion, recovery or a stuck-job screenshot can run.
        if (s.recipe === 'kakao-send-cancel' && args.clearInput !== false && args.clearInput !== 'false') {
          const expected = args.expectedMessage ?? args.message;
          if (![args.room, expected].every((v) => typeof v === 'string' && v.trim())) {
            throw Object.assign(new Error('Draft cleanup requires a room and expected message'), {
              status: 400, code: 'invalid_request',
            });
          }
        }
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
        throw Object.assign(
          new Error('Verify steps cannot run arbitrary inline `code`; use expectText/expectApp or a read-only recipe'),
          { status: 403, code: 'verify_inline_code_disallowed' },
        );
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
          new Error(
            `verify step "${id}" must specify at least one condition (expectText, expectApp, or read-only recipe)`,
          ),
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
    throw Object.assign(new Error('workflow requires at least one `verify` step (requireVerify=true)'), {
      status: 400,
      code: 'verify_step_required',
    });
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
