import { createPreviewServer } from './server.js';

function env(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is required`);
  return value;
}

const server = createPreviewServer({ appOrigin: env('APP_URL'), previewOrigin: env('PREVIEW_ORIGIN'),
  key: env('PREVIEW_SIGNING_KEY'), root: env('STORAGE_ROOT') });
server.listen(Number(process.env.PORT ?? 8081), '0.0.0.0');
for (const signal of ['SIGINT', 'SIGTERM'] as const) process.once(signal, () => server.close());
