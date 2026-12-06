#!/usr/bin/env node
import { createAppApiServer } from './lib/http.mjs';

const host = process.env.APP_API_HOST || '127.0.0.1';
const port = Number(process.env.APP_API_PORT || 8787);
const isLoopback = host === '127.0.0.1' || host === '::1' || host === 'localhost';

if (!isLoopback && !process.env.APP_API_TOKEN) {
  console.error(
    JSON.stringify({
      ok: false,
      error: {
        code: 'insecure_bind_refused',
        message: `Refusing to bind to non-loopback host "${host}" without APP_API_TOKEN set.`,
      },
    }),
  );
  process.exit(1);
}

const { server } = createAppApiServer({
  fleetOptions: { enforceProcessLock: true },
});

server.listen(port, host, () => {
  console.log(
    JSON.stringify({
      ok: true,
      service: 'ifa-app-api',
      url: `http://${host}:${port}`,
      apps: ['coupang', 'toss', 'kakao'],
      auth: Boolean(process.env.APP_API_TOKEN),
      separateConfirmToken: Boolean(process.env.APP_API_CONFIRM_TOKEN),
      aiFallback: Boolean(process.env.APP_API_AI_FALLBACK_CMD),
    }),
  );
});

for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => {
    server.close(() => process.exit(0));
  });
}
