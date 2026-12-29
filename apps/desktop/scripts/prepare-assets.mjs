import { existsSync } from 'node:fs';
import { buildAgent, verifyAgent } from './build-agent.mjs';
import assert from 'node:assert/strict';
import { cp, mkdir, readFile, realpath, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { basename, dirname, join, resolve } from 'node:path';
import { createManifest, sha256 } from '../../../packages/contracts/task.ts';

const desktop = resolve(import.meta.dirname, '..');
const resources = join(desktop, 'src-tauri/resources');
const check = process.argv.includes('--check');
process.chdir(resolve(desktop, '../..'));

// Use the same synthesizer and manifest contract as the server, without a database.
const { build } = createRequire(join(desktop, 'agent/package.json'))('esbuild');
const templateModule = join(desktop, 'agent/dist/template.mjs');
await build({ entryPoints: ['packages/storage/template.ts'], platform: 'node', format: 'esm',
  bundle: true, packages: 'external', outfile: templateModule });
const { stageTemplate } = await import('../agent/dist/template.mjs');
const blobs = new Map();
const manifest = await stageTemplate({ put: async data => {
  const hash = sha256(data);
  blobs.set(hash, data);
  return { sha256: hash, bytes: data.length };
} });
const actual = [];
for (const file of manifest.files) {
  const path = join(resources, 'template', file.path);
  if (!check) {
    await mkdir(dirname(path), { recursive: true });
    await writeFile(path, blobs.get(file.sha256));
  }
  const bytes = await readFile(path);
  actual.push({ path: file.path, bytes: bytes.length, sha256: sha256(bytes) });
}
assert.deepEqual(createManifest(actual), manifest);
console.log('Verified template', manifest.hash);

// Materialize production dependencies from the frozen pnpm install. Flatten common
// versions and keep conflicting versions local. No workspace symlinks in a bundle.
const render = join(resources, 'render');
const installed = new Map();
async function copyPackage(source, destination) {
  await cp(source, destination, { recursive: true, filter: file => basename(file) !== 'node_modules' });
  const require = createRequire(join(source, 'package.json'));
  const { dependencies, optionalDependencies } = require('./package.json');
  for (const name of Object.keys({ ...dependencies, ...optionalDependencies })) {
    const path = require.resolve.paths(name).map(dir => join(dir, name)).find(dir => existsSync(join(dir, 'package.json')));
    if (!path && optionalDependencies?.[name]) continue;
    if (!path) throw Error('Missing dependency ' + name);
    const dep = await realpath(path);
    if (installed.get(name) === dep) continue;
    const parent = installed.has(name) ? destination : render;
    if (parent === render) installed.set(name, dep);
    await copyPackage(dep, join(parent, 'node_modules', name));
  }
}
const preview = join(resources, 'preview');
const cli = join(render, 'hyperframes');
if (!check) {
  await rm(render, { force: true, recursive: true });
  await copyPackage(await realpath('node_modules/hyperframes'), cli);
  await buildAgent();
  await mkdir(preview, { recursive: true });
}
for (const [path, source] of [
  ['player.js', new URL('./hyperframes-player.global.js', import.meta.resolve('@hyperframes/player'))],
  ['runtime.js', 'node_modules/hyperframes/dist/hyperframe.runtime.iife.js'],
]) {
  const file = join(preview, path);
  if (!check) await cp(source, file);
  assert.equal(sha256(await readFile(file)), sha256(await readFile(source)));
}
await verifyAgent();
for (const file of ['agent/entrypoint.js', 'render/hyperframes/bin/hyperframes.mjs']) {
  assert.ok((await readFile(join(resources, file))).length, 'Empty ' + file);
}
console.log('Verified preview, render CLI and agent');
