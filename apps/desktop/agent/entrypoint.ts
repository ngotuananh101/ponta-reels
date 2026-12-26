import { createServer, request } from 'node:http';
import type { IncomingMessage } from 'node:http';
import type { AddressInfo } from 'node:net';
import { pathToFileURL } from 'node:url';
import { pipeline } from 'node:stream/promises';
import { agentTask, aiCapability, aiWireBytes as maxWireBytes } from '../../../packages/contracts/ai.js';
import type { AgentResult, AgentTask } from '../../../packages/contracts/ai.js';
import { runAgent } from '../../ai-agent/main.js';

const messagesPath = '/v1/messages';
type RelayTarget = { origin: string; port: number };
type ShimOptions = { relayUrl: string; capability: string; stop: AbortSignal };
type Shim = { port: number; maxWireBytes: number; close(): Promise<void> };
type EntrypointOptions = {
  input: AsyncIterable<Buffer> | Buffer;
  env: NodeJS.ProcessEnv;
  write: (chunk: string) => unknown;
  run?: (task: AgentTask, baseUrl: string, signal: AbortSignal) => Promise<AgentResult>;
};

// Only loopback relay endpoints are accepted: no credentials, query, fragment or alternate paths.
export function relayTarget(value: string): RelayTarget | null {
  const match = /^http:\/\/127\.0\.0\.1:([1-9][0-9]{0,4})\/private\/ai\/messages$/.exec(value);
  if (!match) return null;
  const port = Number(match[1]);
  if (!Number.isInteger(port) || port < 1 || port > 65_535) return null;
  const origin = `http://127.0.0.1:${port}`;
  return new URL(value).origin === origin ? { origin, port } : null;
}

export function parseRelayEnv(env: NodeJS.ProcessEnv): { relayUrl: string; capability: string } {
  const relayUrl = env.PONTA_RELAY_URL;
  const capability = env.PONTA_RELAY_CAPABILITY;
  if (typeof relayUrl !== 'string' || !relayTarget(relayUrl) || typeof capability !== 'string' || !aiCapability.safeParse(capability).success) {
    throw new Error('Invalid relay configuration');
  }
  return { relayUrl, capability };
}

export async function createRelayShim({ relayUrl, capability, stop }: ShimOptions): Promise<Shim> {
  const origin = relayTarget(relayUrl)?.origin;
  if (!origin || !aiCapability.safeParse(capability).success) throw new Error('Invalid relay configuration');
  const server = createServer({ maxHeaderSize: 16_384, requestTimeout: 10_000, headersTimeout: 5_000 }, async (incoming, outgoing) => {
    try {
      if ((incoming.method !== 'POST') || (incoming.url !== messagesPath && incoming.url !== `${messagesPath}?beta=true`)) {
        outgoing.writeHead(404).end();
        return;
      }
      const stopRequest = new AbortController();
      const signal = AbortSignal.any([stop, stopRequest.signal]);
      outgoing.on('close', () => stopRequest.abort());
      try {
        let bytes = 0;
        const parts: Buffer[] = [];
        for await (const chunk of incoming) {
          signal.throwIfAborted();
          bytes += chunk.length;
          if (bytes > maxWireBytes) throw new Error('Request too large');
          parts.push(chunk);
        }
        signal.throwIfAborted();
        const headers: Record<string, string | number> = {
          'content-type': 'application/json',
          'content-length': bytes,
          authorization: `Bearer ${capability}`,
        };
        for (const name of ['anthropic-version', 'anthropic-beta']) {
          const value = incoming.headers[name];
          if (typeof value === 'string') headers[name] = value;
        }
        const response = await new Promise<IncomingMessage>((resolve, reject) => {
          const upstream = request(`${origin}/private/ai/messages`, { method: 'POST', headers, signal, agent: false, maxHeaderSize: 16_384 }, resolve);
          upstream.once('error', reject);
          upstream.once('close', () => { if (!upstream.writableFinished) reject(new Error('Relay request closed')); });
          upstream.end(Buffer.concat(parts, bytes));
        });
        if (response.statusCode !== 200 || !/^text\/event-stream(?:;|$)/i.test(response.headers['content-type'] ?? '')) {
          response.destroy();
          outgoing.writeHead(400).end();
          return;
        }
        outgoing.writeHead(200, { 'content-type': 'text/event-stream' });
        await pipeline(response, outgoing, { signal });
      } catch {
        if (outgoing.headersSent) outgoing.destroy();
        else outgoing.writeHead(400).end();
      }
    } catch {
      if (!outgoing.headersSent) outgoing.writeHead(400).end();
      else outgoing.destroy();
    }
  });
  await new Promise<void>((resolve, reject) => {
    const failed = () => reject(new Error('Shim failed to start'));
    server.once('error', failed).listen(0, '127.0.0.1', () => {
      server.off('error', failed);
      resolve();
    });
  });
  const port = (server.address() as AddressInfo).port;
  const close = async () => {
    server.closeAllConnections();
    await new Promise<void>(resolve => server.close(() => resolve()));
  };
  return { port, maxWireBytes, close };
}

async function readTask(input: EntrypointOptions['input']): Promise<AgentTask> {
  const chunks: Buffer[] = Buffer.isBuffer(input) ? [input] : [];
  if (!Buffer.isBuffer(input)) {
    let bytes = 0;
    for await (const chunk of input) {
      bytes += chunk.length;
      if (bytes > maxWireBytes) throw new Error('Task too large');
      chunks.push(chunk);
    }
  }
  const raw = Buffer.concat(chunks);
  if (raw.length > maxWireBytes) throw new Error('Task too large');
  return agentTask.parse(JSON.parse(raw.toString('utf8')));
}

export async function runEntrypoint({ input, env, write, run = runAgent }: EntrypointOptions): Promise<void> {
  const stop = new AbortController();
  const stopped = () => stop.abort();
  process.once('SIGTERM', stopped);
  process.once('SIGINT', stopped);
  try {
    try {
      const task = await readTask(input);
      const config = parseRelayEnv(env);
      if (!relayTarget(config.relayUrl)) throw new Error('Invalid relay configuration');
      const shim = await createRelayShim({ ...config, stop: stop.signal });
      try {
        const result = await run(task, `http://127.0.0.1:${shim.port}`, stop.signal);
        write(JSON.stringify(result));
      } finally {
        stop.abort();
        await shim.close();
      }
    } catch {
      write(JSON.stringify({ ok: false, code: 'AGENT_FAILED' }));
    }
  } finally {
    process.off('SIGTERM', stopped);
    process.off('SIGINT', stopped);
  }
}

async function main() {
  await runEntrypoint({ input: process.stdin, env: process.env, write: chunk => process.stdout.write(chunk) });
}

export function shouldRunMain(moduleUrl: string, argvPath: string | undefined): boolean {
  if (!argvPath) return false;
  try { return moduleUrl === pathToFileURL(argvPath).href; }
  catch { return false; }
}

if (shouldRunMain(import.meta.url, process.argv[1])) await main();
