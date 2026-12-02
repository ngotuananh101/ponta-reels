import { extname } from 'node:path';
import { PassThrough } from 'node:stream';
import type { FastifyInstance, FastifyRequest } from 'fastify';
import type { Pool } from 'pg';
import { ZipFile } from 'yazl';
import { z } from 'zod';
import { inspectComposition } from '../../packages/contracts/composition.js';
import { createManifest, pathSchema } from '../../packages/contracts/task.js';
import type { Manifest } from '../../packages/contracts/task.js';
import { transaction } from '../../packages/database/connection.js';
import { signPreview } from '../../packages/preview/grants.js';
import type { BlobStore } from '../../packages/storage/store.js';
import { stageTemplate } from '../../packages/storage/template.js';
import { assetFields, assetTypes } from './assets.js';
import type { AssetRow } from './assets.js';
import { fail } from './auth.js';
import type { registerAuth } from './auth.js';

const ids = z.object({ id: z.uuid() });
const revisionIds = ids.extend({ rev: z.uuid() });
const label = z.strictObject({ name: z.string().trim().min(1).max(120) });
const sourceExtensions = ['.html', '.css', '.js'];
const sourcePath = pathSchema.refine(path => sourceExtensions.includes(extname(path)) && !path.split('/').includes('__ponta_runtime.js'));
const base = z.strictObject({ baseRevisionId: z.uuid() });
const changes = base.extend({ files: z.record(sourcePath, z.string().max(512_000)), assets: z.record(pathSchema, z.uuid()) });
const projectColumns = 'id,name,workspace_id AS "workspaceId",current_revision_id AS "currentRevisionId"';
interface Project { id: string; name: string; workspaceId: string; currentRevisionId: string }
interface Revision { id: string; createdAt: Date; source: string; manifest: Manifest }

export async function registerProjects(app: FastifyInstance, db: Pool, store: BlobStore, auth: ReturnType<typeof registerAuth>, preview: { origin: string; key: string }) {
  const template = await stageTemplate(store);
  const fixed = template.files.filter(file => !sourceExtensions.includes(extname(file.path)) || file.path === 'gsap.min.js');
  async function project(request: FastifyRequest, id: string, write = false) {
    await auth.session(request);
    const row = (await db.query<Project>(`SELECT ${projectColumns} FROM projects WHERE id=$1 AND deleted_at IS NULL`, [id])).rows[0];
    if (!row) fail(404, 'NOT_FOUND', 'Project not found');
    await auth.workspace(request, write, row.workspaceId);
    return row;
  }
  async function fetchRevision(p: Project, revisionId: string) {
    const result = (await db.query<Revision>('SELECT id,created_at AS "createdAt",source,manifest FROM revisions WHERE project_id=$1 AND id=$2', [p.id, revisionId])).rows[0];
    if (!result) fail(404, 'NOT_FOUND', 'Revision not found');
    return result;
  }
  async function revision(request: FastifyRequest, projectId: string, revisionId: string) {
    const p = await project(request, projectId);
    return { workspaceId: p.workspaceId, manifest: (await fetchRevision(p, revisionId)).manifest };
  }
  async function revisionAssets(id: string) {
    const { rows } = await db.query<{ path: string; asset_id: string }>('SELECT path,asset_id FROM revision_assets WHERE revision_id=$1', [id]);
    return Object.fromEntries(rows.map(row => [row.path, row.asset_id]));
  }
  async function commit(p: Project, authorId: string, baseRevisionId: string, manifest: Manifest, source: 'editor' | 'restore', assets: Record<string, string>) {
    return transaction(db, async transaction => {
      const row = (await transaction.query<Project>(`SELECT ${projectColumns} FROM projects WHERE id=$1 AND deleted_at IS NULL FOR UPDATE`, [p.id])).rows[0];
      if (!row) fail(404, 'NOT_FOUND', 'Project not found');
      if (row.currentRevisionId !== baseRevisionId) fail(409, 'STALE_REVISION', 'The current revision has changed');
      const result = (await transaction.query<{ id: string }>('INSERT INTO revisions(project_id,parent_id,manifest,author_id,source) VALUES($1,$2,$3,$4,$5) RETURNING id',
        [p.id, baseRevisionId, JSON.stringify(manifest), authorId, source])).rows[0]!;
      for (const [path, asset] of Object.entries(assets)) {
        const insert = await transaction.query('INSERT INTO revision_assets(revision_id,asset_id,path) SELECT $1,id,$2 FROM assets WHERE id=$3 AND workspace_id=$4', [result.id, path, asset, p.workspaceId]);
        if (!insert.rowCount) fail(409, 'ASSET_UNAVAILABLE', 'Asset unavailable');
      }
      await transaction.query('UPDATE projects SET current_revision_id=$2,updated_at=now() WHERE id=$1', [p.id, result.id]);
      await transaction.query('INSERT INTO audit_events(workspace_id,actor_id,action,target_id) VALUES($1,$2,$3,$4)', [p.workspaceId, authorId, `revision.${source}`, result.id]);
      return result;
    });
  }
  app.get('/api/v1/projects', async request => {
    const workspace = await auth.workspace(request, false);
    return (await db.query(`SELECT ${projectColumns} FROM projects WHERE workspace_id=$1 AND deleted_at IS NULL ORDER BY updated_at DESC,id DESC LIMIT 100`, [workspace])).rows;
  });
  app.post('/api/v1/projects', async (request, reply) => {
    await auth.checkCsrf(request);
    const workspace = await auth.workspace(request, true);
    const { user } = await auth.session(request);
    const { name } = label.parse(request.body);
    const project = await transaction(db, async tx => {
      const { id } = (await tx.query<{ id: string }>('INSERT INTO projects(workspace_id,name) VALUES($1,$2) RETURNING id', [workspace, name])).rows[0]!;
      const rev = (await tx.query<{ id: string }>("INSERT INTO revisions(project_id,manifest,author_id,source) VALUES($1,$2,$3,'template') RETURNING id",
        [id, JSON.stringify(template), user.id])).rows[0]!;
      return (await tx.query(`UPDATE projects SET current_revision_id=$2 WHERE id=$1 RETURNING ${projectColumns}`, [id, rev.id])).rows[0];
    });
    return reply.code(201).send(project);
  });
  app.get('/api/v1/projects/:id', request => project(request, ids.parse(request.params).id));
  app.patch('/api/v1/projects/:id', async request => {
    await auth.checkCsrf(request);
    const p = await project(request, ids.parse(request.params).id, true);
    const { name } = label.parse(request.body);
    return (await db.query(`UPDATE projects SET name=$2,updated_at=now() WHERE id=$1 AND deleted_at IS NULL RETURNING ${projectColumns}`, [p.id, name])).rows[0];
  });
  app.delete('/api/v1/projects/:id', async (request, reply) => {
    await auth.checkCsrf(request);
    const p = await project(request, ids.parse(request.params).id, true);
    await db.query('UPDATE projects SET deleted_at=now() WHERE id=$1 AND deleted_at IS NULL', [p.id]);
    return reply.code(204).send();
  });
  app.get('/api/v1/projects/:id/revisions', async request => {
    const p = await project(request, ids.parse(request.params).id);
    return (await db.query('SELECT id,created_at AS "createdAt",source FROM revisions WHERE project_id=$1 ORDER BY created_at DESC,id DESC LIMIT 100', [p.id])).rows;
  });
  app.get('/api/v1/projects/:id/revisions/:rev', async request => {
    const { id, rev } = revisionIds.parse(request.params);
    const p = await project(request, id);
    const r = await fetchRevision(p, rev);
    const editable = r.manifest.files.filter(entry => sourceExtensions.includes(extname(entry.path)) && entry.path !== 'gsap.min.js');
    const files = Object.fromEntries(await Promise.all(editable.map(async entry => [entry.path, (await store.read(entry.sha256)).toString('utf8')])));
    return { ...r, files, assets: await revisionAssets(r.id) };
  });
  app.post('/api/v1/projects/:id/revisions', async (request, reply) => {
    await auth.checkCsrf(request);
    const { user } = await auth.session(request);
    const p = await project(request, ids.parse(request.params).id, true);
    const { files, assets, baseRevisionId } = changes.parse(request.body);
    if (p.currentRevisionId !== baseRevisionId) fail(409, 'STALE_REVISION', 'The current revision has changed');
    if (!files['index.html']?.trim() || Object.keys(files).length + Object.keys(assets).length + fixed.length > 128 || 'gsap.min.js' in files) {
      fail(422, 'INVALID_COMPOSITION', 'The bundle must have an editable index.html within the file limit');
    }
    const assetRows = (await db.query<AssetRow>(`SELECT ${assetFields} FROM assets WHERE workspace_id=$1 AND id=ANY($2::uuid[])`, [p.workspaceId, Object.values(assets)])).rows;
    const refs = Object.entries(assets).map(([path, id]) => {
      const asset = assetRows.find(row => row.id === id);
      if (!asset || !assetTypes.get(asset.mimeType)?.includes(extname(path).toLowerCase())) fail(422, 'ASSET_UNAVAILABLE', 'Asset or matching logical extension unavailable');
      return { path, sha256: asset.sha256, bytes: asset.bytes };
    });
    try {
      const paths = new Set([...Object.keys(files), ...fixed.map(file => file.path), ...refs.map(file => file.path)]);
      for (const [path, source] of Object.entries(files)) if (path.endsWith('.html')) inspectComposition(source, path, paths);
    } catch { fail(422, 'INVALID_COMPOSITION', 'Composition timing, dimensions, IDs or local dependencies are invalid'); }
    const entries = await Promise.all(Object.entries(files).map(async ([path, text]) => ({ path, ...await store.put(Buffer.from(text)) })));
    let manifest;
    try { manifest = createManifest([...fixed, ...entries, ...refs]); }
    catch { fail(422, 'INVALID_COMPOSITION', 'The bundle contains conflicting paths'); }
    if (manifest.files.reduce((size, file) => size + file.bytes, 0) > 256 * 1024 * 1024) fail(413, 'BUNDLE_TOO_LARGE', 'Bundle exceeds size limit');
    return reply.code(201).send(await commit(p, user.id, baseRevisionId, manifest, 'editor', assets));
  });
  app.post('/api/v1/projects/:id/revisions/:rev/restore', async (request, reply) => {
    await auth.checkCsrf(request);
    const { user } = await auth.session(request);
    const { id, rev } = revisionIds.parse(request.params);
    const p = await project(request, id, true);
    const r = await fetchRevision(p, rev);
    return reply.code(201).send(await commit(p, user.id, base.parse(request.body).baseRevisionId, r.manifest, 'restore', await revisionAssets(r.id)));
  });
  app.post('/api/v1/projects/:id/preview', async request => {
    await auth.checkCsrf(request);
    const p = await project(request, ids.parse(request.params).id);
    const { revisionId } = z.strictObject({ revisionId: z.uuid() }).parse(request.body);
    const r = await fetchRevision(p, revisionId);
    return { url: `${preview.origin}/preview/${await signPreview(preview.key, r.manifest, store)}/` };
  });
  app.get('/api/v1/projects/:id/export', async (request, reply) => {
    const p = await project(request, ids.parse(request.params).id);
    const query = z.object({ revisionId: z.uuid().optional() }).parse(request.query);
    const r = await fetchRevision(p, query.revisionId ?? p.currentRevisionId);
    const zip = new ZipFile();
    const output = new PassThrough();
    zip.on('error', error => output.destroy(error));
    zip.outputStream.pipe(output);
    for (const f of r.manifest.files) zip.addReadStreamLazy(f.path, { size: f.bytes }, callback => callback(null, store.open(f.sha256)));
    zip.end();
    return reply.headers({ 'Content-Type': 'application/zip', 'Content-Disposition': `attachment; filename="ponta-${p.id}.zip"`,
      'X-Content-Type-Options': 'nosniff' }).send(output);
  });
  return revision;
}
