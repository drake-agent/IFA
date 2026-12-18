import { createHash, timingSafeEqual } from 'node:crypto';
import { isIPv6 } from 'node:net';

/**
 * Request auth for the App API HTTP server: the Bearer token on every request (401), the Host and Origin
 * allowlist from the bind host and this machine's interfaces (403), and the separate X-Confirm-Token
 * human-approval secret for KakaoTalk confirms (403). Tokens and the bind host come in explicitly; this
 * module never reads the environment. `port()` gives the listening port at request time.
 */
export function createRequestAuth({ apiToken, confirmToken, host, networkInterfaces, port, sendJson }) {
  const bindHost = String(host).toLowerCase();
  const bareBind = bindHost.replace(/^\[(.*)\]$/, '$1');
  // Any spelling of the all-zero address (0.0.0.0, ::, 0:0:0:0:0:0:0:0, [::]) is a wildcard bind.
  const wildcardBind = bareBind === '0.0.0.0' || (isIPv6(bareBind) && /^[0:]+$/.test(bareBind));

  // Constant-time; an unset expected token or a non-string credential never matches.
  function tokenMatches(given, expected) {
    if (typeof expected !== 'string' || !expected || typeof given !== 'string') return false;
    const digest = (v) => createHash('sha256').update(v, 'utf8').digest();
    return timingSafeEqual(digest(given), digest(expected));
  }

  // Canonical `host[:port]` (lowercase, compressed IPv6, default port dropped), or null for anything
  // that is not a bare authority.
  function normalizeHost(value) {
    if (typeof value !== 'string' || !value || /[\s/?#@\\]/.test(value)) return null;
    try {
      return new URL(`http://${value}`).host;
    } catch {
      return null;
    }
  }

  const bracketV6 = (h) => (h.includes(':') && !h.startsWith('[') ? `[${h}]` : h);

  // Addresses this machine's interfaces own right now; an unreadable list yields none (fail closed).
  function interfaceAddresses() {
    try {
      return Object.values(networkInterfaces() || {})
        .flat()
        .map((i) => (i && typeof i.address === 'string' ? i.address.split('%')[0] : ''))
        .filter(Boolean);
    } catch {
      return [];
    }
  }

  // A wildcard bind admits the machine's own interface addresses, never the wildcard literal itself.
  function allowedHosts() {
    const p = port();
    const names = ['127.0.0.1', 'localhost', '[::1]'];
    if (wildcardBind) names.push(...interfaceAddresses().map(bracketV6));
    else if (bindHost) names.push(bracketV6(bindHost));
    const allowed = new Set(names.map((n) => normalizeHost(`${n}:${p}`)).filter(Boolean));
    allowed.delete(normalizeHost(`0.0.0.0:${p}`));
    allowed.delete(normalizeHost(`[::]:${p}`));
    return allowed;
  }

  // Bearer on every request (401), then Host and Origin allowlist (403).
  function checkAuth(req, res) {
    const header = req.headers.authorization;
    const given = typeof header === 'string' && header.startsWith('Bearer ') ? header.slice(7) : null;
    if (!tokenMatches(given, apiToken)) {
      sendJson(res, 401, {
        error: { code: 'unauthorized', message: 'Missing or invalid Bearer token' },
      });
      return false;
    }
    const allowed = allowedHosts();
    const origin = req.headers.origin;
    const originOk =
      origin === undefined ||
      (typeof origin === 'string' && origin.toLowerCase().startsWith('http://') && allowed.has(normalizeHost(origin.slice(7))));
    if (!allowed.has(normalizeHost(req.headers.host)) || !originOk) {
      sendJson(res, 403, {
        error: { code: 'forbidden_origin', message: 'Host or Origin is not an allowed local address of this server' },
      });
      return false;
    }
    return true;
  }

  function checkConfirmAuth(req, res) {
    if (tokenMatches(req.headers['x-confirm-token'], confirmToken)) return true;
    sendJson(res, 403, {
      error: {
        code: 'confirm_token_required',
        message: 'Confirming a KakaoTalk send requires the separate X-Confirm-Token human approval secret.',
      },
    });
    return false;
  }

  return { checkAuth, checkConfirmAuth };
}
