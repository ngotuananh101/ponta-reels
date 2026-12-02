import { randomUUID } from 'node:crypto';
import type { Pool } from 'pg';
import { parseRenderTask, renderParameters, sha256 } from '../contracts/task.js';
import type { Manifest, RenderTask } from '../contracts/task.js';

export interface JobSnapshot {
  jobId: string;
  projectId: string;
  revisionId: string;
  workspaceId: string;
  state: 'queued' | 'running' | 'cancelling' | 'cancelled' | 'succeeded' | 'failed';
  phase: 'validating' | 'rendering' | 'verifying' | 'publishing' | null;
  progress: null;
  attempt: number;
  sequence: number;
  errorCode: string | null;
}

const projection = `id AS "jobId", project_id AS "projectId", workspace_id AS "workspaceId", revision_id AS "revisionId",
  state, phase, NULL AS progress, attempt, sequence, error_code AS "errorCode"`;
export const renderQueueName = 'ponta-local-render-v1';
export const attemptLimitMs = 900_000;

export class RenderConflict extends Error {
  constructor(readonly code: 'IDEMPOTENCY_CONFLICT' | 'WORKSPACE_BUSY') { super(code); }
}

export class RenderJobs {
  constructor(private readonly db: Pool) {}

  async enqueue(scope: { workspaceId: string; projectId: string; revisionId: string }, manifest: Manifest, options: unknown, idempotencyKey: string) {
    const parameters = renderParameters.parse(options);
    const requestHash = sha256(JSON.stringify([scope.projectId, scope.revisionId, parameters.format, parameters.fps, parameters.quality]));
    const task: RenderTask = parseRenderTask({ ...scope, schemaVersion: 1, executorVersion: 'hyperframes-0.10.7', taskType: 'video.render',
      taskId: randomUUID(), input: manifest, parameters, output: { path: 'video.mp4', maxBytes: 268_435_456 },
      resources: { maxDurationSeconds: 120, maxPixels: 2_073_600 }, policy: { mode: 'local-only', network: false },
      attempt: 1, deadline: new Date(Date.now() + attemptLimitMs).toISOString(), idempotencyKey });
    const db = await this.db.connect();
    try {
      await db.query('BEGIN');
      // A workspace row lock serializes idempotency and active-limit checks, not worker claims.
      await db.query('SELECT id FROM workspaces WHERE id = $1 FOR UPDATE', [scope.workspaceId]);
      const existing = (await db.query<{ jobId: string; state: JobSnapshot['state']; request_hash: string }>(
        'SELECT id AS "jobId", state, request_hash FROM jobs WHERE workspace_id=$1 AND idempotency_key=$2', [scope.workspaceId, idempotencyKey])).rows[0];
      if (existing) {
        if (existing.request_hash !== requestHash) throw new RenderConflict('IDEMPOTENCY_CONFLICT');
        await db.query('COMMIT');
        return { jobId: existing.jobId, state: existing.state };
      }
      const active = await db.query("SELECT 1 FROM jobs WHERE workspace_id=$1 AND state IN ('queued','running','cancelling')", [scope.workspaceId]);
      if (active.rowCount) throw new RenderConflict('WORKSPACE_BUSY');
      await db.query('INSERT INTO jobs (id, workspace_id, project_id, revision_id, idempotency_key, request_hash, envelope) VALUES ($1,$2,$3,$4,$5,$6,$7)',
        [task.taskId, scope.workspaceId, scope.projectId, scope.revisionId, idempotencyKey, requestHash, JSON.stringify(task)]);
      await db.query('INSERT INTO render_outbox(job_id, attempt) VALUES($1,1)', [task.taskId]);
      await db.query('COMMIT');
      return { jobId: task.taskId, state: 'queued' as const };
    } catch (error) {
      await db.query('ROLLBACK');
      throw error;
    } finally { db.release(); }
  }

  async snapshot(id: string) {
    return (await this.db.query<JobSnapshot>(`SELECT ${projection} FROM jobs WHERE id=$1`, [id])).rows[0];
  }

  async list(workspaceId: string) {
    return (await this.db.query<JobSnapshot>(`SELECT ${projection} FROM jobs WHERE workspace_id=$1 ORDER BY created_at DESC,id DESC LIMIT 100`, [workspaceId])).rows;
  }

  async cancel(id: string) {
    return (await this.db.query<JobSnapshot>(`UPDATE jobs SET state=CASE state WHEN 'queued' THEN 'cancelled' ELSE 'cancelling' END,
      sequence=sequence+1, updated_at=now() WHERE id=$1 AND state IN ('queued','running') RETURNING ${projection}`, [id])).rows[0] ?? this.snapshot(id);
  }

  async output(id: string) {
    return (await this.db.query<{ output_hash: string; output_bytes: number }>(
      "SELECT output_hash,output_bytes FROM jobs WHERE id=$1 AND state='succeeded'", [id])).rows[0];
  }

  async dispatchable() {
    // Revisit delivered hints to recover a Redis reset without rewriting the authoritative job.
    return (await this.db.query<{ id: string; attempt: number }>(`SELECT j.id,j.attempt FROM jobs j JOIN render_outbox o ON j.id=o.job_id
      WHERE j.state='queued' AND j.attempt=o.attempt AND (o.dispatched_at IS NULL OR o.dispatched_at < now()-interval '10 seconds')
      ORDER BY j.created_at LIMIT 100`)).rows;
  }

  async dispatched(id: string, attempt: number) {
    await this.db.query('UPDATE render_outbox SET dispatched_at=now() WHERE job_id=$1 AND attempt=$2', [id, attempt]);
  }

  async claim(id: string, attempt: number): Promise<RenderTask | undefined> {
    const deadline = new Date(Date.now() + attemptLimitMs).toISOString();
    const { rows } = await this.db.query<{ envelope: unknown }>(`UPDATE jobs SET state='running',phase='validating',sequence=sequence+1,
      heartbeat_at=now(),updated_at=now(),envelope=jsonb_set(jsonb_set(envelope,'{deadline}',to_jsonb($3::text)),'{attempt}',to_jsonb(attempt))
      WHERE id=$1 AND attempt=$2 AND state='queued' RETURNING envelope`, [id, attempt, deadline]);
    return rows[0] && parseRenderTask(rows[0].envelope);
  }

  async heartbeat(task: RenderTask): Promise<boolean> {
    const result = await this.db.query("UPDATE jobs SET heartbeat_at=now() WHERE id=$1 AND attempt=$2 AND state='running'", [task.taskId, task.attempt]);
    return result.rowCount === 1;
  }

  async phase(task: RenderTask, phase: NonNullable<JobSnapshot['phase']>) {
    await this.db.query(`UPDATE jobs SET phase=$3,sequence=sequence+1,updated_at=now()
      WHERE id=$1 AND attempt=$2 AND state='running' AND phase IS DISTINCT FROM $3`, [task.taskId, task.attempt, phase]);
  }

  async succeed(task: RenderTask, artifact: { sha256: string; bytes: number; durationMs: number }) {
    const result = await this.db.query(`UPDATE jobs SET state='succeeded',sequence=sequence+1,updated_at=now(),output_hash=$3,
      output_bytes=$4,duration_ms=$5 WHERE id=$1 AND attempt=$2 AND state='running'`,
    [task.taskId, task.attempt, artifact.sha256, artifact.bytes, artifact.durationMs]);
    return result.rowCount === 1;
  }

  async finishWithoutOutput(task: RenderTask, errorCode: string) {
    await this.db.query(`UPDATE jobs SET state=CASE state WHEN 'cancelling' THEN 'cancelled' ELSE 'failed' END,
      error_code=CASE state WHEN 'cancelling' THEN NULL ELSE $3 END,sequence=sequence+1,updated_at=now()
      WHERE id=$1 AND attempt=$2 AND state IN ('running','cancelling')`, [task.taskId, task.attempt, errorCode]);
  }

  async recoverStalled() {
    await this.db.query(`WITH recovered AS (
      UPDATE jobs SET state=CASE WHEN state='cancelling' THEN 'cancelled' WHEN attempt=1 THEN 'queued' ELSE 'failed' END,
        error_code=CASE WHEN state='running' AND attempt=2 THEN 'EXECUTOR_LOST' ELSE NULL END,
        attempt=CASE WHEN state='running' AND attempt=1 THEN 2 ELSE attempt END,
        phase=NULL,sequence=sequence+1,updated_at=now(),heartbeat_at=NULL
      WHERE state IN ('running','cancelling') AND heartbeat_at < now()-interval '25 seconds' RETURNING id,attempt,state
    ) INSERT INTO render_outbox(job_id,attempt) SELECT id,attempt FROM recovered WHERE state='queued'
      ON CONFLICT (job_id) DO UPDATE SET attempt=EXCLUDED.attempt,dispatched_at=NULL`);
  }
}
