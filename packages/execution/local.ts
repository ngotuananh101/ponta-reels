import { cp, mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { z } from 'zod';
import { parseRenderTask } from '../contracts/task.js';
import type { RenderTask } from '../contracts/task.js';

const resultSchema = z.strictObject({ sha256: z.string().regex(/^[a-f0-9]{64}$/), bytes: z.int().positive(), durationMs: z.int().positive() });
export type Result = z.infer<typeof resultSchema>;
export type Phase = 'validating' | 'rendering' | 'verifying';
export async function atomicWrite(path: string, value: string) {
  await writeFile(`${path}.pending`, value, { mode: 0o600 });
  await rename(`${path}.pending`, path);
}
export async function readOptional(path: string) {
  try { return await readFile(path, 'utf8'); }
  catch (error) { if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error; }
}
export class LocalExecutor {
  constructor(private readonly root: string) {}

  async execute(raw: RenderTask, sourceDir: string, signal: AbortSignal, phase: (value: Phase) => Promise<void>) {
    const task = parseRenderTask(raw);
    const directory = join(this.root, `${task.taskId}--${task.attempt}`);
    const path = join(directory, task.output.path);
    const cleanup = () => rm(directory, { recursive: true, force: true });
    await mkdir(directory, { mode: 0o700 });
    let published = false;
    try {
      await cp(sourceDir, join(directory, 'input'), { recursive: true, errorOnExist: true, force: false });
      signal.throwIfAborted();
      await atomicWrite(join(directory, 'request.json'), JSON.stringify(task));
      published = true;
      let previous: string | undefined;
      while (Date.now() < Date.parse(task.deadline)) {
        signal.throwIfAborted();
        const current = await readOptional(join(directory, 'phase'));
        if (current !== previous && (current === 'validating' || current === 'rendering' || current === 'verifying')) {
          await phase(current);
          previous = current;
        }
        const result = await readOptional(join(directory, 'result.json'));
        if (result) return { ...resultSchema.parse(JSON.parse(result)), path, cleanup };
        if (await readOptional(join(directory, 'failed'))) throw new Error('Render executor failed');
        await sleep(250, undefined, { signal });
      }
      throw new Error('Render deadline expired');
    } catch (error) {
      if (published) await writeFile(join(directory, 'cancel'), 'cancelled').catch(() => undefined);
      else await cleanup();
      throw error;
    }
  }
}

export class ExecutorRegistry {
  private readonly adapters = new Map<string, LocalExecutor>();
  register(type: RenderTask['taskType'], version: RenderTask['executorVersion'], adapter: LocalExecutor) {
    const key = `${type}:${version}`;
    if (this.adapters.has(key)) throw new Error('Executor duplication');
    this.adapters.set(key, adapter);
  }
  resolve(task: RenderTask): LocalExecutor {
    const adapter = this.adapters.get(`${task.taskType}:${task.executorVersion}`);
    if (!adapter) throw new Error('Executor unavailable');
    return adapter;
  }
}
