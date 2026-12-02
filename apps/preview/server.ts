import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { dirname, extname, join } from 'node:path';
import { pipeline } from 'node:stream/promises';
import { readPreview } from '../../packages/preview/grants.js';
import { BlobStore } from '../../packages/storage/store.js';

const require = createRequire(import.meta.url);
const player = await readFile(new URL('./hyperframes-player.global.js', import.meta.resolve('@hyperframes/player')));
const runtime = await readFile(join(dirname(require.resolve('hyperframes/package.json')), 'dist/hyperframe.runtime.iife.js'));
const script = `
const player = document.querySelector('hyperframes-player');
const status = document.querySelector('#status');
const seek = document.querySelector('input');
const play = document.querySelector('#play');
const pause = document.querySelector('#pause');
player.addEventListener('ready', () => {
  seek.max = String(player.duration); seek.disabled = false; play.disabled = false; pause.disabled = false;
  status.textContent = Number(player.duration).toFixed(2) + ' s';
});
player.addEventListener('error', () => { status.textContent = 'Preview unavailable / Không thể xem trước'; });
seek.addEventListener('input', () => player.seek(Number(seek.value)));
play.addEventListener('click', () => player.play());
pause.addEventListener('click', () => player.pause());
setInterval(() => { if (!seek.matches(':active')) seek.value = String(player.currentTime || 0); }, 100);
`;
const types: Record<string, string> = {
  '.html': 'text/html; charset=utf-8', '.css': 'text/css; charset=utf-8', '.js': 'text/javascript; charset=utf-8',
  '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg', '.webp': 'image/webp', '.gif': 'image/gif',
  '.wav': 'audio/wav', '.mp3': 'audio/mpeg', '.ogg': 'audio/ogg', '.mp4': 'video/mp4', '.webm': 'video/webm',
  '.woff2': 'font/woff2', '.woff': 'font/woff',
};

export function createPreviewServer(config: { appOrigin: string; previewOrigin: string; key: string; root: string }) {
  const appOrigin = new URL(config.appOrigin).origin;
  const previewOrigin = new URL(config.previewOrigin).origin;
  if (appOrigin === previewOrigin) throw new Error('Preview requires a separate origin');
  if (!/^[0-9a-f]{64}$/.test(config.key)) throw new Error('A preview signing key is required');
  const store = new BlobStore(config.root);
  const ancestor = `frame-ancestors ${appOrigin} ${previewOrigin};`;
  const shellCsp = `default-src 'none'; ${ancestor} script-src 'self'; frame-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'`;
  const compositionCsp = `sandbox allow-scripts; default-src 'none'; ${ancestor} script-src ${previewOrigin} 'unsafe-inline'; style-src ${previewOrigin} 'unsafe-inline'; img-src ${previewOrigin} data:; media-src ${previewOrigin} blob:; font-src ${previewOrigin}; frame-src 'self'; base-uri 'none'; form-action 'none'`;
  return createServer(async (request, response) => {
    response.setHeader('Cache-Control', 'private, no-store');
    response.setHeader('Referrer-Policy', 'no-referrer');
    response.setHeader('X-Content-Type-Options', 'nosniff');
    response.setHeader('Permissions-Policy', 'camera=(), microphone=(), geolocation=(), payment=(), usb=()');
    response.setHeader('Content-Security-Policy', "default-src 'none'; frame-ancestors 'none'");
    const send = (type: string, content: string | Buffer, policy: string) => {
      response.setHeader('Content-Type', type);
      response.setHeader('Content-Security-Policy', policy);
      response.end(content);
    };
    // The grant path is never logged, and query strings or path encodings are not accepted.
    const route = /^\/preview\/([\w.-]{1,150})\/(|player\.js|shell\.js|content\/[\w./-]{1,250})$/.exec(request.url ?? '');
    if (!route || request.method !== 'GET') { response.writeHead(404).end(); return; }
    try {
      const manifest = await readPreview(config.key, route[1]!, store);
      const part = route[2]!;
      if (part === 'player.js') { send('text/javascript', player, shellCsp); return; }
      if (part === 'shell.js') { send('text/javascript', script, shellCsp); return; }
      if (part === '') {
        send('text/html; charset=utf-8', `<!doctype html><html lang="vi"><meta charset="utf-8"><title>Preview</title>
<style>body{color:#f8fafc;background:#151924;margin:0;font:1rem system-ui} hyperframes-player{display:block;width:100%;height:calc(100vh - 52px)} nav{display:flex;gap:.5rem;align-items:center;padding:.4rem} input{min-width:0;flex:1}</style>
<hyperframes-player src="./content/index.html" sandbox-origin="opaque"></hyperframes-player>
<nav><button id="play" type="button" disabled>Phát / Play</button><button id="pause" type="button" disabled>Dừng / Pause</button>
<input type="range" min="0" max="5" value="0" step="0.01" disabled aria-label="Playhead"><output id="status" role="status">Đang tải / Loading…</output></nav>
<script src="./player.js"></script><script src="./shell.js"></script></html>`, shellCsp);
        return;
      }
      const path = part.slice('content/'.length);
      if (path === '__ponta_runtime.js') { send('text/javascript', runtime, compositionCsp); return; }
      const file = manifest.files.find(entry => entry.path === path);
      const extension = extname(path).toLowerCase();
      const type = types[extension];
      if (!file || !type) { response.writeHead(404).end(); return; }
      if (extension === '.html') {
        if (file.bytes > 2 * 1024 * 1024) { response.writeHead(413).end(); return; }
        const body = (await store.read(file.sha256)).toString('utf8');
        const runtimePath = `${'../'.repeat(path.split('/').length - 1)}__ponta_runtime.js`;
        const tag = `<script src="${runtimePath}"></script>`;
        send(type, /<\/body\s*>/i.test(body) ? body.replace(/<\/body\s*>/i, `${tag}</body>`) : body + tag, compositionCsp);
        return;
      }
      response.setHeader('Content-Type', type);
      response.setHeader('Content-Length', file.bytes);
      response.setHeader('Content-Security-Policy', compositionCsp);
      await pipeline(store.open(file.sha256), response);
    } catch {
      if (!response.headersSent && !response.destroyed) response.writeHead(404).end();
      else response.destroy();
    }
  });
}
