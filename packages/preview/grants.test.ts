import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { expect, it } from 'vitest';
import { createManifest } from '../contracts/task.js';
import { BlobStore } from '../storage/store.js';
import { readPreview, signPreview } from './grants.js';

it('binds a short-lived grant to exactly one immutable manifest', async () => {
  const root = await mkdtemp(`${tmpdir()}/preview-test-`);
  try {
    const store = new BlobStore(root);
    const manifest = createManifest([{ path: 'index.html', ...await store.put(Buffer.from('<body></body>')) }]);
    const key = 'b'.repeat(64);
    const issued = 1_800_000_000_000;
    const token = await signPreview(key, manifest, store, issued);
    expect(await readPreview(key, token, store, issued + 1)).toEqual(manifest);
    await expect(readPreview('c'.repeat(64), token, store, issued + 1)).rejects.toThrow();
    await expect(readPreview(key, token, store, issued + 901_000)).rejects.toThrow();
  } finally { await rm(root, { recursive: true, force: true }); }
});
