CREATE TABLE users (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  email text NOT NULL UNIQUE,
  password_hash text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE workspaces (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  name text NOT NULL,
  owner_id uuid NOT NULL REFERENCES users(id)
);
CREATE TABLE memberships (
  workspace_id uuid NOT NULL REFERENCES workspaces(id),
  user_id uuid NOT NULL REFERENCES users(id),
  role text NOT NULL CHECK(role IN ('owner','editor','viewer')),
  PRIMARY KEY (workspace_id,user_id)
);
CREATE TABLE sessions (
  token_hash text PRIMARY KEY,
  user_id uuid NOT NULL REFERENCES users(id),
  csrf_token text NOT NULL,
  expires_at timestamptz NOT NULL
);
CREATE INDEX sessions_user_idx ON sessions(user_id);
CREATE TABLE projects (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  workspace_id uuid NOT NULL REFERENCES workspaces(id),
  name text NOT NULL,
  current_revision_id uuid,
  deleted_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX projects_workspace_idx ON projects(workspace_id,created_at,id) WHERE deleted_at IS NULL;
CREATE TABLE revisions (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  project_id uuid NOT NULL REFERENCES projects(id),
  parent_id uuid REFERENCES revisions(id),
  manifest jsonb NOT NULL,
  author_id uuid NOT NULL REFERENCES users(id),
  source text NOT NULL CHECK(source IN ('template','editor','restore')),
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE(project_id,id)
);
ALTER TABLE projects ADD FOREIGN KEY(id,current_revision_id) REFERENCES revisions(project_id,id);
CREATE INDEX revisions_project_idx ON revisions(project_id,created_at,id);
CREATE TABLE assets (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  workspace_id uuid NOT NULL REFERENCES workspaces(id),
  name text NOT NULL,
  mime_type text NOT NULL,
  sha256 text NOT NULL CHECK(length(sha256)=64),
  bytes integer NOT NULL CHECK(bytes BETWEEN 1 AND 524288000),
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX assets_workspace_idx ON assets(workspace_id,created_at,id);
CREATE TABLE revision_assets (
  revision_id uuid NOT NULL REFERENCES revisions(id),
  asset_id uuid NOT NULL REFERENCES assets(id),
  path text NOT NULL,
  PRIMARY KEY(revision_id,path)
);
CREATE INDEX revision_assets_id_idx ON revision_assets(asset_id);
CREATE TABLE audit_events (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  workspace_id uuid REFERENCES workspaces(id),
  actor_id uuid REFERENCES users(id),
  action text NOT NULL,
  target_id uuid,
  created_at timestamptz NOT NULL DEFAULT now()
);
