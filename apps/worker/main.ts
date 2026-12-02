import { readFile, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { Queue, Worker } from 'bullmq';
import { Redis } from 'ioredis';
import { Pool } from 'pg';
import { sha256 } from '../../packages/contracts/task.js';
import { ExecutorRegistry, LocalExecutor } from '../../packages/execution/local.js';
import { renderQueueName, RenderJobs } from '../../packages/jobs/render.js';
import { BlobStore } from '../../packages/storage/store.js';

function env(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is required`);
  return value;
}
const stop = new AbortController();
const redisUrl = env('REDIS_URL');
const dispatchRedis = new Redis(redisUrl, { maxRetriesPerRequest: 1, enableOfflineQueue: false });
const workerRedis = new Redis(redisUrl, { maxRetriesPerRequest: null });
const db = new Pool({ connectionString: env('DATABASE_URL'), connectionTimeoutMillis: 5000, statement_timeout: 5000 });
const jobs = new RenderJobs(db);
const store = new BlobStore(env('STORAGE_ROOT'));
const executors = new ExecutorRegistry();
executors.register('video.render', 'hyperframes-0.10.7', new LocalExecutor(env('MAILBOX_ROOT')));
const queue = new Queue(renderQueueName, { connection: dispatchRedis });
const connectionWarning = () => console.warn('Service connection interrupted');
dispatchRedis.on('error', connectionWarning);
workerRedis.on('error', connectionWarning);
queue.on('error', connectionWarning);
db.on('error', connectionWarning);
for (const signal of ['SIGINT', 'SIGTERM'] as const) process.once(signal, () => stop.abort());

const worker = new Worker<{ id: string; attempt: number }>(renderQueueName, async ({ data }) => {
  if (stop.signal.aborted || !/^[a-f0-9-]{36}$/i.test(data.id) || ![1, 2].includes(data.attempt)) return;
  const task = await jobs.claim(data.id, data.attempt);
  if (!task) return;
  const work = new AbortController();
  const signal = AbortSignal.any([work.signal, stop.signal]);
  const monitor = (async () => {
    try {
      while (!signal.aborted) {
        await sleep(700, undefined, { signal });
        if (!await jobs.heartbeat(task)) work.abort();
      }
    } catch { work.abort(); }
  })();
  let path: string | undefined;
  let cleanup: (() => Promise<void>) | undefined;
  try {
    path = await mkdtemp(join(tmpdir(), 'ponta-job-'));
    const input = join(path, 'source');
    await store.materialize(task.input, input);
    signal.throwIfAborted();
    const output = await executors.resolve(task).execute(task, input, signal, phase => jobs.phase(task, phase));
    cleanup = output.cleanup;
    signal.throwIfAborted();
    await jobs.phase(task, 'publishing');
    const video = await readFile(output.path);
    if (video.byteLength !== output.bytes || output.bytes > task.output.maxBytes || sha256(video) !== output.sha256) throw new Error('Artifact integrity failure');
    const uploaded = await store.put(video);
    signal.throwIfAborted();
    await jobs.succeed(task, { ...uploaded, durationMs: output.durationMs });
    // Handle cancellation between the signal check and the conditional publication.
    await jobs.finishWithoutOutput(task, 'RENDER_FAILED');
  } catch {
    if (!stop.signal.aborted) await jobs.finishWithoutOutput(task, 'RENDER_FAILED');
  } finally {
    work.abort();
    await monitor;
    await cleanup?.().catch(() => console.warn('Could not remove executor exchange'));
    if (path) await rm(path, { recursive: true, force: true });
  }
}, { connection: workerRedis, concurrency: 1 });
worker.on('error', () => console.warn('Local render queue unavailable'));
worker.on('failed', () => console.warn('Local render dispatch failed'));
while (!stop.signal.aborted) {
  try {
    await jobs.recoverStalled();
    if (dispatchRedis.status === 'ready') {
      for (const { id, attempt } of await jobs.dispatchable()) {
        await queue.add('render', { id, attempt }, { jobId: `${id}--${attempt}`, removeOnComplete: true, removeOnFail: true });
        await jobs.dispatched(id, attempt);
      }
    }
  } catch { console.warn('Local render dispatch will reconcile'); }
  await sleep(800, undefined, { signal: stop.signal }).catch(() => undefined);
}
await worker.close();
await queue.close();
workerRedis.disconnect();
dispatchRedis.disconnect();
await db.end();
