import { createHmac, timingSafeEqual } from 'node:crypto';
import { createManifest } from '../contracts/task.js';
import type { Manifest } from '../contracts/task.js';
import type { BlobStore } from '../storage/store.js';

const ttlMs = 15 * 60_000;
function mac(key: string, payload: string): Buffer {
  if (!/^[0-9a-f]{64}$/.test(key)) throw new Error('Preview key must be 32 hex-encoded bytes');
  return createHmac('sha256', Buffer.from(key, 'hex')).update(`ponta-preview-v1.${payload}`).digest();
}

export async function signPreview(key: string, manifest: Manifest, store: BlobStore, now = Date.now()): Promise<string> {
  const checked = createManifest(manifest.files);
  if (manifest.hash !== checked.hash) throw new Error('Invalid preview manifest');
  const { sha256 } = await store.put(Buffer.from(JSON.stringify(checked)));
  const payload = `${now + ttlMs}.${sha256}`;
  return `${payload}.${mac(key, payload).toString('base64url')}`;
}

export async function readPreview(key: string, token: string, store: BlobStore, now = Date.now()): Promise<Manifest> {
  if (!/^\d{13}\.[0-9a-f]{64}\.[A-Za-z0-9_-]{43}$/.test(token)) throw new Error('Invalid preview grant');
  const [expires, hash, signature] = token.split('.') as [string, string, string];
  if (Number(expires) <= now || Number(expires) > now + ttlMs ||
      !timingSafeEqual(Buffer.from(signature, 'base64url'), mac(key, `${expires}.${hash}`))) throw new Error('Invalid preview grant');
  const stored = JSON.parse(await store.read(hash).then(buffer => buffer.toString('utf8'))) as Manifest;
  const manifest = createManifest(stored.files);
  if (stored.hash !== manifest.hash) throw new Error('Invalid preview manifest');
  return manifest;
}
