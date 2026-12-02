import type { FastifyInstance } from 'fastify';
import type { Pool } from 'pg';
import { fileTypeFromBuffer } from 'file-type';
import { z } from 'zod';
import type { BlobStore } from '../../packages/storage/store.js';
import { fail } from './auth.js';
import type { registerAuth } from './auth.js';

export const assetTypes = new Map<string, string[]>([
  ['image/png', ['.png']], ['image/jpeg', ['.jpg', '.jpeg']], ['image/webp', ['.webp']], ['image/gif', ['.gif']],
  ['audio/wav', ['.wav']], ['audio/x-wav', ['.wav']], ['audio/mpeg', ['.mp3']], ['audio/ogg', ['.ogg']],
  ['video/mp4', ['.mp4']], ['video/webm', ['.webm']], ['font/woff2', ['.woff2']], ['font/woff', ['.woff']],
]);
export const maxUpload = 32 * 1024 * 1024;
export interface AssetRow { id: string; workspace_id: string; name: string; mimeType: string; sha256: string; bytes: number }
export const assetFields = 'id,workspace_id,name,mime_type AS "mimeType",sha256,bytes';

export function registerAssets(app: FastifyInstance, db: Pool, store: BlobStore, auth: ReturnType<typeof registerAuth>) {
  app.get('/api/v1/assets', async request => {
    const workspace = await auth.workspace(request, false);
    return (await db.query(`SELECT id,name,mime_type AS "mimeType",bytes FROM assets WHERE workspace_id=$1 ORDER BY created_at DESC,id DESC LIMIT 100`, [workspace])).rows;
  });
  app.post('/api/v1/assets', async (request, reply) => {
    await auth.checkCsrf(request);
    const workspace = await auth.workspace(request, true);
    const part = await request.file({ limits: { fileSize: maxUpload, files: 1, parts: 1 } });
    if (!part || part.fieldname !== 'file') fail(400, 'FILE_REQUIRED', 'A file field is required');
    const buffer = await part.toBuffer();
    const kind = await fileTypeFromBuffer(buffer).catch(() => undefined);
    if (!kind || !assetTypes.has(kind.mime)) fail(415, 'MEDIA_UNSUPPORTED', 'Unsupported media file');
    const name = part.filename.replace(/[\u0000-\u001f/\\]+/g, '_').slice(0, 120) || `asset.${kind.ext}`;
    const { sha256, bytes } = await store.put(buffer);
    const item = (await db.query('INSERT INTO assets(workspace_id,name,mime_type,sha256,bytes) VALUES($1,$2,$3,$4,$5) RETURNING id,name,mime_type AS "mimeType",bytes',
      [workspace, name, kind.mime, sha256, bytes])).rows[0];
    return reply.code(201).send(item);
  });
  const assetId = (params: unknown) => z.object({ id: z.uuid() }).parse(params).id;
  async function load(id: string) {
    const item = (await db.query<AssetRow>(`SELECT ${assetFields} FROM assets WHERE id=$1`, [id])).rows[0];
    if (!item) fail(404, 'NOT_FOUND', 'Asset not found');
    return item;
  }
  app.get('/api/v1/assets/:id/download', async (request, reply) => {
    await auth.session(request);
    const item = await load(assetId(request.params));
    await auth.workspace(request, false, item.workspace_id);
    return reply.headers({ 'Content-Type': item.mimeType, 'Content-Length': String(item.bytes), 'X-Content-Type-Options': 'nosniff',
      'Content-Disposition': `attachment; filename="asset-${item.id}${assetTypes.get(item.mimeType)?.[0] ?? ''}"` }).send(store.open(item.sha256));
  });
  app.delete('/api/v1/assets/:id', async (request, reply) => {
    await auth.checkCsrf(request);
    const item = await load(assetId(request.params));
    await auth.workspace(request, true, item.workspace_id);
    try {
      const removed = await db.query('DELETE FROM assets a WHERE a.id=$1 AND NOT EXISTS(SELECT 1 FROM revision_assets r WHERE r.asset_id=a.id)', [item.id]);
      if (!removed.rowCount) fail(409, 'ASSET_REFERENCED', 'Asset is referenced by a revision');
    } catch (error) {
      if ((error as { code?: string }).code === '23503') fail(409, 'ASSET_REFERENCED', 'Asset is referenced by a revision');
      throw error;
    }
    return reply.code(204).send();
  });
}
