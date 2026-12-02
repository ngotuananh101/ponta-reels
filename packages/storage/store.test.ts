import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it } from 'vitest';
import { createManifest } from '../contracts/task.js';
import { BlobStore } from './store.js';

it('stages concurrent puts immutably and verifies the materialized bytes', async () => {
  const root = await mkdtemp(join(tmpdir(), 'store-test-'));
  try {
    const store = new BlobStore(join(root, 'blobs'));
    const input = Buffer.from('<h1>Sample</h1>');
    const [first, second] = await Promise.all([store.put(input), store.put(input)]);
    expect(first).toEqual(second);
    const manifest = createManifest([{ path: 'index.html', ...first }]);
    await store.materialize(manifest, join(root, 'snapshot'));
    expect(await readFile(join(root, 'snapshot', 'index.html'))).toEqual(input);
    await expect(store.materialize({ ...manifest, hash: '0'.repeat(64) }, join(root, 'other'))).rejects.toThrow();
    await expect(store.read('../unrelated')).rejects.toThrow();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
