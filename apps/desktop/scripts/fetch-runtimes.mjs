import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { chmod, cp, mkdir, mkdtemp, readdir, rename, rm } from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import checksums from './checksums.json' with { type: 'json' };

const { values: { target } } = parseArgs({ options: { target: { type: 'string', default: process.platform + '-' + process.arch } } });
if (!Object.hasOwn(checksums, target)) throw Error('Expected linux-x64 or win32-x64');
const resources = resolve(import.meta.dirname, '../src-tauri/resources');
await mkdir(resources, { recursive: true });
const suffix = target === 'linux-x64' ? '' : '.exe';
for (const name of ['node', 'browser', 'ffmpeg']) {
  const { url, sha256 } = checksums[target][name];
  if (!/^[a-f0-9]{64}$/.test(sha256)) throw Error('Missing checksum for ' + name);
  const scratch = await mkdtemp(join(dirname(resources), '.runtime-'));
  try {
    const archive = join(scratch, basename(url));
    const unpack = join(scratch, 'unpack');
    const output = join(scratch, 'output');
    await mkdir(unpack);
    execFileSync('curl', ['--fail', '--location', '--silent', '--show-error', '--retry', '2', '--proto', '=https', '-o', archive, url], { stdio: 'inherit' });
    const hash = createHash('sha256');
    for await (const data of createReadStream(archive)) hash.update(data);
    if (hash.digest('hex') !== sha256) throw Error('Checksum mismatch for ' + name);
    if (archive.endsWith('.zip') && process.platform !== 'win32') {
      execFileSync('unzip', ['-q', archive, '-d', unpack]);
    } else {
      execFileSync('tar', ['-xf', archive, '-C', unpack]);
    }
    const entries = await readdir(unpack);
    if (entries.length !== 1) throw Error('Unexpected archive layout for ' + name);
    const root = join(unpack, entries[0]);
    const binaries = name === 'node' ? [suffix ? 'node.exe' : 'bin/node'] :
      name === 'browser' ? ['chrome-headless-shell' + suffix] : ['ffmpeg' + suffix, 'ffprobe' + suffix];
    if (name === 'browser') await rename(root, output); // Keep ICU data, shared libraries and other Chrome files.
    else {
      await mkdir(output);
      for (const file of binaries) await cp(join(root, name === 'ffmpeg' ? 'bin' : '', file), join(output, file));
      for (const file of await readdir(root)) {
        if (/^(license|copying|readme)/i.test(file)) await cp(join(root, file), join(output, file));
      }
    }
    for (const file of binaries) await chmod(join(output, file), 0o755);
    await rm(join(resources, name), { recursive: true, force: true });
    await rename(output, join(resources, name));
    console.log('Verified', target, name, sha256);
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}
