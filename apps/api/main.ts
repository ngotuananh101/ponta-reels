import cookie from '@fastify/cookie';
import multipart from '@fastify/multipart';
import rateLimit from '@fastify/rate-limit';
import swagger from '@fastify/swagger';
import Fastify from 'fastify';
import { ZodError } from 'zod';
import { database } from '../../packages/database/connection.js';
import { RenderJobs } from '../../packages/jobs/render.js';
import { BlobStore } from '../../packages/storage/store.js';
import { maxUpload, registerAssets } from './assets.js';
import { ApiError, fail, registerAuth } from './auth.js';
import { registerProjects } from './projects.js';
import { registerRenderRoutes } from './render-routes.js';

function env(name: string) {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is required`);
  return value;
}
const appURL = new URL(env('APP_URL'));
const previewURL = new URL(env('PREVIEW_ORIGIN'));
const trustedLocal = process.env.NODE_ENV !== 'production' && [appURL, previewURL].every(url => ['localhost', '127.0.0.1'].includes(url.hostname));
if (appURL.hostname === previewURL.hostname || (!trustedLocal && [appURL, previewURL].some(url => url.protocol !== 'https:'))) {
  throw new Error('Studio and preview require distinct HTTPS hosts');
}
const previewKey = env('PREVIEW_SIGNING_KEY');
if (!/^[a-f0-9]{64}$/.test(previewKey)) throw new Error('PREVIEW_SIGNING_KEY must be 32 hex-encoded bytes');
const db = database(env('DATABASE_URL'));
await db.ready();
const store = new BlobStore(env('STORAGE_ROOT'));
const app = Fastify({ logger: { level: process.env.LOG_LEVEL ?? 'info', redact: ['req.headers.authorization', 'req.headers.cookie', 'res.headers["set-cookie"]'] },
  disableRequestLogging: true, bodyLimit: 2 * 1024 * 1024, requestTimeout: 60_000 });
await app.register(cookie);
await app.register(rateLimit, { global: false });
await app.register(multipart, { limits: { fileSize: maxUpload, files: 1, fields: 0, parts: 1 } });
await app.register(swagger, { openapi: { info: { title: 'Studio API', version: '1.0.0' } } });
app.addHook('onRequest', async (_request, reply) => { reply.header('Cache-Control', 'private, no-store'); reply.header('X-Content-Type-Options', 'nosniff'); });
app.setErrorHandler((error, request, reply) => {
  if (error instanceof ApiError) return reply.code(error.statusCode).send({ error: { code: error.code, message: error.message, requestId: request.id } });
  if (error instanceof ZodError) return reply.code(400).send({ error: { code: 'INVALID_REQUEST', message: 'Request validation failed', requestId: request.id } });
  const status = typeof (error as { statusCode?: number }).statusCode === 'number' ? (error as { statusCode: number }).statusCode : 500;
  if (status >= 500) request.log.error({ requestId: request.id, type: error instanceof Error ? error.name : 'unknown' }, 'Unhandled request failure');
  return reply.code(status).send({ error: { code: status === 429 ? 'RATE_LIMIT' : status === 413 ? 'TOO_LARGE' : status < 500 ? 'BAD_REQUEST' : 'INTERNAL_ERROR',
    message: status < 500 ? 'Request could not be accepted' : 'Request failed', requestId: request.id } });
});
app.setNotFoundHandler((request, reply) => reply.code(404).send({ error: { code: 'NOT_FOUND', message: 'Route not found', requestId: request.id } }));
const auth = registerAuth(app, db.pool, appURL.origin);
registerAssets(app, db.pool, store, auth);
const revision = await registerProjects(app, db.pool, store, auth, { origin: previewURL.origin, key: previewKey });
registerRenderRoutes(app, { ...auth, jobs: new RenderJobs(db.pool), store, revision, fail });
app.get('/api/v1/openapi.json', () => app.swagger());
app.get('/api/v1/health/live', () => ({ ok: true }));
app.get('/api/v1/health/ready', async (_request, reply) => {
  try { await db.ready(); return { ok: true }; }
  catch { return reply.code(503).send({ ok: false }); }
});
app.addHook('onClose', () => db.pool.end());
await app.listen({ port: Number(process.env.PORT ?? 8080), host: '0.0.0.0' });
for (const signal of ['SIGTERM', 'SIGINT'] as const) process.once(signal, () => { void app.close(); });
