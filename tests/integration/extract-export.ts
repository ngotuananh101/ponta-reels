import assert from 'node:assert/strict';
import { createWriteStream } from 'node:fs';
import { mkdir } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { pipeline } from 'node:stream/promises';
import { fromBuffer } from 'yauzl';
import type { ZipFile } from 'yauzl';
import { safePath } from '../../packages/contracts/task.js';

export async function extractTestExport(buffer: Buffer, directory: string): Promise<string[]> {
  const zip = await new Promise<ZipFile>((resolve, reject) => {
    fromBuffer(buffer, { lazyEntries: true, strictFileNames: true }, (error, zip) => error ? reject(error) : resolve(zip));
  });
  const names: string[] = [];
  await new Promise<void>((resolve, reject) => {
    zip.once('end', resolve);
    zip.once('error', reject);
    zip.on('entry', (entry) => {
      void (async () => {
        assert(names.length < 30 && entry.uncompressedSize < 2_000_000);
        const path = safePath(entry.fileName);
        assert(!names.includes(path));
        names.push(path);
        const target = join(directory, path);
        await mkdir(dirname(target), { recursive: true });
        await new Promise<void>((done, fail) => zip.openReadStream(entry, (err, stream) => {
          if (err) { fail(err); return; }
          pipeline(stream, createWriteStream(target, { flags: 'wx' })).then(done, fail);
        }));
        zip.readEntry();
      })().catch(error => { zip.close(); reject(error); });
    });
    zip.readEntry();
  });
  return names;
}