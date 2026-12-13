#!/usr/bin/env node
import { createAppApiServer } from './lib/http.mjs';

const host = process.env.APP_API_HOST || '127.0.0.1';
const port = Number(process.env.APP_API_PORT || 8787);
const apiToken = process.env.APP_API_TOKEN || '';
const confirmToken = process.env.APP_API_CONFIRM_TOKEN || '';
// The ifa runner and the AI fallback agent inherit process.env; neither may see either token.
delete process.env.APP_API_TOKEN;
delete process.env.APP_API_CONFIRM_TOKEN;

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

const { server } = createAppApiServer({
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
      aiFallback: Boolean(process.env.APP_API_AI_FALLBACK_CMD),
    }),
  );
});

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => {
    server.close(() => process.exit(0));
  });
}
