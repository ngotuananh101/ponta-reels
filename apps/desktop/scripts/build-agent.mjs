import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { chmod, cp, mkdir, realpath, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { basename, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import checksums from './checksums.json' with { type: 'json' };

const agent = resolve(import.meta.dirname, '../agent');
const sdk = '@anthropic-ai/claude-agent-sdk';
const target = process.platform + '-' + process.arch;
const native = sdk + '-' + target;
const output = resolve(import.meta.dirname, '../src-tauri/resources/agent');
export async function verifyAgent() {
  const binary = join(output, 'node_modules', native, process.platform === 'win32' ? 'claude.exe' : 'claude');
  const hash = createHash('sha256');
  for await (const data of createReadStream(binary)) hash.update(data);
  if (hash.digest('hex') !== checksums[target]?.agent) throw Error('SDK binary checksum mismatch');
  return binary;
}

export async function buildAgent() {
  if (!checksums[target]) throw Error('Unsupported desktop target ' + target);
  const { build } = createRequire(join(agent, 'package.json'))('esbuild');
  const bundle = join(agent, 'dist/entrypoint.js');
  await build({ entryPoints: [join(agent, 'entrypoint.ts')], platform: 'node', format: 'esm',
    target: 'node24', bundle: true, external: [sdk], outfile: bundle });
  await rm(output, { recursive: true, force: true });
  await mkdir(output, { recursive: true });
  await cp(bundle, join(output, 'entrypoint.js'));
  await writeFile(join(output, 'package.json'), JSON.stringify({ type: 'module', private: true }));
  const sdkPath = await realpath(join(agent, 'node_modules', sdk));
  for (const name of [sdk, 'zod', native]) {
    const source = name === native ? resolve(sdkPath, '..', '..', native) : join(agent, 'node_modules', name);
    await cp(await realpath(source), join(output, 'node_modules', name), {
      recursive: true, filter: file => basename(file) !== 'node_modules',
    });
  }
  await chmod(await verifyAgent(), 0o755);
}
if (import.meta.url === pathToFileURL(process.argv[1]).href) await buildAgent();
