CREATE TABLE projects (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  current_revision_id TEXT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE revisions (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  parent_id TEXT NULL,
  manifest TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('template', 'editor', 'restore', 'ai')),
  created_at INTEGER NOT NULL
);
CREATE INDEX revisions_project_created ON revisions(project_id, created_at DESC, id DESC);

CREATE TABLE assets (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  mime_type TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  bytes INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE revision_assets (
  revision_id TEXT NOT NULL REFERENCES revisions(id) ON DELETE CASCADE,
  asset_id TEXT NOT NULL REFERENCES assets(id),
  path TEXT NOT NULL,
  PRIMARY KEY (revision_id, path)
);

CREATE TABLE providers (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('claude_api', 'anthropic_gateway')),
  label TEXT NOT NULL,
  model TEXT NOT NULL,
  base_url TEXT NULL,
  auth_header TEXT NOT NULL DEFAULT 'x-api-key' CHECK (auth_header IN ('x-api-key', 'bearer')),
  sealed_secret TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1,
  config_version INTEGER NOT NULL DEFAULT 1,
  verified_version INTEGER NULL,
  last_test_code TEXT NULL,
  created_at INTEGER,
  updated_at INTEGER,
  CHECK ((kind = 'claude_api' AND base_url IS NULL AND auth_header = 'x-api-key')
      OR (kind = 'anthropic_gateway' AND base_url IS NOT NULL)),
  CHECK (enabled = 1 OR verified_version IS NULL)
);

CREATE TABLE provider_default (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  provider_id TEXT NOT NULL REFERENCES providers(id)
);

CREATE TABLE ai_runs (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  base_revision_id TEXT NOT NULL,
  provider_id TEXT NULL,
  provider_version INTEGER NULL,
  provider_snapshot TEXT NULL,
  prompt TEXT NOT NULL CHECK (length(CAST(prompt AS BLOB)) BETWEEN 1 AND 8192),
  idempotency_key TEXT NOT NULL UNIQUE,
  request_hash TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'cancelling', 'succeeded', 'failed', 'cancelled')),
  phase TEXT NOT NULL DEFAULT 'queued' CHECK (phase IN ('queued', 'editing', 'validating', 'done')),
  sequence INTEGER NOT NULL DEFAULT 0,
  candidate_id TEXT NULL,
  applied_revision_id TEXT NULL,
  usage TEXT NULL,
  error_code TEXT NULL,
  error_detail TEXT NULL,
  created_at INTEGER NOT NULL,
  started_at INTEGER NULL,
  finished_at INTEGER NULL,
  deadline_at INTEGER NULL
);
CREATE INDEX ai_runs_project_created ON ai_runs(project_id, created_at DESC, id DESC);
CREATE UNIQUE INDEX ai_runs_one_active ON ai_runs((1)) WHERE state IN ('queued', 'running', 'cancelling');

CREATE TABLE ai_candidates (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES ai_runs(id) ON DELETE CASCADE,
  manifest TEXT NOT NULL,
  changes TEXT NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE render_jobs (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  revision_id TEXT NOT NULL,
  idempotency_key TEXT NOT NULL UNIQUE,
  request_hash TEXT NOT NULL,
  parameters TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'cancelling', 'succeeded', 'failed', 'cancelled')),
  phase TEXT NOT NULL DEFAULT 'queued' CHECK (phase IN ('queued', 'validating', 'rendering', 'verifying', 'publishing', 'done')),
  sequence INTEGER NOT NULL DEFAULT 0,
  attempt INTEGER NOT NULL DEFAULT 1,
  error_code TEXT NULL,
  error_detail TEXT NULL,
  output_hash TEXT NULL,
  output_bytes INTEGER NULL,
  output_duration_ms INTEGER NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  started_at INTEGER NULL,
  finished_at INTEGER NULL,
  deadline_at INTEGER NULL
);
CREATE INDEX render_jobs_project_created ON render_jobs(project_id, created_at DESC, id DESC);
CREATE UNIQUE INDEX render_jobs_one_active ON render_jobs(project_id) WHERE state IN ('queued', 'running', 'cancelling');

CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
