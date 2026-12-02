import { setTimeout as pause } from 'node:timers/promises';
import type { FastifyInstance, FastifyRequest } from 'fastify';
import { z } from 'zod';
import { renderParameters } from '../../packages/contracts/task.js';
import type { Manifest } from '../../packages/contracts/task.js';
import { RenderConflict, RenderJobs } from '../../packages/jobs/render.js';
import type { BlobStore } from '../../packages/storage/store.js';

export interface RenderRouteContext {
  jobs: RenderJobs;
  store: BlobStore;
  workspace(request: FastifyRequest, write: boolean, workspaceId?: string): Promise<string>;
  revision(request: FastifyRequest, projectId: string, revisionId: string): Promise<{ workspaceId: string; manifest: Manifest }>;
  checkCsrf(request: FastifyRequest): Promise<void>;
  fail(status: number, code: string, message: string): never;
}

const pathId = (request: FastifyRequest) => z.object({ id: z.uuid() }).parse(request.params).id;
const enqueueSchema = renderParameters.extend({ revisionId: z.uuid() });
const keySchema = z.string().regex(/^[A-Za-z0-9_.:-]{1,128}$/);

export function registerRenderRoutes(app: FastifyInstance, ctx: RenderRouteContext) {
  const { jobs, store } = ctx;
  async function authorize(request: FastifyRequest, write: boolean) {
    const id = pathId(request);
    const job = await jobs.snapshot(id);
    if (!job) ctx.fail(404, 'NOT_FOUND', 'Job not found');
    await ctx.workspace(request, write, job.workspaceId);
    return job;
  }
  app.post('/api/v1/projects/:id/renders', async (request, reply) => {
    await ctx.checkCsrf(request);
    const projectId = pathId(request);
    const { revisionId, ...parameters } = enqueueSchema.parse(request.body);
    const key = keySchema.parse(request.headers['idempotency-key']);
    const { workspaceId, manifest } = await ctx.revision(request, projectId, revisionId);
    await ctx.workspace(request, true, workspaceId);
    try { return reply.code(202).send(await jobs.enqueue({ workspaceId, projectId, revisionId }, manifest, parameters, key)); }
    catch (error) {
      if (error instanceof RenderConflict) ctx.fail(409, error.code, 'Render request conflicts with current state');
      throw error;
    }
  });
  app.get('/api/v1/jobs', async request => jobs.list(await ctx.workspace(request, false)));
  app.get('/api/v1/jobs/:id', request => authorize(request, false));
  app.post('/api/v1/jobs/:id/cancel', async request => {
    await ctx.checkCsrf(request);
    const job = await authorize(request, true);
    return jobs.cancel(job.jobId);
  });
  app.get('/api/v1/renders/:id/download', async (request, reply) => {
    const job = await authorize(request, false);
    const output = await jobs.output(job.jobId);
    if (!output) ctx.fail(404, 'NOT_FOUND', 'Render not available');
    return reply.headers({ 'Content-Type': 'video/mp4', 'Content-Length': String(output.output_bytes),
      'Content-Disposition': `attachment; filename="render-${job.jobId}.mp4"`, 'Cache-Control': 'private, no-store', 'X-Content-Type-Options': 'nosniff' })
      .send(store.open(output.output_hash));
  });
  app.get('/api/v1/jobs/:id/events', async (request, reply) => {
    const initial = await authorize(request, false);
    const signal = new AbortController();
    reply.hijack();
    const stream = reply.raw;
    stream.once('close', () => signal.abort());
    stream.writeHead(200, { 'Content-Type': 'text/event-stream; charset=utf-8', 'Cache-Control': 'private, no-store, no-transform',
      'X-Accel-Buffering': 'no', 'X-Content-Type-Options': 'nosniff' });
    let sequence = -1;
    let changed = Date.now();
    const deadline = Date.now() + 25_000;
    try {
      stream.write('retry: 2000\n\n');
      let job: typeof initial | undefined = initial;
      while (job && !signal.signal.aborted && Date.now() < deadline) {
        if (job.sequence !== sequence) {
          stream.write(`id: ${job.sequence}\ndata: ${JSON.stringify(job)}\n\n`);
          sequence = job.sequence;
          changed = Date.now();
        } else if (Date.now() - changed >= 10_000) { stream.write(': heartbeat\n\n'); changed = Date.now(); }
        if (['succeeded', 'failed', 'cancelled'].includes(job.state) || stream.writableLength > 16_384) break;
        await pause(900, undefined, { signal: signal.signal });
        job = await jobs.snapshot(initial.jobId);
      }
    } catch { /* Client disconnect or transient database failure; reconnect reauthorizes. */ }
    finally { if (!stream.destroyed) stream.end(); }
  });
}
