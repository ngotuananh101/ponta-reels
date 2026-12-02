import { describe, expect, it } from 'vitest';
import { createManifest, parseRenderTask, safePath } from './task.js';

const entry = { path: 'index.html', sha256: 'a'.repeat(64), bytes: 21 };
const id = 'b7d8602b-a875-4cd1-9125-4c9360429ab3';

function task() {
  return {
    schemaVersion: 1, executorVersion: 'hyperframes-0.10.7', taskType: 'video.render',
    taskId: id, workspaceId: id, projectId: id, revisionId: id,
    parameters: { format: 'mp4', fps: 30, quality: 'high' }, input: createManifest([entry]),
    output: { path: 'video.mp4', maxBytes: 4096 }, resources: { maxDurationSeconds: 120, maxPixels: 2073600 },
    policy: { mode: 'local-only', network: false }, attempt: 1,
    deadline: '2026-12-02T12:00:00.000Z', idempotencyKey: 'key-1234',
  };
}

describe('local compute v1', () => {
  it.each(['../index.html', '/index.html', 'a\\b.html', 'a/%2e%2e/b', 'a//b', 'a/./b', 'x?y', '.hidden', 'NUL.txt'])('rejects unsafe logical path %s', (path) => {
    expect(() => safePath(path)).toThrow();
  });
  it('hashes in canonical order and rejects case-collisions and directory aliases', () => {
    const style = { ...entry, path: 'styles/main.css' };
    expect(createManifest([entry, style])).toEqual(createManifest([style, entry]));
    expect(() => createManifest([entry, { ...entry, path: 'INDEX.html' }])).toThrow();
    expect(() => createManifest([entry, style, { ...entry, path: 'STYLES' }])).toThrow();
  });
  it('verifies a task and rejects data inconsistent with the manifest hash', () => {
    expect(parseRenderTask(task()).attempt).toBe(1);
    const value = task();
    value.input.files[0]!.bytes += 1;
    expect(() => parseRenderTask(value)).toThrow();
  });
  it('does not accept network, arbitrary arguments or additional fields', () => {
    expect(() => parseRenderTask({ ...task(), policy: { mode: 'local-only', network: true } })).toThrow();
    expect(() => parseRenderTask({ ...task(), command: 'unexpected' })).toThrow();
  });
});
