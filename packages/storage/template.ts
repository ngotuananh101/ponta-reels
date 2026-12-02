import { readFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { createManifest } from '../contracts/task.js';
import type { Manifest } from '../contracts/task.js';
import type { BlobStore } from './store.js';

const require = createRequire(import.meta.url);

function tone(): Buffer {
  const rate = 48_000;
  const length = rate * 5 * 2;
  const output = Buffer.alloc(44 + length);
  output.write('RIFF', 0); output.writeUInt32LE(length + 36, 4); output.write('WAVEfmt ', 8);
  output.writeUInt32LE(16, 16); output.writeUInt16LE(1, 20); output.writeUInt16LE(1, 22);
  output.writeUInt32LE(rate, 24); output.writeUInt32LE(rate * 2, 28);
  output.writeUInt16LE(2, 32); output.writeUInt16LE(16, 34);
  output.write('data', 36); output.writeUInt32LE(length, 40);
  for (let frame = 0; frame < length / 2; frame++) {
    output.writeInt16LE(Math.round(3000 * Math.sin(2 * Math.PI * 440 * frame / rate)), 44 + frame * 2);
  }
  return output;
}

export async function stageTemplate(store: BlobStore): Promise<Manifest> {
  const files = await Promise.all(['index.html', 'styles.css', 'animation.js', 'assets/mark.svg'].map(async path =>
    ({ path, ...await store.put(await readFile(join('fixtures/demo', path))) })));
  return createManifest([...files,
    { path: 'gsap.min.js', ...await store.put(await readFile(require.resolve('gsap/dist/gsap.min.js'))) },
    { path: 'assets/tone.wav', ...await store.put(tone()) },
  ]);
}
