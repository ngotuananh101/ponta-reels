import { createHash } from 'node:crypto';
import { z } from 'zod';

const segment = '[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,79}';
const pathShape = new RegExp(`^${segment}(?:/${segment})*$`);
const reserved = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i;
export const pathSchema = z.string().max(240).regex(pathShape)
  .refine(path => path.split('/').every(part => !part.endsWith('.') && !reserved.test(part)));
const checksum = z.string().regex(/^[a-f0-9]{64}$/);
export const maxBlobBytes = 524_288_000;
const entrySchema = z.strictObject({ path: pathSchema, sha256: checksum, bytes: z.int().min(0).max(maxBlobBytes) });
const manifestShape = z.strictObject({ hash: checksum, files: z.array(entrySchema).min(1).max(256) });
export type Manifest = z.infer<typeof manifestShape>;

export function safePath(value: string): string {
  return pathSchema.parse(value);
}

export function createManifest(files: Manifest['files']): Manifest {
  const entries = z.array(entrySchema).min(1).max(256).parse(files);
  entries.sort((a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0);
  const paths = new Set<string>();
  const directories = new Map<string, string>();
  for (const { path } of entries) {
    const key = path.toLowerCase();
    if (paths.has(key)) throw new Error('Duplicate logical path');
    paths.add(key);
    const parts = path.split('/');
    for (let index = 1; index < parts.length; index++) {
      const dir = parts.slice(0, index).join('/');
      const folded = dir.toLowerCase();
      if (directories.has(folded) && directories.get(folded) !== dir) throw new Error('Directory case collision');
      directories.set(folded, dir);
    }
  }
  if ([...directories.keys()].some(path => paths.has(path))) throw new Error('Logical path overlaps a directory');
  return { hash: sha256(JSON.stringify(entries.map(({ path, sha256, bytes }) => [path, sha256, bytes]))), files: entries };
}

export function sha256(data: string | Uint8Array): string {
  return createHash('sha256').update(data).digest('hex');
}

export const renderParameters = z.strictObject({ format: z.literal('mp4'), fps: z.literal([24, 25, 30]), quality: z.enum(['draft', 'standard', 'high']) });
export const renderTaskSchema = z.strictObject({
  schemaVersion: z.literal(1), executorVersion: z.literal('hyperframes-0.10.7'), taskType: z.literal('video.render'),
  taskId: z.uuid(), workspaceId: z.uuid(), projectId: z.uuid(), revisionId: z.uuid(),
  parameters: renderParameters,
  input: manifestShape,
  output: z.strictObject({ path: z.literal('video.mp4'), maxBytes: z.int().positive().max(maxBlobBytes) }),
  resources: z.strictObject({ maxDurationSeconds: z.int().positive().max(120), maxPixels: z.int().positive().max(2_073_600) }),
  policy: z.strictObject({ mode: z.literal('local-only'), network: z.literal(false) }),
  attempt: z.int().min(1).max(2), deadline: z.iso.datetime(), idempotencyKey: z.string().regex(/^[A-Za-z0-9_.:-]{1,128}$/),
});
export type RenderTask = z.infer<typeof renderTaskSchema>;

export function parseRenderTask(input: unknown): RenderTask {
  const task = renderTaskSchema.parse(input);
  const manifest = createManifest(task.input.files);
  if (manifest.hash !== task.input.hash || !manifest.files.some(({ path }) => path === 'index.html')) throw new Error('Invalid render input manifest');
  return { ...task, input: manifest };
}