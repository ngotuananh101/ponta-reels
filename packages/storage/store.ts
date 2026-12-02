import { createHash, randomUUID } from 'node:crypto';
import { createReadStream, createWriteStream, constants } from 'node:fs';
import { link, mkdir, open, readFile, rm, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { Readable, Transform } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { createManifest, maxBlobBytes, sha256 } from '../contracts/task.js';
import type { Manifest } from '../contracts/task.js';

export class BlobStore {
  constructor(readonly root: string) {}

  private path(hash: string): string {
    if (!/^[a-f0-9]{64}$/.test(hash)) throw new Error('Invalid blob hash');
    return join(this.root, hash.slice(0, 2), hash);
  }

  async put(data: Uint8Array): Promise<{ sha256: string; bytes: number }> {
    if (data.byteLength > maxBlobBytes) throw new Error('Blob too large');
    const hash = sha256(data);
    const path = this.path(hash);
    await mkdir(dirname(path), { recursive: true, mode: 0o750 });
    const temporary = join(dirname(path), `.pending-${randomUUID()}`);
    try {
      await writeFile(temporary, data, { flag: 'wx', mode: 0o440, flush: true });
      try { await link(temporary, path); } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EEXIST') throw error;
      }
      const directory = await open(dirname(path), 'r');
      try { await directory.sync(); } finally { await directory.close(); }
    } finally { await rm(temporary, { force: true }); }
    return { sha256: hash, bytes: data.byteLength };
  }

  open(hash: string) {
    const path = this.path(hash);
    return Readable.from((async function* () {
      const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW);
      yield* createReadStream(path, { fd: file, autoClose: true });
    })());
  }

  async read(hash: string): Promise<Buffer> {
    const file = await open(this.path(hash), constants.O_RDONLY | constants.O_NOFOLLOW);
    try { return await readFile(file); } finally { await file.close(); }
  }

  async materialize(manifest: Manifest, directory: string): Promise<void> {
    const checked = createManifest(manifest.files);
    if (checked.hash !== manifest.hash) throw new Error('Invalid manifest digest');
    await mkdir(directory, { mode: 0o700 });
    try {
      for (const entry of checked.files) {
        const target = join(directory, entry.path);
        await mkdir(dirname(target), { recursive: true, mode: 0o700 });
        const hash = createHash('sha256');
        let bytes = 0;
        const verify = new Transform({ transform(chunk: Buffer, _encoding, done) {
          bytes += chunk.length;
          if (bytes > entry.bytes) return done(new Error('Blob size mismatch'));
          hash.update(chunk);
          done(null, chunk);
        } });
        await pipeline(this.open(entry.sha256), verify, createWriteStream(target, { mode: 0o440, flags: 'wx' }));
        if (bytes !== entry.bytes || hash.digest('hex') !== entry.sha256) throw new Error('Blob integrity mismatch');
      }
    } catch (error) {
      await rm(directory, { recursive: true, force: true });
      throw error;
    }
  }
}
