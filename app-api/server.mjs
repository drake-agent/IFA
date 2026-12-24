#!/usr/bin/env node
import { createAppApiServer } from './lib/http.mjs';
import { env, takeServerTokens } from './lib/settings.mjs';

const host = env('APP_API_HOST');
const port = Number(env('APP_API_PORT'));
// Before any child starts: the ifa runner and the AI fallback agent must see neither token.
const { apiToken, confirmToken } = takeServerTokens();

const missing = [!apiToken && 'APP_API_TOKEN', !confirmToken && 'APP_API_CONFIRM_TOKEN'].filter(Boolean);
if (missing.length || apiToken === confirmToken) {
  console.error(
    JSON.stringify({
      ok: false,
      error: {
        code: 'auth_not_configured',
        message: missing.length
          ? `Refusing to start: set ${missing.join(' and ')} (non-empty).`
          : 'Refusing to start: APP_API_TOKEN and APP_API_CONFIRM_TOKEN must differ.',
      },
    }),
  );
  process.exit(1);
}

const { server, drainAndClose } = createAppApiServer({
  apiToken,
  confirmToken,
  host,
  fleetOptions: { enforceProcessLock: true },
});

server.listen(port, host, () => {
  console.log(
    JSON.stringify({
      ok: true,
      service: 'ifa-app-api',
      url: `http://${host}:${port}`,
      apps: ['coupang', 'toss', 'kakao'],
      aiFallback: Boolean(env('APP_API_AI_FALLBACK_CMD')),
    }),
  );
});

let shuttingDown = false;
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => {
    if (shuttingDown) return;
    shuttingDown = true;
    server.close(async () => {
      try {
        await drainAndClose();
      } catch {
        // best-effort drain before exit
      }
      process.exit(0);
    });
    server.closeIdleConnections?.();
  });
}
