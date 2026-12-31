import { createServer, request, type IncomingMessage, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { pathToFileURL } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { createRelayShim, parseRelayEnv, relayTarget, runEntrypoint, shouldRunMain } from './entrypoint.js';

const CAPABILITY = 'A'.repeat(43);
const cleanup: (() => Promise<void>)[] = [];
afterEach(async () => {
  while (cleanup.length) await cleanup.pop()!();
});

type Seen = { method: string | undefined; url: string | undefined; headers: Record<string, string | string[] | undefined>; body: Buffer };

async function listen(handler: (req: Seen, res: ServerResponse, incoming: IncomingMessage) => void) {
  const seen: Seen[] = [];
  const server = createServer((incoming, outgoing) => {
    const parts: Buffer[] = [];
    incoming.on('data', part => parts.push(part));
    incoming.on('end', () => {
      const req = { method: incoming.method, url: incoming.url, headers: incoming.headers, body: Buffer.concat(parts) };
      seen.push(req);
      handler(req, outgoing, incoming);
    });
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  cleanup.push(() => new Promise(resolve => { server.closeAllConnections(); server.close(() => resolve()); }));
  const port = (server.address() as AddressInfo).port;
  return { url: `http://127.0.0.1:${port}/private/ai/messages`, port, seen };
}

async function shimFor(relayUrl: string, capability = CAPABILITY) {
  const stop = new AbortController();
  const shim = await createRelayShim({ relayUrl, capability, stop: stop.signal });
  cleanup.push(async () => { stop.abort(); await shim.close(); });
  return { port: shim.port, stop, shim };
}

function send(port: number, options: { method?: string; path?: string; headers?: Record<string, string>; body?: Buffer | string } = {}) {
  return new Promise<{ status: number; headers: Record<string, string | string[] | undefined>; body: string }>((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port, method: options.method ?? 'POST', path: options.path ?? '/v1/messages',
      headers: { 'content-type': 'application/json', ...options.headers }, agent: false }, (response: IncomingMessage) => {
      const parts: Buffer[] = [];
      response.on('data', part => parts.push(part));
      response.on('end', () => resolve({ status: response.statusCode ?? 0, headers: response.headers, body: Buffer.concat(parts).toString('utf8') }));
    });
    req.once('error', reject);
    req.end(options.body ?? Buffer.from('{"model":"m","stream":true,"messages":[]}'));
  });
}

describe('relay target validation', () => {
  it('accepts only the loopback relay endpoint shape', () => {
    expect(relayTarget('http://127.0.0.1:1/private/ai/messages')).toEqual({ origin: 'http://127.0.0.1:1', port: 1 });
    expect(relayTarget('http://127.0.0.1:65535/private/ai/messages')).toEqual({ origin: 'http://127.0.0.1:65535', port: 65535 });
  });

  it('rejects other hosts, credentials, queries, fragments and paths', () => {
    for (const bad of [
      'http://127.0.0.1:1234/private/ai/messages?x=1',
      'http://127.0.0.1:1234/private/ai/messages#x',
      'http://user@127.0.0.1:1234/private/ai/messages',
      'http://user:pass@127.0.0.1:1234/private/ai/messages',
      'http://127.0.0.1:1234@evil.test/private/ai/messages',
      'http://localhost:1234/private/ai/messages',
      'http://127.0.0.2:1234/private/ai/messages',
      'https://127.0.0.1:1234/private/ai/messages',
      'http://127.0.0.1/private/ai/messages',
      'http://127.0.0.1:0/private/ai/messages',
      'http://127.0.0.1:65536/private/ai/messages',
      'http://127.0.0.1:1234/private/ai/messages/',
      'http://127.0.0.1:1234/private/ai/other',
      'http://127.0.0.1:1234/',
      '/relay/messages.sock',
      '127.0.0.1:1234',
      '',
      'http://127.0.0.1:abc/private/ai/messages',
      'http://127.0.0.1:01234/private/ai/messages',
    ]) expect(relayTarget(bad), bad).toBeNull();
  });

  it('requires relay URL and 43-character base64url capability from env', () => {
    expect(parseRelayEnv({ PONTA_RELAY_URL: 'http://127.0.0.1:4321/private/ai/messages', PONTA_RELAY_CAPABILITY: CAPABILITY }))
      .toEqual({ relayUrl: 'http://127.0.0.1:4321/private/ai/messages', capability: CAPABILITY });
    const valid = { PONTA_RELAY_URL: 'http://127.0.0.1:4321/private/ai/messages', PONTA_RELAY_CAPABILITY: CAPABILITY };
    for (const bad of [
      {},
      { ...valid, PONTA_RELAY_URL: undefined },
      { ...valid, PONTA_RELAY_CAPABILITY: undefined },
      { ...valid, PONTA_RELAY_CAPABILITY: undefined, PONTA_RELAY_SOCKET: '/relay/messages.sock' },
      { ...valid, PONTA_RELAY_CAPABILITY: 'A'.repeat(42) },
      { ...valid, PONTA_RELAY_CAPABILITY: 'A'.repeat(44) },
      { ...valid, PONTA_RELAY_CAPABILITY: `${'A'.repeat(42)}=` },
      { ...valid, PONTA_RELAY_CAPABILITY: `${'A'.repeat(42)}+` },
      { ...valid, PONTA_RELAY_CAPABILITY: `${'A'.repeat(42)}/` },
      { ...valid, PONTA_RELAY_CAPABILITY: `${'A'.repeat(42)} ` },
      { ...valid, PONTA_RELAY_CAPABILITY: `${'A'.repeat(21)}é${'A'.repeat(20)}` },
    ]) expect(() => parseRelayEnv(bad as NodeJS.ProcessEnv)).toThrow();
  });
});

describe('local relay shim', () => {
  it('forwards to the relay with bearer capability and only safe headers', async () => {
    const relay = await listen((_req, res) => {
      res.writeHead(200, { 'content-type': 'text/event-stream; charset=utf-8' });
      res.write('event: message\ndata: {"type":"ping"}\n\n');
      res.end();
    });
    const { port } = await shimFor(relay.url);
    const response = await send(port, {
      path: '/v1/messages?beta=true',
      headers: {
        'anthropic-version': '2023-06-01',
        'anthropic-beta': 'oauth-2025-04-20',
        authorization: 'Bearer caller-secret',
        cookie: 'session=caller',
        'x-api-key': 'caller-key',
        'x-forwarded-for': '203.0.113.9',
        'x-ai-capability': 'caller-cap',
      },
      body: '{"model":"m","stream":true,"messages":[]}',
    });
    expect(response.status).toBe(200);
    expect(response.headers['content-type']).toBe('text/event-stream');
    expect(response.body).toBe('event: message\ndata: {"type":"ping"}\n\n');
    expect(relay.seen).toHaveLength(1);
    const seen = relay.seen[0]!;
    expect(seen.method).toBe('POST');
    expect(seen.url).toBe('/private/ai/messages');
    expect(seen.body.toString('utf8')).toBe('{"model":"m","stream":true,"messages":[]}');
    expect(seen.headers.authorization).toBe(`Bearer ${CAPABILITY}`);
    expect(seen.headers['content-type']).toBe('application/json');
    expect(seen.headers['anthropic-version']).toBe('2023-06-01');
    expect(seen.headers['anthropic-beta']).toBe('oauth-2025-04-20');
    expect(seen.headers.cookie).toBeUndefined();
    expect(seen.headers['x-api-key']).toBeUndefined();
    expect(seen.headers['x-forwarded-for']).toBeUndefined();
    expect(seen.headers['x-ai-capability']).toBeUndefined();
    expect(seen.headers.host).toBe(`127.0.0.1:${relay.port}`);
  });

  it('rejects non-200 and non-SSE relay responses without leaking bodies', async () => {
    for (const reply of [
      { status: 403, type: 'application/json', body: '{"code":"ATTEMPT_DENIED"}' },
      { status: 500, type: 'text/event-stream', body: 'data: secret provider body\n\n' },
      { status: 200, type: 'application/json', body: '{"secret":"provider body"}' },
      { status: 200, type: 'text/html', body: '<html>secret</html>' },
      { status: 200, type: undefined, body: 'secret body' },
    ]) {
      const relay = await listen((_req, res) => {
        if (reply.type === undefined) res.removeHeader('content-type');
        res.writeHead(reply.status, reply.type ? { 'content-type': reply.type } : {});
        res.end(reply.body);
      });
      const { port } = await shimFor(relay.url);
      const response = await send(port);
      expect(response.status, `${reply.status} ${reply.type}`).toBe(400);
      expect(response.body).toBe('');
    }
  });

  it('rejects other routes, methods and oversized request bodies', async () => {
    const relay = await listen((_req, res) => { res.writeHead(200, { 'content-type': 'text/event-stream' }); res.end('ok'); });
    const { port, shim } = await shimFor(relay.url);
    for (const [method, path] of [['GET', '/v1/messages'], ['POST', '/v1/messages/'], ['POST', '/v1/messages?beta=false'],
      ['POST', '/v1/messages?beta=true&x=1'], ['POST', '/private/ai/messages'], ['POST', '/v1/complete'], ['POST', '/']] as const) {
      const response = await send(port, { method, path });
      expect(response.status, `${method} ${path}`).toBe(404);
    }
    const oversized = await send(port, { body: Buffer.alloc(shim.maxWireBytes + 1, 0x20) });
    expect(oversized.status).toBe(400);
    expect(relay.seen).toHaveLength(0);
  });

  it('rejects invalid relay configuration before listening', async () => {
    const stop = new AbortController();
    for (const [relayUrl, capability] of [
      ['http://127.0.0.1:1/private/ai/messages?x=1', CAPABILITY],
      ['http://127.0.0.1:1/private/ai/messages', 'short'],
    ] as const) {
      await expect(createRelayShim({ relayUrl, capability, stop: stop.signal })).rejects.toThrow();
    }
  });

  it('turns task/result execution failures into one AGENT_FAILED JSON line', async () => {
    const writes: string[] = [];
    await runEntrypoint({
      input: Buffer.from('{"kind":"probe","model":"m","deadlineMs":9999999999999,"baseUrl":"http://127.0.0.1:1"}'),
      env: { PONTA_RELAY_URL: 'http://127.0.0.1:1/private/ai/messages', PONTA_RELAY_CAPABILITY: CAPABILITY },
      write: chunk => writes.push(chunk),
      run: async () => ({ ok: true, usage: null }),
    });
    expect(writes).toEqual(['{"ok":false,"code":"AGENT_FAILED"}']);
  });

  it('accepts edits without a deadline and requires one for probes', async () => {
    const writes: string[] = [];
    for (const task of [{ kind: 'edit', model: 'm', prompt: 'Edit', sources: {} }, { kind: 'probe', model: 'm' }]) {
      await runEntrypoint({
        input: Buffer.from(JSON.stringify(task)),
        env: { PONTA_RELAY_URL: 'http://127.0.0.1:1/private/ai/messages', PONTA_RELAY_CAPABILITY: CAPABILITY },
        write: chunk => writes.push(chunk),
        run: async () => ({ ok: true, usage: null }),
      });
    }
    expect(writes.map(line => JSON.parse(line))).toEqual([{ ok: true, usage: null }, { ok: false, code: 'AGENT_FAILED' }]);
  });

  it('passes the validated task and a distinct loopback shim origin to runAgent and writes its result once', async () => {
    const relay = await listen((_req, res) => { res.writeHead(200, { 'content-type': 'text/event-stream' }); res.end(); });
    const writes: string[] = [];
    let called: { task: unknown; baseUrl: string; port: number } | undefined;
    const task = { kind: 'probe' as const, model: 'claude-test', deadlineMs: Date.now() + 20_000 };
    await runEntrypoint({
      input: Buffer.from(JSON.stringify(task)),
      env: { PONTA_RELAY_URL: relay.url, PONTA_RELAY_CAPABILITY: CAPABILITY },
      write: chunk => writes.push(chunk),
      run: async (received, baseUrl, signal) => {
        expect(signal.aborted).toBe(false);
        const port = Number(new URL(baseUrl).port);
        called = { task: received, baseUrl, port };
        const response = await send(port);
        expect(response.status).toBe(200);
        return { ok: true, usage: null };
      },
    });
    expect(called?.task).toEqual(task);
    expect(called?.baseUrl).toBe(`http://127.0.0.1:${called?.port}`);
    expect(called?.port).not.toBe(relay.port);
    expect(writes).toEqual(['{"ok":true,"usage":null}']);
  });

  it('runs main only when invoked as the entry script', () => {
    expect(shouldRunMain('file:///app/entrypoint.js', '/app/entrypoint.js')).toBe(true);
    expect(shouldRunMain('file:///app/entrypoint.js', '/app/other.js')).toBe(false);
    expect(shouldRunMain(pathToFileURL('/app/entry point.js').href, '/app/entry point.js')).toBe(true);
    expect(shouldRunMain('file:///app/entrypoint.js', undefined)).toBe(false);
    expect(shouldRunMain('file:///app/entrypoint.js', '')).toBe(false);
  });

  it('aborts an in-flight relay request when the shim stops', async () => {
    let relayClosed!: () => void;
    const upstreamEnded = new Promise<void>(resolve => { relayClosed = resolve; });
    const relay = await listen((_req, res, incoming) => {
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      res.write('data: first\n\n');
      incoming.socket.once('close', relayClosed);
    });
    const { port, stop } = await shimFor(relay.url);
    const response = await new Promise<IncomingMessage>((resolve, reject) => {
      const req = request({ host: '127.0.0.1', port, method: 'POST', path: '/v1/messages', agent: false,
        headers: { 'content-type': 'application/json' }, }, resolve);
      req.once('error', reject);
      req.end('{}');
    });
    const ended = new Promise<void>(resolve => response.once('close', () => resolve()));
    await new Promise<void>(resolve => response.once('data', () => resolve()));
    stop.abort();
    await Promise.race([upstreamEnded, new Promise((_, reject) => setTimeout(() => reject(new Error('relay connection stayed open')), 1000))]);
    await Promise.race([ended, new Promise((_, reject) => setTimeout(() => reject(new Error('shim response stayed open')), 1000))]);
  });

  it('writes AGENT_FAILED for oversized or invalid stdin and never creates a shim', async () => {
    const writes: string[] = [];
    let ran = false;
    await runEntrypoint({
      input: Buffer.alloc(8 * 1024 * 1024 + 1, 0x20),
      env: { PONTA_RELAY_URL: 'http://127.0.0.1:1/private/ai/messages', PONTA_RELAY_CAPABILITY: CAPABILITY },
      write: chunk => writes.push(chunk),
      run: async () => { ran = true; return { ok: true, usage: null }; },
    });
    expect(ran).toBe(false);
    expect(writes).toEqual(['{"ok":false,"code":"AGENT_FAILED"}']);
    writes.length = 0;
    await runEntrypoint({
      input: Buffer.from(JSON.stringify({ kind: 'probe', model: 'claude-test', deadlineMs: 1, baseUrl: 'http://127.0.0.1:1' })),
      env: {},
      write: chunk => writes.push(chunk),
    });
    expect(writes).toEqual(['{"ok":false,"code":"AGENT_FAILED"}']);
  });
});
