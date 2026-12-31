// Run from the repository root with the desktop toolchain environment loaded.
// Uses mocked desktop commands. No provider requests or local user data are touched.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';

const ui = fileURLToPath(new URL('../', import.meta.url));
const browserPath = process.env.STUDIO_TEST_BROWSER ?? fileURLToPath(new URL('../../src-tauri/resources/browser/chrome-headless-shell', import.meta.url));
const server = await createServer({ root: ui, configFile: `${ui}/vite.config.ts`, server: { host: '127.0.0.1', port: 0 } });
const html = (await readFile(`${ui}/index.html`, 'utf8')).replace('<script type="module" src="/src/main.tsx"></script>', `<script type="module">
    import { setInvoker, setRegistrar } from '/src/bridge.ts';
    setInvoker(async (command, args) => {
      const result = await window.desktopTestInvoke(command, args);
      if (result?.testError) throw result.testError;
      return result;
    });
    setRegistrar(async () => () => {});
    await import('/src/main.tsx');
  </script>`);
await server.listen();
const browser = await chromium.launch({ executablePath: browserPath, headless: true, args: ['--no-sandbox'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
page.setDefaultTimeout(15_000);
await page.route('**/controls-test', route => route.fulfill({ contentType: 'text/html', body: html }));
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const calls = [];
const gateway = { id: 'gateway-1', label: 'Existing gateway', kind: 'anthropic_gateway', model: 'test-model', recipient: 'gateway.example.com', configVersion: 1, isDefault: true, enabled: true, verified: true, baseUrl: 'https://gateway.example.com', authHeader: 'bearer', lastTestCode: null };
const other = { ...gateway, id: 'gateway-2', label: 'Second gateway', isDefault: false };
const revision = { id: 'revision-1', source: 'template', createdAt: 0, assets: {}, manifest: { files: [] }, files: { 'index.html': '<h1>Test</h1>', 'styles/main.css': 'h1 { color: green; }' } };
const history = [
  { id: 'run-1', prompt: '  Keep my original prompt  ', provider: gateway, state: 'succeeded', phase: '', sequence: 1, candidateId: 'candidate-1', appliedRevisionId: null, baseRevisionId: revision.id, errorCode: null, usage: null },
  { id: 'run-2', prompt: 'Older prompt', provider: other, state: 'succeeded', phase: '', sequence: 1, candidateId: null, appliedRevisionId: null, baseRevisionId: revision.id, errorCode: null, usage: null },
];
let softwareRenderingOnly = false;
let keyStoreError = null;
let machineInfoError = false;
const machineInfo = {
  operatingSystem: 'Ubuntu 26.10', architecture: 'x86_64', cpuModel: 'Intel Core i7-13700',
  physicalCores: 16, logicalCores: 24, memoryTotalBytes: 32 * 1024 ** 3, memoryAvailableBytes: 12 * 1024 ** 3,
  gpus: ['Intel UHD Graphics 770', 'NVIDIA GeForce RTX 4070'],
  storage: { name: '/dev/nvme0n1p4', totalBytes: 512 * 1024 ** 3, availableBytes: 128 * 1024 ** 3 },
};
let releaseSave;
let releaseRun;
let saves = 0;
await page.exposeFunction('desktopTestInvoke', async (command, args) => {
  calls.push({ command, args });
  switch (command) {
    case 'list_providers': return [gateway];
    case 'list_provider_choices': return keyStoreError ? { testError: { code: keyStoreError, message: 'Secret key storage unavailable' } } : [gateway, other];
    case 'get_settings': return { softwareRenderingOnly, keyFileFallback: false, keyStoreError };
    case 'get_machine_info': return machineInfoError ? { testError: { code: 'SYSTEM_INFO_UNAVAILABLE', message: 'Unavailable' } } : machineInfo;
    case 'create_provider':
      if (++saves === 1) {
        await new Promise(resolve => { releaseSave = resolve; });
        return { testError: { code: 'INVALID_REQUEST', fields: { authHeader: 'INVALID_AUTH', model: 'INVALID_MODEL' } } };
      }
      return gateway;
    case 'list_assets': case 'list_renders': return [];
    case 'upload_asset': return {};
    case 'set_software_rendering_only': softwareRenderingOnly = args.value; return {};
    case 'get_project': return { id: 'project-1', name: 'Test project', currentRevisionId: revision.id };
    case 'get_revision': return revision;
    case 'list_revisions': return [revision];
    case 'preview_revision': return { url: 'about:blank' };
    case 'revoke_preview': return {};
    case 'list_ai_runs': return history;
    case 'get_ai_candidate': return { id: 'candidate-1', expiresAt: null, changes: [{ path: 'index.html', before: '<h1>Before</h1>', after: '<h1>After</h1>' }] };
    case 'start_ai_run':
      await new Promise(resolve => { releaseRun = resolve; });
      return { ...history[0], id: 'run-3', state: 'queued', candidateId: null, provider: other, prompt: args.input.prompt };
    default: throw new Error(`Unexpected desktop command ${command}`);
  }
});
const origin = server.resolvedUrls.local[0];
const button = name => page.getByRole('button', { name, exact: true });
const lastCall = command => calls.filter(call => call.command === command).at(-1)?.args;
async function eventually(check) {
  for (let i = 0; i < 150; i++) { if (await check()) return; await new Promise(resolve => setTimeout(resolve, 100)); }
  throw new Error('Timed out waiting for an assertion');
}
async function select(label, option) {
  await button(label).click();
  await page.getByRole('option', { name: option, exact: true }).click();
}
try {
  await page.goto(`${origin}controls-test#/settings/providers`);
  await button('Thêm kết nối').click();
  await page.getByRole('textbox', { name: 'Tên kết nối' }).fill('  New connection  ');
  await page.getByLabel('Khóa truy cập').fill('dummy-secret');
  await select('Claude API Loại kết nối*', 'Anthropic-compatible gateway');
  assert.equal(await page.getByLabel('Khóa truy cập').inputValue(), '');
  await page.getByLabel('Gateway HTTPS URL').fill('https://gateway.example.com');
  await page.getByRole('textbox', { name: /^Model ID/ }).fill('test-model');
  await page.getByLabel('Khóa truy cập').fill('dummy-secret');
  await select('API Key (x-api-key) Xác thực*', 'Bearer Token');
  await button('Lưu kết nối').click();
  await eventually(() => releaseSave);
  assert.deepEqual(lastCall('create_provider').input, { kind: 'anthropic_gateway', label: 'New connection', model: 'test-model', baseUrl: 'https://gateway.example.com', authHeader: 'bearer', secret: 'dummy-secret' });
  assert.equal(await page.getByLabel('Khóa truy cập').inputValue(), '');
  assert.equal(await button('Bearer Token Xác thực*').isDisabled(), true);
  releaseSave();
  await page.getByText('Chọn API Key hoặc Bearer Token.', { exact: true }).waitFor();
  assert.equal(await page.getByRole('textbox', { name: /^Model ID/ }).getAttribute('aria-invalid'), 'true');
  await select('Bearer Token Xác thực*', 'API Key (x-api-key)');
  assert.equal(await page.getByText('Chọn API Key hoặc Bearer Token.', { exact: true }).count(), 0);
  await page.getByRole('textbox', { name: /^Model ID/ }).fill('fixed-model');
  await eventually(async () => (await page.getByRole('textbox', { name: /^Model ID/ }).getAttribute('aria-invalid')) !== 'true');
  await page.getByLabel('Khóa truy cập').fill('replacement-secret');
  await button('Lưu kết nối').click();
  await button('Sửa').waitFor();
  await eventually(async () => (await button('Lưu kết nối').count()) === 0);
  assert.equal(lastCall('create_provider').input.authHeader, 'x-api-key');
  await button('Sửa').click();
  await button('Bearer Token Xác thực*').waitFor();
  await page.getByLabel('Khóa truy cập').fill('clear-on-type-change');
  await select('Anthropic-compatible gateway Loại kết nối*', 'Claude API');
  assert.equal(await page.getByLabel('Gateway HTTPS URL').count(), 0);
  assert.equal(await page.getByLabel('Khóa truy cập').inputValue(), '');
  assert.equal(await page.getByRole('textbox', { name: /^Model ID/ }).inputValue(), 'claude-opus-5-5');
  console.log('PASS provider selection, form serialization, pending state, errors and credential clearing');

  await page.goto(`${origin}controls-test#/assets`);
  assert.equal(await button('Tải lên').isDisabled(), true);
  const chooser = page.waitForEvent('filechooser');
  await button('Chọn tệp media').click();
  await (await chooser).setFiles({ name: 'sample.mp4', mimeType: 'video/mp4', buffer: Buffer.from('fixture') });
  await button('Tải lên').click();
  await page.getByText('Chưa chọn tệp', { exact: true }).waitFor();
  assert.deepEqual(lastCall('upload_asset'), { name: 'sample.mp4', bytes: Array.from(Buffer.from('fixture')) });
  assert.equal(await button('Tải lên').isDisabled(), true);
  await page.goto(`${origin}controls-test#/renders`);
  const checkbox = page.getByRole('checkbox', { name: 'Chỉ render bằng CPU' });
  const machineCard = page.getByRole('complementary', { name: 'Thông tin máy' });
  await machineCard.getByText('Intel Core i7-13700', { exact: true }).waitFor();
  for (const text of ['Ubuntu 26.10', 'x86_64', '16 nhân · 24 luồng', ...machineInfo.gpus, '32 GiB', 'Khả dụng 12 GiB', '128 GiB trống / 512 GiB']) {
    assert.equal(await machineCard.getByText(text, { exact: true }).isVisible(), true);
  }
  assert.ok((await machineCard.boundingBox()).x > (await checkbox.boundingBox()).x);
  machineInfo.memoryAvailableBytes = 8 * 1024 ** 3;
  await button('Làm mới thông tin máy').click();
  await machineCard.getByText('Khả dụng 8 GiB', { exact: true }).waitFor();
  machineInfoError = true;
  await button('Làm mới thông tin máy').click();
  await machineCard.getByRole('alert').waitFor();
  assert.equal(await checkbox.isEnabled(), true);
  machineInfoError = false;
  machineInfo.gpus = [];
  machineInfo.storage = null;
  await button('Làm mới thông tin máy').click();
  await eventually(async () => await machineCard.getByRole('alert').count() === 0);
  assert.equal(await machineCard.getByText('Chưa xác định', { exact: true }).count(), 2);
  await page.setViewportSize({ width: 800, height: 900 });
  assert.ok((await machineCard.boundingBox()).y > (await checkbox.boundingBox()).y);
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  await button('EN').click();
  await page.getByRole('heading', { name: 'Machine details', exact: true }).waitFor();
  await page.getByText('Available 8 GiB', { exact: true }).waitFor();
  await button('VI').click();
  await page.setViewportSize({ width: 1440, height: 1000 });
  console.log('PASS machine details, refresh, unavailable hardware, error recovery, responsive layout and both languages');
  await page.getByText('Chỉ render bằng CPU', { exact: true }).click();
  await eventually(() => softwareRenderingOnly);
  await eventually(async () => (await checkbox.isChecked()) && !(await checkbox.isDisabled()));
  await checkbox.focus();
  await page.keyboard.press('Space');
  await eventually(() => !softwareRenderingOnly);
  console.log('PASS HeroUI file chooser, upload reset and software-rendering checkbox');

  await page.goto(`${origin}controls-test#/projects/project-1/editor`);
  await select('Keep my original prompt · run-1 Lượt chỉnh sửa', 'Older prompt · run-2');
  await select('Older prompt · run-2 Lượt chỉnh sửa', 'Keep my original prompt · run-1');
  await select('Existing gateway · Mặc định Kết nối dùng cho lượt này', 'Second gateway');
  await button('Dùng lại yêu cầu').click();
  assert.equal(await page.getByRole('textbox', { name: 'Yêu cầu cho trợ lý' }).inputValue(), history[0].prompt);
  await button('Xem thay đổi mã nguồn (1)').click();
  await button('index.html · Sửa').click();
  await page.getByText('<h1>After</h1>', { exact: true }).waitFor();
  await button('Gửi yêu cầu').click();
  await eventually(() => releaseRun);
  assert.equal(lastCall('start_ai_run').input.providerId, other.id);
  assert.equal(lastCall('start_ai_run').input.prompt, history[0].prompt);
  assert.equal(await button('Second gateway Kết nối dùng cho lượt này').isDisabled(), true);
  releaseRun();
  await eventually(async () => (await page.getByRole('textbox', { name: 'Yêu cầu cho trợ lý' }).inputValue()) === '');
  await page.getByRole('radio', { name: 'Nâng cao', exact: true }).click();
  await page.getByRole('tab', { name: 'index.html', exact: true }).waitFor();
  await button('styles/main.css').click();
  const indexTab = page.getByRole('tab', { name: 'index.html', exact: true });
  const cssTab = page.getByRole('tab', { name: 'main.css', exact: true });
  await cssTab.focus();
  await page.keyboard.press('Home');
  await eventually(async () => (await indexTab.getAttribute('aria-selected')) === 'true');
  await page.keyboard.press('End');
  await eventually(async () => (await cssTab.getAttribute('aria-selected')) === 'true');
  await page.keyboard.press('ArrowLeft');
  await eventually(async () => (await indexTab.getAttribute('aria-selected')) === 'true');
  await cssTab.click();
  await page.keyboard.press('Delete');
  await eventually(async () => (await cssTab.count()) === 0);
  await page.getByRole('button', { name: 'Đóng tab index.html', exact: true }).click();
  await page.getByText('Chọn một tệp trong Explorer để mở.', { exact: true }).waitFor();
  await button('Test project').click();
  assert.equal(await button('styles/main.css').isVisible(), false);
  await button('Test project').click();
  await button('index.html').click();
  await indexTab.waitFor();
  if (process.env.STUDIO_TEST_SCREENSHOT) await page.screenshot({ path: process.env.STUDIO_TEST_SCREENSHOT });
  console.log('PASS assistant prompt preservation, disabled selections, disclosures and file-tab keyboard controls');
  for (const code of ['KEY_STORE_UNAVAILABLE', 'KEY_STORE_INVALID']) {
    keyStoreError = code;
    await page.goto(`${origin}controls-test#/settings/providers`);
    await page.getByRole('alert').filter({ hasText: 'Mở lại ứng dụng sau khi khôi phục kho khóa.' }).waitFor();
    await page.getByText('Existing gateway', { exact: true }).waitFor();
    await page.goto(`${origin}controls-test#/projects/project-1/editor`);
    await page.getByRole('alert').filter({ hasText: 'Bạn vẫn có thể biên tập và render trên máy.' }).waitFor();
    await eventually(async () => await button('Gửi yêu cầu').isDisabled());
    await page.getByText(history[0].prompt, { exact: true }).waitFor();
    await page.getByRole('radio', { name: 'Nâng cao', exact: true }).click();
    await page.getByRole('tab', { name: 'index.html', exact: true }).waitFor();
    await button('EN').click();
    await page.getByRole('alert').filter({ hasText: 'Reopen the app after restoring key storage.' }).waitFor();
    await button('VI').click();
    await page.getByRole('alert').filter({ hasText: 'Mở lại ứng dụng sau khi khôi phục kho khóa.' }).waitFor();
  }
  console.log('PASS key storage warnings, preserved AI history and offline editor in both languages');
  assert.deepEqual(errors, []);
  console.log('PASS no uncaught browser errors');
} catch (error) {
  console.error(await page.locator('body').ariaSnapshot());
  throw error;
} finally {
  releaseSave?.();
  releaseRun?.();
  await browser.close();
  await server.close();
}
