import { extname } from 'node:path';
import { z } from 'zod';
import { createManifest, pathSchema, sha256 } from '../../../packages/contracts/task.js';
import type { SourceDelta } from './wire.js';
import type { tool as sdkTool } from '@anthropic-ai/claude-agent-sdk';

const pathInput = pathSchema.refine(path => ['.html', '.css', '.js'].includes(extname(path)) &&
  !path.split('/').some(part => ['gsap.min.js', '__ponta_runtime.js'].includes(part.toLowerCase())));
const contentInput = z.string().max(512_000).refine(value => !value.includes('\0'));
const maxSourceBytes = 2 * 1024 * 1024;
const answer = (text: string) => ({ content: [{ type: 'text' as const, text }] });
const denied = { ...answer('Invalid source operation or source limit exceeded.'), isError: true };

function checkSources(files: ReadonlyMap<string, string>) {
  if (!files.size || files.size > 128 || !files.get('index.html')?.trim()) throw new Error('Invalid source snapshot');
  let bytes = 0;
  createManifest([...files].map(([path, content]) => {
    pathInput.parse(path);
    contentInput.parse(content);
    const size = Buffer.byteLength(content);
    bytes += size;
    if (bytes > maxSourceBytes) throw new Error('Source snapshot exceeds the staging budget');
    return { path, bytes: size, sha256: sha256(content) };
  }));
}

export function createStagedSourceTools(initial: Readonly<Record<string, string>>, tool: typeof sdkTool, signal: AbortSignal) {
  const base = new Map(Object.entries(initial));
  let staged = new Map(base);
  checkSources(base);
  let calls = 0;
  const allowed = () => !signal.aborted && ++calls <= 40;
  const mutate = (fn: (next: Map<string, string>) => void) => {
    if (!allowed()) return denied;
    const next = new Map(staged);
    try {
      fn(next);
      checkSources(next);
      staged = next;
      return answer('Staged.');
    } catch { return denied; }
  };
  return {
    tools: [
      tool('list_sources', 'List editable HyperFrames source paths.', {}, async () => allowed() ? answer(JSON.stringify([...staged.keys()].sort())) : denied),
      tool('read_source', 'Read one editable source path.', { path: pathInput }, async ({ path }) => {
        const content = staged.get(path);
        return allowed() && content !== undefined ? answer(content) : denied;
      }),
      tool('write_source', 'Stage the complete replacement text for one source file.', { path: pathInput, content: contentInput },
        async ({ path, content }) => mutate(next => next.set(path, content))),
      tool('delete_source', 'Stage deletion of one source file other than index.html.', { path: pathInput }, async ({ path }) => mutate(next => {
        if (!next.delete(path)) throw new Error('Unknown source');
      })),
    ],
    delta(): SourceDelta {
      const entries: [string, string | null][] = [];
      for (const [path, content] of staged) if (base.get(path) !== content) entries.push([path, content]);
      for (const path of base.keys()) if (!staged.has(path)) entries.push([path, null]);
      return Object.fromEntries(entries);
    },
  };
}
