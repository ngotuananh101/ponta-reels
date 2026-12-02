import { execFileSync } from 'node:child_process';
import { constants } from 'node:fs';
import { access, copyFile, cp, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { chromium } from 'playwright-core';
import { editTitle } from '../../packages/hyperframes/src/edit-title.js';
import { verifyMp4Probe } from '../../packages/hyperframes/src/verify-mp4.js';
import { verifyPlayer } from './player-smoke.js';

const require = createRequire(import.meta.url);
const cli = join(dirname(require.resolve('hyperframes/package.json')), 'bin/hyperframes.mjs');

function run(command: string, args: string[], cwd: string, env = process.env): string {
  try {
    return execFileSync(command, args, {
      cwd, env, encoding: 'utf8', timeout: 150_000, maxBuffer: 4 * 1024 * 1024,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
  } catch (error) {
    if (error && typeof error === 'object' && 'stderr' in error) {
      throw new Error(`${command} ${args.join(' ')} failed\n${String(error.stderr)}\n${'stdout' in error ? String(error.stdout) : ''}`, { cause: error });
    }
    throw error;
  }
}

function verifyBrowserCheck(output: string): void {
  const check: unknown = JSON.parse(output);
  if (typeof check !== 'object' || check === null || !('ok' in check) || check.ok !== true ||
      !('browserSkipped' in check) || check.browserSkipped !== false) {
    throw new Error(`HyperFrames browser check did not pass: ${output}`);
  }
}

const cwd = process.cwd();
const scratch = await mkdtemp(join(tmpdir(), 'ponta-m0-'));
try {
  const bundle = join(scratch, 'bundle');
  const video = join(scratch, 'demo.mp4');
  const browser = process.env.HYPERFRAMES_BROWSER_PATH ?? chromium.executablePath();
  await access(browser, constants.X_OK);
  const env = {
    ...process.env,
    HYPERFRAMES_BROWSER_PATH: browser,
    PUPPETEER_EXECUTABLE_PATH: browser,
    PRODUCER_HEADLESS_SHELL_PATH: browser,
    HYPERFRAMES_CACHE_DIR: join(scratch, 'cache'),
    HYPERFRAMES_CONFIG_DIR: join(scratch, 'config'),
    NO_COLOR: '1',
  };
  console.log([
    `Node ${process.version}`,
    `HyperFrames ${run(process.execPath, [cli, '--version'], cwd).trim()}`,
    `Chromium executable: ${browser}`,
    run('ffmpeg', ['-version'], cwd).split('\n')[0],
    run('ffprobe', ['-version'], cwd).split('\n')[0],
  ].join('\n'));

  await cp(resolve(cwd, 'fixtures/demo'), bundle, { recursive: true });
  await copyFile(require.resolve('gsap/dist/gsap.min.js'), join(bundle, 'gsap.min.js'));
  run('ffmpeg', ['-nostdin', '-v', 'error', '-f', 'lavfi', '-i',
    'sine=frequency=440:sample_rate=48000:duration=5', '-c:a', 'pcm_s16le', join(bundle, 'assets/tone.wav')], bundle);
  const htmlPath = join(bundle, 'index.html');
  const edited = await editTitle(await readFile(htmlPath, 'utf8'), 'Rendered locally');
  await writeFile(htmlPath, edited);

  verifyBrowserCheck(run(process.execPath, [cli, 'check', '--json', '--no-browser-gpu'], bundle, env));
  console.log('HyperFrames check: passed with browser');
  await verifyPlayer(bundle, browser);
  console.log('HyperFrames Player: ready, seek, play, and pause passed');

  run(process.execPath, [cli, 'render', '--output', video, '--fps', '30', '--quality', 'high',
    '--workers', '1', '--no-browser-gpu', '--no-best-effort'], bundle, env);
  if ((await stat(video)).size <= 0) throw new Error('Render produced an empty MP4');
  const output = run('ffprobe', ['-v', 'error', '-show_format', '-show_streams', '-of', 'json', video], bundle);
  verifyMp4Probe(JSON.parse(output));
  run('ffmpeg', ['-nostdin', '-v', 'error', '-xerror', '-i', video, '-map', '0:v:0', '-map', '0:a:0', '-f', 'null', '-'], bundle);
  const summary = run('ffprobe', ['-v', 'error', '-show_entries',
    'format=format_name,duration,size:stream=codec_type,codec_name,width,height,avg_frame_rate,duration', '-of', 'json', video], bundle);
  console.log(`Render decoded successfully:\n${summary.trim()}`);
} finally {
  await rm(scratch, { recursive: true, force: true });
}
