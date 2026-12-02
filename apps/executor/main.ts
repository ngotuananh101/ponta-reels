import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { access, lstat, mkdir, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { inspectComposition } from '../../packages/contracts/composition.js';
import { parseRenderTask } from '../../packages/contracts/task.js';
import { atomicWrite, readOptional } from '../../packages/execution/local.js';
import { run } from './process.js';

const require = createRequire(import.meta.url);
const cli = join(dirname(require.resolve('hyperframes/package.json')), 'bin/hyperframes.mjs');
const mailbox = process.env.MAILBOX_ROOT;
const browser = process.env.HYPERFRAMES_BROWSER_PATH;
if (!mailbox || !browser) throw new Error('Missing executor configuration');
await access(browser);
const stop = new AbortController();
for (const signal of ['SIGINT', 'SIGTERM'] as const) process.once(signal, () => stop.abort());

async function digest(path: string, signal: AbortSignal) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path, { signal })) hash.update(chunk);
  return hash.digest('hex');
}

async function execute(directory: string, slot: string, payload: string) {
  const task = parseRenderTask(JSON.parse(payload));
  if (`${task.taskId}--${task.attempt}` !== slot) throw new Error('Task identity mismatch');
  const work = new AbortController();
  const millis = Math.min(900_000, Date.parse(task.deadline) - Date.now());
  if (millis <= 0) throw new Error('Task expired');
  const signal = AbortSignal.any([stop.signal, work.signal, AbortSignal.timeout(millis)]);
  const monitor = (async () => {
    try { while (!signal.aborted) {
      if (await readOptional(join(directory, 'cancel'))) { work.abort(); break; }
      await sleep(200, undefined, { signal });
    } } catch { work.abort(); }
  })();
  const cwd = join(directory, 'input');
  const out = join(directory, 'video.mp4');
  const toolRoot = join(tmpdir(), `ponta-${slot}`);
  try {
    await mkdir(toolRoot, { mode: 0o700 });
    const env = { PATH: '/usr/local/bin:/usr/bin:/bin', HOME: toolRoot, TMPDIR: toolRoot, NO_COLOR: '1',
      HYPERFRAMES_BROWSER_PATH: browser!, PUPPETEER_EXECUTABLE_PATH: browser!, PRODUCER_HEADLESS_SHELL_PATH: browser!,
      HYPERFRAMES_CONFIG_DIR: toolRoot, HYPERFRAMES_CACHE_DIR: toolRoot, HYPERFRAMES_CHROME_SANDBOX: '0' };
    const options = { signal, cwd, env };
    for (const entry of task.input.files) {
      const path = join(cwd, entry.path);
      const fs = await lstat(path);
      if (!fs.isFile() || fs.size !== entry.bytes || await digest(path, signal) !== entry.sha256) throw new Error('Invalid input bytes');
    }
    const source = await readFile(join(cwd, 'index.html'), 'utf8');
    const { width, height, seconds } = inspectComposition(source, 'index.html', new Set(task.input.files.map(file => file.path)), task.resources);
    await atomicWrite(join(directory, 'phase'), 'validating');
    const check = JSON.parse(await run(process.execPath, [cli, 'check', '--json', '--no-browser-gpu'], options)) as Record<string, unknown>;
    if (check.ok !== true || check.browserSkipped !== false) throw new Error('Composition browser validation failed');
    await atomicWrite(join(directory, 'phase'), 'rendering');
    await run(process.execPath, [cli, 'render', '--output', out, '--fps', String(task.parameters.fps), '--quality', task.parameters.quality,
      '--workers', '1', '--no-browser-gpu', '--no-best-effort'], options);
    await atomicWrite(join(directory, 'phase'), 'verifying');
    const video = await stat(out);
    if (!video.isFile() || !video.size || video.size > task.output.maxBytes) throw new Error('Output size outside limit');
    const probe = JSON.parse(await run('/usr/local/bin/ffprobe', ['-v', 'error', '-show_streams', '-show_format', '-of', 'json', out], options)) as {
      streams: { codec_type: string; codec_name: string; width?: number; height?: number; avg_frame_rate: string }[];
      format: { format_name: string; duration: string };
    };
    const stream = probe.streams.filter(item => item.codec_type === 'video');
    const output = stream[0];
    const [num, den] = (output?.avg_frame_rate ?? '').split('/').map(Number);
    const duration = Number(probe.format.duration);
    if (!probe.format.format_name.split(',').includes('mp4') || stream.length !== 1 || output?.codec_name !== 'h264' ||
        output.width !== width || output.height !== height || (num ?? 0) / (den ?? 0) !== task.parameters.fps ||
        !Number.isFinite(duration) || Math.abs(seconds - duration) > 1 / task.parameters.fps + 0.001 ||
        probe.streams.some(item => item.codec_type !== 'video' && (item.codec_type !== 'audio' || item.codec_name !== 'aac'))) throw new Error('Output probe disagrees with task');
    await run('/usr/local/bin/ffmpeg', ['-nostdin', '-v', 'error', '-xerror', '-i', out, '-map', '0:v:0', '-map', '0:a?', '-f', 'null', '-'], options);
    const sha256 = await digest(out, signal);
    signal.throwIfAborted();
    await atomicWrite(join(directory, 'result.json'), JSON.stringify({ sha256, bytes: video.size, durationMs: Math.round(duration * 1000) }));
  } finally {
    work.abort(); await monitor;
    await rm(toolRoot, { recursive: true, force: true });
  }
}

while (!stop.signal.aborted) {
  for (const slot of await readdir(mailbox)) {
    if (!/^[a-f0-9-]{36}--[12]$/.test(slot) || stop.signal.aborted) continue;
    const directory = join(mailbox, slot);
    try {
      if (await readOptional(join(directory, 'cancel'))) { await rm(directory, { recursive: true, force: true }); continue; }
      if (await readOptional(join(directory, 'result.json')) || await readOptional(join(directory, 'failed'))) continue;
      const request = await readOptional(join(directory, 'request.json'));
      if (request) {
        try { await execute(directory, slot, request); }
        catch (error) {
          console.warn('Render failed', slot, error instanceof Error ? error.message.split('\n')[0] : 'Unknown error');
          await writeFile(join(directory, 'failed'), 'failed').catch(() => undefined);
        }
      }
    } catch { console.warn('Executor mailbox reconciliation interrupted'); }
  }
  await sleep(250, undefined, { signal: stop.signal }).catch(() => undefined);
}
