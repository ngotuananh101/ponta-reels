import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { setTimeout } from 'node:timers/promises';
import type { HyperframesPlayer } from '@hyperframes/player';
import { chromium } from 'playwright-core';

type Route = [mime: string, data: string | Buffer];

async function listen(routes: ReadonlyMap<string, Route>) {
  const server = createServer((request, response) => {
    const route = request.method === 'GET' ? routes.get(request.url ?? '') : undefined;
    if (!route) {
      response.writeHead(404).end();
      return;
    }
    const [type, data] = route;
    response.writeHead(200, { 'Content-Type': type, 'X-Content-Type-Options': 'nosniff' }).end(data);
  });
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const address = server.address();
  assert(address && typeof address === 'object');
  return {
    origin: `http://127.0.0.1:${address.port}`,
    close: () => new Promise<void>((resolve, reject) => {
      server.close((error) => error ? reject(error) : resolve());
      server.closeAllConnections();
    }),
  };
}

export async function verifyPlayer(directory: string, browserExecutable: string): Promise<void> {
  const require = createRequire(import.meta.url);
  const runtime = join(dirname(require.resolve('hyperframes/package.json')), 'dist/hyperframe.runtime.iife.js');
  const html = await readFile(join(directory, 'index.html'), 'utf8');
  assert(html.includes('</body>'), 'Composition must have a body closing tag');
  const routes = new Map<string, Route>([
    ['/index.html', ['text/html; charset=utf-8', html.replace('</body>', '<script src="/runtime.js"></script></body>')]],
    ['/runtime.js', ['text/javascript', await readFile(runtime)]],
  ]);
  for (const [file, type] of [
    ['styles.css', 'text/css'], ['animation.js', 'text/javascript'], ['gsap.min.js', 'text/javascript'],
    ['assets/mark.svg', 'image/svg+xml'], ['assets/tone.wav', 'audio/wav'],
  ] as const) {
    routes.set(`/${file}`, [type, await readFile(join(directory, file))]);
  }
  // The ESM entry imports sibling chunks. The package's `script` export is standalone.
  const playerScript = await readFile(new URL('./hyperframes-player.global.js', import.meta.resolve('@hyperframes/player')));

  const composition = await listen(routes);
  try {
    const playerHost = await listen(new Map<string, Route>([
      ['/', ['text/html; charset=utf-8', '<!doctype html><meta charset="utf-8"><title>Player smoke</title>']],
      ['/player.js', ['text/javascript', playerScript]],
    ]));
    try {
      const browser = await chromium.launch({ executablePath: browserExecutable, chromiumSandbox: false, timeout: 20_000 });
      try {
        console.log(`Chromium ${browser.version()}`);
        const page = await browser.newPage();
        await page.goto(playerHost.origin, { timeout: 10_000 });
        await page.addScriptTag({ url: '/player.js' });
        const duration = await page.evaluate(async (origin) => {
          if (!customElements.get('hyperframes-player')) throw new Error('Player custom element was not registered');
          const player = document.createElement('hyperframes-player') as HyperframesPlayer;
          player.setAttribute('sandbox-origin', 'opaque');
          player.setAttribute('muted', '');
          player.setAttribute('src', `${origin}/index.html`);
          player.style.cssText = 'display:block;width:640px;height:360px';
          return new Promise<number>((resolve, reject) => {
            const timer = window.setTimeout(() => reject(new Error('Player ready event timed out')), 20_000);
            player.addEventListener('ready', () => {
              window.clearTimeout(timer);
              resolve(player.duration);
            }, { once: true });
            player.addEventListener('error', (event) => {
              window.clearTimeout(timer);
              reject(new Error(`Player error: ${JSON.stringify((event as CustomEvent).detail)}`));
            }, { once: true });
            document.body.append(player);
          });
        }, composition.origin);
        assert.equal(duration, 5);
        const player = page.locator('hyperframes-player');
        assert.equal(await player.evaluate((el) => (el as HyperframesPlayer).iframeElement.sandbox.contains('allow-same-origin')), false);
        await player.evaluate((el) => (el as HyperframesPlayer).seek(2));
        const waitForTime = (target: number, seek: boolean) => page.waitForFunction(({ target, seek }) => {
          const time = (document.querySelector('hyperframes-player') as HyperframesPlayer).currentTime;
          return seek ? Math.abs(time - target) < 0.1 : time >= target;
        }, { target, seek }, { timeout: 5_000 });
        await waitForTime(2, true);
        await player.evaluate((el) => (el as HyperframesPlayer).play());
        await waitForTime(2.25, false);
        await player.evaluate((el) => (el as HyperframesPlayer).pause());
        await setTimeout(100);
        const pausedTime = await player.evaluate((el) => (el as HyperframesPlayer).currentTime);
        await setTimeout(350);
        const laterTime = await player.evaluate((el) => (el as HyperframesPlayer).currentTime);
        assert(Math.abs(laterTime - pausedTime) < 0.1, 'Playhead advanced after pause');
      } finally {
        await browser.close();
      }
    } finally {
      await playerHost.close();
    }
  } finally {
    await composition.close();
  }
}
