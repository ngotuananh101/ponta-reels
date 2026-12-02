import assert from 'node:assert/strict';
import { execFile as execFileCallback } from 'node:child_process';
import { mkdtemp, readFile, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { chromium } from 'playwright-core';
import type { APIResponse } from 'playwright-core';
import { verifyMp4Probe } from '../../packages/hyperframes/src/verify-mp4.js';
import { extractTestExport } from './extract-export.js';

const execFile = promisify(execFileCallback);
function env(name: string): string {
  const value = process.env[name];
  assert(value, `${name} is required`);
  return value;
}
const baseURL = env('APP_URL');
const appOrigin = new URL(baseURL).origin;
const browser = await chromium.launch({ executablePath: env('HYPERFRAMES_BROWSER_PATH'), chromiumSandbox: false });
const scratch = await mkdtemp(join(tmpdir(), 'ponta-journey-'));
async function checked<T>(response: APIResponse, status: number): Promise<T> {
  assert.equal(response.status(), status, (await response.text()).slice(0, 1000));
  return response.json() as Promise<T>;
}
interface Session { csrfToken: string; memberships: { workspaceId: string }[] }
interface Project { id: string; currentRevisionId: string }
interface Revision { id: string; files: Record<string, string>; assets: Record<string, string> }
interface Snapshot { jobId: string; state: string; sequence: number; errorCode?: string }
try {
  const ctx = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  const api = ctx.request;
  const me = await checked<Session>(await api.post('/api/v1/auth/login', { headers: { origin: appOrigin }, data: {
    email: env('OWNER_EMAIL'), password: env('OWNER_PASSWORD'),
  } }), 200);
  const workspaceId = me.memberships[0]?.workspaceId;
  assert(workspaceId);
  const headers = { origin: appOrigin, 'x-csrf-token': me.csrfToken, 'x-workspace-id': workspaceId };
  if (process.env.CHECK_RESTART === '1') {
    const projects = await checked<Project[]>(await api.get('/api/v1/projects', { headers }), 200);
    const jobs = await checked<Snapshot[]>(await api.get('/api/v1/jobs', { headers }), 200);
    const finished = jobs.find(job => job.state === 'succeeded');
    assert(projects.length > 0 && finished);
    assert.equal((await api.get(`/api/v1/renders/${finished.jobId}/download`)).status(), 200);
    console.log('Persistent projects, succeeded jobs, and artifact downloads survived restarting all services.');
  } else {
  const other = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  const foreign = await checked<Session>(await other.request.post('/api/v1/auth/login', { headers: { origin: appOrigin }, data: {
    email: env('OTHER_EMAIL'), password: env('OTHER_PASSWORD'),
  } }), 200);
  const foreignWorkspaceId = foreign.memberships[0]?.workspaceId;
  assert(foreignWorkspaceId && foreignWorkspaceId !== workspaceId);
  const foreignHeaders = { origin: appOrigin, 'x-csrf-token': foreign.csrfToken, 'x-workspace-id': foreignWorkspaceId };
  const uiContext = await browser.newContext({ baseURL, ignoreHTTPSErrors: true });
  const tab = await uiContext.newPage();
  tab.setDefaultTimeout(30_000);
  await tab.goto('/login');
  await tab.getByLabel('Email').fill(env('OWNER_EMAIL'));
  await tab.getByLabel('Mật khẩu').fill(env('OWNER_PASSWORD'));
  await tab.getByRole('button', { name: 'Đăng nhập' }).click();
  await tab.getByLabel('Tên dự án').fill('Integration studio');
  await tab.getByRole('button', { name: 'Tạo từ mẫu' }).click();
  await tab.waitForURL(/\/projects\/[a-f0-9-]{36}\/editor$/);
  const projectId = new URL(tab.url()).pathname.split('/')[2];
  assert(projectId);
  const project = await checked<Project>(await api.get(`/api/v1/projects/${projectId}`), 200);
  assert.equal((await other.request.get(`/api/v1/projects/${project.id}`)).ok(), false);
  const oldRevision = await checked<Revision>(await api.get(`/api/v1/projects/${project.id}/revisions/${project.currentRevisionId}`), 200);
  const html = oldRevision.files['index.html'];
  assert(html && html.includes('hf-title'));
  const title = /data-hf-id="hf-title"[^>]*>([^<]+)/d.exec(html)?.indices?.[1];
  assert(title);
  const [titleStart, titleEnd] = title;
  const beforeTitle = html.slice(0, titleStart);
  const afterTitle = html.slice(titleEnd);
  const replacement = 'M1 integration title';
  const files = { ...oldRevision.files, 'index.html': beforeTitle + replacement + afterTitle };
  const line = beforeTitle.split('\n').length;
  const column = titleStart - html.lastIndexOf('\n', titleStart - 1);
  const edits = { baseRevisionId: oldRevision.id, files, assets: oldRevision.assets };
  assert.equal((await api.post(`/api/v1/projects/${project.id}/revisions`, { headers: { origin: appOrigin }, data: edits })).status(), 403);
  await tab.locator('.monaco-editor .view-lines').click({ position: { x: 30, y: 10 } });
  await tab.keyboard.press('Control+g');
  const goToLine = tab.locator('.quick-input-widget input');
  await goToLine.fill(`:${line}:${column}`);
  await goToLine.press('Enter');
  await goToLine.waitFor({ state: 'hidden' });
  for (let i = titleStart; i < titleEnd; i++) await tab.keyboard.press('Shift+ArrowRight');
  await tab.keyboard.insertText(replacement);
  const revisionPath = `/api/v1/projects/${project.id}/revisions`;
  const saveResponse = tab.waitForResponse(response => new URL(response.url()).pathname === revisionPath && response.request().method() === 'POST');
  await tab.getByRole('button', { name: 'Lưu phiên bản' }).click();
  const saved = await saveResponse;
  assert.equal(saved.status(), 201, await saved.text());
  const { id: revisionId } = await saved.json() as { id: string };
  assert.notEqual(revisionId, oldRevision.id);
  const committed = await checked<Revision>(await api.get(`${revisionPath}/${revisionId}`), 200);
  assert.equal(committed.files['index.html'], files['index.html']);
  assert.equal((await api.post(revisionPath, { headers, data: edits })).status(), 409);
  console.log('Browser login, project creation, Monaco save, CSRF, stale write and foreign workspace checks passed.');

  const previewPath = `/api/v1/projects/${project.id}/preview`;
  const previewResponse = tab.waitForResponse(response => new URL(response.url()).pathname === previewPath && response.request().method() === 'POST');
  await tab.getByRole('button', { name: 'Xem bản đã lưu' }).click();
  const granted = await previewResponse;
  assert.equal(granted.status(), 200, await granted.text());
  assert.equal(granted.request().postDataJSON().revisionId, revisionId);
  const { url } = await granted.json() as { url: string };
  assert.notEqual(new URL(url).origin, appOrigin);
  const preview = tab.frameLocator('iframe[title="Bản xem trước HyperFrames"]');
  await preview.getByRole('button', { name: /Play/ }).waitFor({ timeout: 30_000 });
  await preview.getByRole('button', { name: /Play/ }).click({ timeout: 30_000 });
  await preview.getByRole('button', { name: /Pause/ }).click();
  const policy = await api.get(new URL('content/index.html', url).href);
  assert.match(policy.headers()['content-security-policy'] ?? '', /sandbox allow-scripts;/);
  assert.equal((await api.get(new URL('content/missing.js', url).href)).status(), 404);
  console.log('Separate-origin preview loaded authenticated revision and passed real Player controls.');

  const renderPath = `/api/v1/projects/${project.id}/renders`;
  const options = { revisionId, format: 'mp4', fps: 30, quality: 'high' };
  const renderResponse = tab.waitForResponse(response => new URL(response.url()).pathname === renderPath && response.request().method() === 'POST');
  await tab.getByRole('button', { name: 'Render MP4' }).click();
  const queued = await renderResponse;
  assert.equal(queued.status(), 202, await queued.text());
  const first = await queued.json() as Snapshot;
  assert.deepEqual(queued.request().postDataJSON(), options);
  const key = queued.request().headers()['idempotency-key'];
  assert(key);
  const idem = { ...headers, 'idempotency-key': key };
  const replays = await Promise.all([1, 2].map(async () => checked<Snapshot>(await api.post(renderPath, { headers: idem, data: options }), 202)));
  assert(replays.every(replay => replay.jobId === first.jobId));
  assert.equal((await api.post(renderPath, { headers: idem, data: { ...options, fps: 24 } })).status(), 409);
  const jobPath = `/api/v1/jobs/${first.jobId}`;
  assert.equal((await other.request.get(`${jobPath}/events`)).ok(), false);
  const event = await tab.evaluate(async path => {
    const stream = await fetch(path);
    if (!stream.ok || !stream.body) throw new Error('SSE unavailable');
    const reader = stream.body.getReader();
    try {
      const decoder = new TextDecoder();
      let data = '';
      while (!data.includes('data: ')) {
        const chunk = await reader.read();
        if (chunk.done) throw new Error('No SSE snapshot');
        data += decoder.decode(chunk.value, { stream: true });
      }
      return data;
    } finally { await reader.cancel(); }
  }, `${jobPath}/events`);
  assert.match(event, new RegExp(first.jobId));
  const wait = async (id: string) => {
    let sequence = 0;
    for (let n = 0; n < 240; n++) {
      const value = await checked<Snapshot>(await api.get(`/api/v1/jobs/${id}`), 200);
      assert(value.sequence >= sequence);
      sequence = value.sequence;
      if (['cancelled', 'succeeded', 'failed'].includes(value.state)) return value;
      await delay(500);
    }
    throw new Error('Render did not reach a terminal state in 120 seconds');
  };
  const completed = await wait(first.jobId);
  assert.equal(completed.state, 'succeeded', completed.errorCode);
  const download = tab.waitForEvent('download');
  await tab.getByRole('link', { name: 'Tải MP4' }).click();
  const mp4 = await download;
  assert.equal(new URL(mp4.url()).pathname, `/api/v1/renders/${first.jobId}/download`);
  assert.equal(await mp4.failure(), null);
  const file = join(scratch, 'download.mp4');
  await mp4.saveAs(file);
  const video = await stat(file);
  const { stdout } = await execFile('ffprobe', ['-v', 'error', '-show_streams', '-show_format', '-of', 'json', file]);
  verifyMp4Probe(JSON.parse(stdout));
  await execFile('ffmpeg', ['-nostdin', '-v', 'error', '-xerror', '-i', file, '-map', '0:v:0', '-map', '0:a:0', '-f', 'null', '-']);
  assert.equal((await other.request.get(`/api/v1/renders/${first.jobId}/download`)).status(), 404);
  console.log(`Downloaded from the editor and decoded ${video.size} bytes: 1280×720 H.264/AAC, 30 fps, five seconds.`);
  const cancelHeaders = { ...headers, 'idempotency-key': `cancel-${crypto.randomUUID()}` };
  const cancel = await checked<Snapshot>(await api.post(renderPath, { headers: cancelHeaders, data: options }), 202);
  const cancelPath = `/api/v1/jobs/${cancel.jobId}`;
  let active = cancel;
  for (let n = 0; active.state === 'queued' && n < 200; n++) {
    await delay(50);
    active = await checked<Snapshot>(await api.get(cancelPath), 200);
  }
  assert.equal(active.state, 'running', 'Cancellation must exercise a running job');
  await checked<Snapshot>(await api.post(`${cancelPath}/cancel`, { headers }), 200);
  assert.equal((await wait(cancel.jobId)).state, 'cancelled');
  assert.equal((await api.get(`/api/v1/renders/${cancel.jobId}/download`)).status(), 404);
  const bundle = await api.get(`/api/v1/projects/${project.id}/export?revisionId=${revisionId}`);
  assert.equal(bundle.status(), 200);
  const exported = join(scratch, 'exported');
  const paths = await extractTestExport(await bundle.body(), exported);
  assert.deepEqual(paths.sort(), ['animation.js', 'assets/mark.svg', 'assets/tone.wav', 'gsap.min.js', 'index.html', 'styles.css']);
  assert.equal(await readFile(join(exported, 'index.html'), 'utf8'), files['index.html']);
  const require = createRequire(import.meta.url);
  const cli = join(dirname(require.resolve('hyperframes/package.json')), 'bin/hyperframes.mjs');
  const standalone = join(scratch, 'standalone.mp4');
  const optionsEnv = { ...process.env, HYPERFRAMES_CONFIG_DIR: scratch, HYPERFRAMES_CACHE_DIR: scratch };
  await execFile(process.execPath, [cli, 'render', '--output', standalone, '--fps', '30', '--quality', 'high',
    '--workers', '1', '--no-browser-gpu', '--no-best-effort'], { cwd: exported, env: optionsEnv, timeout: 120_000, maxBuffer: 2_000_000 });
  const independent = await execFile('ffprobe', ['-v', 'error', '-show_streams', '-show_format', '-of', 'json', standalone]);
  verifyMp4Probe(JSON.parse(independent.stdout));
  await execFile('ffmpeg', ['-nostdin', '-v', 'error', '-xerror', '-i', standalone, '-map', '0:v:0', '-map', '0:a:0', '-f', 'null', '-']);
  console.log(`Idempotency, SSE, running cancellation without publication and independent ZIP render passed (${(await stat(standalone)).size} bytes).`);

  const assetPath = '/api/v1/assets';
  const wav = await readFile(join(exported, 'assets/tone.wav'));
  const asset = await checked<{ id: string }>(await api.post(assetPath, { headers, multipart: {
    file: { name: 'tone.wav', mimeType: 'audio/wav', buffer: wav },
  } }), 201);
  const assetDownload = `${assetPath}/${asset.id}/download`;
  const ownerAsset = await api.get(assetDownload);
  assert.equal(ownerAsset.status(), 200);
  assert.deepEqual(await ownerAsset.body(), wav);
  assert.equal((await other.request.get(assetDownload)).status(), 404);
  assert.equal((await other.request.delete(`${assetPath}/${asset.id}`, { headers: foreignHeaders })).status(), 404);
  assert.equal((await api.post(assetPath, { headers, multipart: {
    file: { name: 'not-audio.wav', mimeType: 'audio/wav', buffer: Buffer.from('not audio') },
  } })).status(), 415);
  assert.equal((await api.delete(`${assetPath}/${asset.id}`, { headers })).status(), 204);

  const restorePath = `${revisionPath}/${oldRevision.id}/restore`;
  assert.equal((await other.request.post(restorePath, { headers: foreignHeaders, data: { baseRevisionId: revisionId } })).status(), 404);
  assert.equal((await api.post(restorePath, { headers, data: { baseRevisionId: oldRevision.id } })).status(), 409);
  const restored = await checked<{ id: string }>(await api.post(restorePath, { headers, data: { baseRevisionId: revisionId } }), 201);
  assert(![oldRevision.id, revisionId].includes(restored.id));
  const current = await checked<Project>(await api.get(`/api/v1/projects/${project.id}`), 200);
  assert.equal(current.currentRevisionId, restored.id);
  assert.deepEqual((await checked<Revision>(await api.get(`${revisionPath}/${restored.id}`), 200)).files, oldRevision.files);
  assert.deepEqual((await checked<Revision>(await api.get(`${revisionPath}/${revisionId}`), 200)).files, files);
  console.log('Asset upload, byte validation, scoped download/delete and immutable restore passed.');
  }
} finally {
  await browser.close();
  await rm(scratch, { recursive: true, force: true });
}
