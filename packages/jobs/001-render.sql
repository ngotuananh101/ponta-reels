CREATE TABLE IF NOT EXISTS jobs (
  id uuid PRIMARY KEY,
  workspace_id uuid NOT NULL REFERENCES workspaces(id),
  project_id uuid NOT NULL REFERENCES projects(id),
  revision_id uuid NOT NULL REFERENCES revisions(id),
  idempotency_key text NOT NULL,
  request_hash text NOT NULL CHECK (length(request_hash) = 64),
  envelope jsonb NOT NULL,
  state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','running','cancelling','cancelled','succeeded','failed')),
  attempt integer NOT NULL DEFAULT 1 CHECK (attempt BETWEEN 1 AND 2),
  sequence integer NOT NULL DEFAULT 1,
  phase text CHECK (phase IN ('validating','rendering','verifying','publishing')),
  error_code text,
  output_hash text,
  output_bytes integer,
  duration_ms integer,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  heartbeat_at timestamptz,
  UNIQUE (workspace_id, idempotency_key),
  CHECK ((state = 'succeeded') = (output_hash IS NOT NULL AND output_bytes IS NOT NULL AND duration_ms IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS jobs_dispatch_idx ON jobs(state, updated_at);
CREATE INDEX IF NOT EXISTS jobs_workspace_idx ON jobs(workspace_id, created_at DESC, id DESC);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_one_active_per_workspace ON jobs(workspace_id) WHERE state IN ('queued','running','cancelling');
CREATE TABLE IF NOT EXISTS render_outbox (
  job_id uuid PRIMARY KEY REFERENCES jobs(id),
  attempt integer NOT NULL,
  dispatched_at timestamptz
);
