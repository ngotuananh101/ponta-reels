# Ponta Studio — Software Architecture & Implementation Specification

**Version:** 2.0 | **Status:** M0 completed (operator reported); resume at M1 | **Date:** 2026-12-02

## 0. Instructions for the coding agent

Build a self-hosted, provider-agnostic AI-assisted video studio on top of HyperFrames with optional distributed CPU/GPU execution.

**Continuation directive:** M0 is reported complete by the operator. Preserve the existing repository, lockfile, working fixtures, migrations and ADRs. Read `IMPLEMENTATION_STATUS.md`, inspect existing code and run relevant regression checks. Do not recreate the foundation or repeat M0. Record any specific missing evidence or incompatibility and fix only blocking regressions. Start M1, not M3/M4; the new compute contract is an additive change. Existing working implementation choices take precedence over illustrative paths in this document unless a documented ADR justifies migration. Treat this document as the implementation contract, not as a claim that features already exist. Implement milestones sequentially; each milestone must pass its acceptance criteria before moving on. Keep the application runnable after every milestone. Record deviations and rationale in `docs/adr/`.

Before implementation, inspect the official HyperFrames documentation and installed package exports. Pin mutually compatible versions of HyperFrames CLI, Player and SDK in the lockfile. Verify Node requirements, browser setup, FFmpeg, CLI flags and SDK methods with a real fixture. Do not invent APIs, use unpinned `npx` in production, or fork the rendering engine. If an upstream feature is missing, isolate the workaround in an adapter and document it.

Deliver working code, migrations, tests, Docker Compose, `.env.example`, sample project, README, deployment and troubleshooting instructions. No fake rendering, fake AI results, placeholder buttons or hard-coded credentials in accepted milestones. Mock providers are allowed only for explicitly labelled development/test fixtures.

## 1. Product goals

- Create videos from prompts, templates or manually authored HTML/CSS/JS; edit, preview and export them.
- Provider-neutral: no mandatory Claude Code, Claude subscription, hosted HyperFrames account or paid AI service. Manual editing and rendering work without AI credentials.
- User-configurable OpenAI-compatible endpoint, model and key, including local Ollama/LM Studio; optional native provider adapters later.
- Native HyperFrames project portability: export a complete composition bundle with assets; render independently of this app.
- Optional remote CPU/GPU execution, including interactive notebook batch execution; no GPU or external notebook required for manual rendering.
- Self-hosted, multi-user-ready, production-safe by default; single-node Docker Compose first.
- UI supports Vietnamese and English; default locale vi-VN; timestamps stored UTC.

### Non-goals for initial release

Do not build a full CapCut clone, arbitrary HTML-to-WYSIWYG conversion, frame-sharded rendering cluster, real-time collaborative editing, billing, social publishing or model training. Do not claim that arbitrary AI-generated JS is fully editable through a visual timeline. Advanced compositions remain code-editable.

## 2. Stack and architectural decisions

| Layer | Selection |
|---|---|
| Monorepo | pnpm workspaces, TypeScript strict, Node.js 22+ (pin supported LTS after compatibility test) |
| Web | React, Vite, Tailwind CSS, shadcn/ui, Zustand, TanStack Query, React Router, Monaco |
| API | Fastify, Zod, OpenAPI, structured Pino logs |
| Database | PostgreSQL, Drizzle ORM, checked-in migrations |
| Jobs | PostgreSQL authoritative jobs and leases; BullMQ + Redis for trusted local dispatch and reconciliation (no eviction) |
| Remote compute | Outbound HTTPS worker protocol, TypeScript and Python SDKs; interactive notebooks plus authorized dedicated workers |
| Storage | Local filesystem adapter first; S3-compatible adapter later |
| AI | Provider interfaces; OpenAI-compatible HTTP adapter first; optional Vercel AI SDK behind adapter |
| Video | HyperFrames Player + SDK where compatible, CLI render worker, Chromium, FFmpeg/ffprobe |
| Realtime | Authenticated SSE with reconnect and polling fallback |
| Test | Vitest, Playwright, real render smoke test, integration tests with PostgreSQL/Redis |
| Deploy | Docker Compose, reverse proxy TLS; no direct public worker or DB ports |

PostgreSQL and Redis are selected over SQLite/in-process jobs for durable jobs, concurrency and later multi-user deployment. A single-machine install is still supported. No dependency on external realtime services.

```mermaid
flowchart TD
  B[Browser: React Studio] -->|HTTPS REST / SSE| A[Fastify API]
  B -->|sandboxed iframe| P[Isolated preview origin]
  A --> D[(PostgreSQL)]
  A --> S[(Artifact storage)]
  P -->|scoped read-only access| S
  A --> Q[(Redis / BullMQ)]
  Q --> AI[AI worker]
  AI --> L[Configured LLM endpoint]
  AI --> S
  Q --> R[Render orchestrator]
  R --> X[Isolated render executor]
  X -->|HyperFrames CLI / Chromium / FFmpeg| O[Video artifact]
  O --> S
  R --> D
  AI --> D
  A --> C[Compute scheduler and lease API]
  C --> D
  N[Interactive notebooks / authorized remote workers] -->|Outbound HTTPS| C
  N -->|Scoped artifact transfers| S
  A -->|job updates| B
```

**Trust boundaries:** Browser editor, preview origin, API, AI worker and untrusted render executor are distinct security boundaries. The executor must not receive database, Redis, AI or storage master credentials. A queue consumer is trusted orchestration code, not the sandbox itself.

## 3. Repository layout

```text
ponta-studio/
  apps/
    web/src/{features,components,routes,lib,i18n}
    api/src/{modules,plugins,middleware}
    worker/src/{ai,render,jobs}
    preview/src/
  packages/
    contracts/          # Zod schemas, API DTOs, event types
    domain/             # entities, rules, use cases; no framework deps
    database/           # Drizzle schema and migrations
    composition/        # inspect, validate, edit, serialize native source
    hyperframes/        # version-specific player/SDK/CLI adapters
    providers/          # LLM, TTS, image, video, transcription interfaces
    storage/            # safe artifact operations
    security/           # policy, URL validation, redaction
    config/             # typed env parsing
    worker-protocol/    # versioned JSON Schema and generated contracts
    worker-sdk-js/      # remote worker client and executor registry
  python/ponta-worker/  # Python SDK, hardware probes, executors
  notebooks/            # Colab, Kaggle and local Jupyter batch notebooks
  fixtures/demo/
  infra/{docker,proxy}/
  docs/{adr,api,security,operations}/
  tests/{integration,e2e,render}/
  docker-compose.yml
  .env.example
  pnpm-workspace.yaml
  README.md
  ARCHITECTURE.md
```

Dependency direction: web uses contracts and browser-safe adapters only; API and workers use domain and adapters; domain never imports Fastify, BullMQ or database implementations. No server secrets in client packages. No service imports from another app.

## 4. Core model and persistence

Use UUID primary keys, foreign keys, explicit owner/workspace scoping, UTC timestamps and transactions. Suggested schema:

| Table | Important fields |
|---|---|
| users | id, email, passwordHash, status, createdAt |
| workspaces | id, name, ownerId |
| memberships | workspaceId, userId, role (owner/editor/viewer) |
| sessions | tokenHash, userId, expiresAt, revokedAt |
| projects | id, workspaceId, name, currentRevisionId, status, createdAt, updatedAt |
| revisions | id, projectId, parentId, manifestKey, contentHash, authorId, source, createdAt |
| assets | id, workspaceId, storageKey, sha256, mimeType, size, durationMs, width, height |
| revision_assets | revisionId, assetId, logicalPath |
| provider_configs | id, workspaceId, kind, adapter, baseUrl, model, encryptedSecret, settingsJson |
| jobs | id, workspaceId, projectId, revisionId, type, state, progress, attempts, errorCode, timestamps |
| renders | id, jobId, revisionId, optionsJson, outputKey, checksum, size, durationMs |
| ai_runs | id, jobId, providerId, model, usageJson, promptMetadata, resultRevisionId |
| outbox | id, topic, payloadJson, publishedAt, createdAt |
| audit_events | id, workspaceId, actorId, action, targetId, metadataJson, createdAt |

Use unique constraints for memberships, logical paths within revision and idempotency keys within workspace/operation. Index job states, project workspace and revision project. Enforce that all related resources belong to the same workspace. Never store raw API keys in logs, AI history, export bundles or browser storage. Encrypt provider secrets at rest with authenticated encryption and key version; master key is a deployment secret, not stored in DB.

### Source of truth

Native composition files are canonical for video content. Database stores metadata and immutable revision pointers. Timeline JSON is a derived projection, never a competing editable source. Editor changes apply typed operations to canonical source; unsupported operations are read-only or code-only. Use optimistic concurrency (`baseRevisionId` / If-Match); stale updates return 409, not silent overwrite.

```text
bundle/
  index.html
  compositions/intro.html
  assets/logo.png
  styles/main.css
  scripts/animation.js
  project.json             # app metadata, not required by renderer
```

Each committed revision has a content-hashed manifest of normalized relative file paths, checksums and referenced assets. Commit files before atomically moving the DB revision pointer. Garbage collect orphaned blobs after a grace period. Render always uses an immutable revision snapshot, never the mutable working tree. Undo/redo is local typed edit history; restoring a saved revision creates a new revision.

## 5. HyperFrames integration contract

Upstream developer docs identify three useful surfaces: Player for playback, SDK for source edits, CLI for end-to-end rendering. Use these rather than low-level capture APIs initially.

- Composition roots declare ID, dimensions and finite timing; timed clips use native clip attributes; animated compositions obey the supported seekable runtime contract. Use native nested-composition conventions from the pinned release. Keep stable element IDs (`data-hf-id` if SDK supports it).
- Validate imports and AI output with the pinned CLI validation commands; run a preview readiness and render smoke test. Reject broken references, duplicate IDs, non-finite duration and unsupported file types.
- Player wrapper exposes load, play, pause, seek, duration/currentTime events and error state using verified upstream APIs. Do not reach into cross-origin iframe DOM. If Player isolation is insufficient, wrap it inside a separate preview-origin application and bridge via validated postMessage.
- SDK adapter exposes inspection and typed edits where supported (text, timing, track, asset, style). Test round-trip serialization and preservation of unknown attributes/scripts. Do not regex-rewrite arbitrary JavaScript.
- CLI adapter runs with fixed executable and validated arguments, `shell:false`, isolated working directory, bounded stdout/stderr, explicit timeout, exit-code handling and cancellation of the whole process tree. Use bundled binary, not a dynamic package download.

Illustrative command (verify against pinned CLI):

```bash
# cwd = immutable materialized project directory
hyperframes check
hyperframes render --output /output/video.mp4 --fps 30 --quality high
```

Use ffprobe to verify codec/container, dimensions, duration and output readability. MP4 first; other formats only after capability verification. Treat render output as complete only after successful upload/checksum and DB commit. Preview and render should use the same pinned runtime, assets and fonts.

## 6. Frontend specification

Routes: `/login`, `/projects`, `/projects/new`, `/projects/:id/editor`, `/assets`, `/templates`, `/renders`, `/settings/providers`, `/settings/workspace`.

Editor layout: top toolbar (project name, save, undo/redo, aspect ratio, export); left sidebar (scenes/assets/templates); central preview (fit/zoom, play/pause/seek); right dock (inspector, AI chat, code); bottom resizable timeline. Desktop-first with responsive project list; accessible keyboard controls, visible focus, loading/error/empty states, Vietnamese/English translations.

MVP supports create from template or prompt, source editor, preview, save revision and render. Phase 2 adds timeline tracks, scene ordering, drag/trim, snapping and property inspector only for inspectable clips. For arbitrary scripted animations show a `Code-only` capability indicator. Do not promise pixel-perfect WYSIWYG for arbitrary JS. Save indicator must reflect actual committed state; code edits validate before publish; unsaved changes warning.

Use React Query for server state, Zustand for ephemeral editor state, no duplicated persisted project state. Preview messages must validate exact sender origin, frame identity, schema and per-session nonce; do not expose API tokens to composition code.

## 7. AI and media providers

Separate interfaces by capability. LLM handles text/code generation, not rendering. TTS/image/video/transcription are independent optional adapters. MVP requires only OpenAI-compatible LLM and manual mode.

```ts
interface LlmProvider {
  capabilities(): Promise<{ streaming: boolean; structuredOutput: boolean }>;
  generate(request: GenerationRequest, signal: AbortSignal): Promise<GenerationResult>;
  stream(request: GenerationRequest, signal: AbortSignal): AsyncIterable<GenerationEvent>;
}
interface RenderEngine {
  validate(input: CompositionSnapshot): Promise<ValidationResult>;
  render(input: RenderRequest, signal: AbortSignal, onProgress: ProgressCallback): Promise<RenderArtifact>;
}
```

These are application-owned interfaces, not claimed HyperFrames SDK signatures. Define all referenced types in contracts/domain.

Provider settings: adapter, base URL, model ID, API key (optional for local), temperature, token budget, timeout, test connection. Support OpenAI-compatible chat endpoint with documented request mapping and streaming fallback. Do not assume all endpoints implement model listing or structured output. Native Gemini/Anthropic adapters later, never required.

### AI generation pipeline

1. User supplies prompt, project settings, brand constraints, optional asset references.
2. Resolve provider and capabilities server-side; load bounded project context and version-matched HyperFrames guidance. Preserve existing source when editing.
3. Generate plan/storyboard then structured file changes; schema-validate response. Do not give model unrestricted shell, network or filesystem access.
4. Validate relative paths, file types, sizes and asset references; write only to isolated staging. Reject traversal, symlinks and unsupported executable files.
5. Run composition checks in isolated executor. Optionally retry repair twice with sanitized diagnostics; respect total token/time budget.
6. Persist candidate revision, show diff/preview, require user apply. If base revision changed, return conflict and allow regenerate or explicit merge.
7. Track provider usage if reported, latency, error codes and run ID; do not fabricate token or cost metrics.

Future media pipeline: storyboard -> image/video/TTS -> timed composition -> subtitles -> render. Adapters for ComfyUI, local Whisper, Kokoro/other TTS and external providers must have capability probes, cancellation, asset validation and per-provider quotas. Vietnamese voice support requires actual test, not assumption. Manual uploads remain usable without providers.

## 8. API contract

Prefix `/api/v1`. JSON unless multipart/download/SSE. Use Zod validation and generate OpenAPI. Errors: `{error:{code,message,requestId,details?}}`; no internal paths or stack traces in response. Pagination with bounded limit and cursor. Use cookie session authentication (HttpOnly, Secure in production, SameSite) and CSRF protection for mutating requests. Bootstrap first owner through explicit CLI/env workflow; no public default password.

| Method / path | Purpose |
|---|---|
| POST /auth/login, /auth/logout | Create/revoke session |
| GET /auth/me | Current user and workspace memberships |
| GET, POST /projects | List/create project |
| GET, PATCH, DELETE /projects/:id | Read/update/soft-delete |
| GET, POST /projects/:id/revisions | History/commit source with baseRevisionId |
| GET /projects/:id/revisions/:rev | Manifest and metadata |
| POST /projects/:id/revisions/:rev/restore | Restore as new revision |
| POST /projects/:id/preview | Mint short-lived scoped preview URL |
| POST /projects/:id/ai-runs | Queue generation/edit against base revision |
| POST /projects/:id/ai-runs/:run/apply | Apply validated candidate revision |
| GET, POST /assets | List/upload multipart assets |
| GET /assets/:id/download | Authorized streamed download |
| DELETE /assets/:id | Delete only when unreferenced or mark pending |
| GET, POST /providers | List masked configs/create config |
| PATCH, DELETE /providers/:id | Update/delete config |
| POST /providers/:id/test | Test configured endpoint with bounded request |
| POST /projects/:id/renders | Queue render for explicit revision/options |
| GET /jobs/:id | State and progress |
| GET /jobs/:id/events | Authenticated SSE |
| POST /jobs/:id/cancel | Cancel requested job |
| GET /renders/:id/download | Authorized artifact download |
| GET /projects/:id/export | Portable source bundle ZIP |
| GET /health/live, /health/ready | Minimal operational probes |

Example render request: `{ "revisionId":"uuid", "format":"mp4", "fps":30, "quality":"high" }`. Response 202: `{ "jobId":"uuid", "state":"queued" }`. Require Idempotency-Key for enqueue endpoints; conflicting payload with same key returns 409. Authorization on every object and SSE reconnect, never trust workspace ID from client alone.

## 9. Queue, rendering and recovery

Job states: `queued -> running -> succeeded | failed | cancelled`; `running -> cancelling -> cancelled`; transient failure may return to queued with incremented attempt. Persist authoritative job status in DB; BullMQ handles dispatch. Use transactional outbox + deterministic job IDs + reconciliation to recover DB/Redis dual-write failures. Workers must be idempotent and use conditional state transitions; duplicate delivery must not double publish. No automatic retry of billable AI call with uncertain outcome unless provider idempotency is known; render retry at most once on transient infrastructure failures. Validate terminal state races with cancellation.

Render flow: authorize and snapshot -> enqueue -> materialize bundle -> validate -> isolated render -> verify output -> publish artifact -> commit result -> clean temp files. A cancelled render never becomes publicly downloadable. Progress is monotonic per attempt, phase-based when CLI does not expose reliable numeric progress; label unknown progress rather than fabricate percentages. SSE event contains jobId, state, phase, progress or null, attempt, sequence and sanitized message. Reconnect gets current DB snapshot; polling fallback.

Initial configurable policy (not benchmark): 1 concurrent render per node, 1 per workspace, 120 seconds video duration, 1080p, 30 fps, 500 MB per upload, 15-minute render timeout, 2-minute AI timeout, 10 GB workspace quota. Reject over-limit jobs before enqueue; enforce disk/CPU/RAM/PID/time limits in executor. Benchmark before increasing caps. Keep failed diagnostics bounded and redacted; cleanup temp files after success/failure/cancellation and periodic orphan sweeps.

## 9A. Distributed compute architecture (normative)

### Control plane and compute plane

The API, PostgreSQL, scheduler, artifact storage and Redis remain on the control plane. Local CPU rendering is the default and must work offline from remote compute. Dedicated GPU machines may run a connected worker; notebook environments use explicitly user-initiated finite batch execution by default. No public Redis, database, inbound notebook server or tunnel is required. No automatic notebook launch, quota circumvention, idle keepalive or unattended notebook daemon. Check platform terms at implementation and before release; if external job fetching is not permitted, use an exported job bundle and manual result import entirely within the notebook. Do not assume paid access removes restrictions. Do not promise availability, runtime duration or GPU allocation.

M1 introduces only the versioned task envelope, executor interface, immutable input manifest and local adapter; M3 implements leases and remote dispatch; M4 delivers notebook clients. Preserve existing local queue behavior via adapter. Do not run two independent schedulers that can claim the same job: PostgreSQL conditional claims are authoritative once remote dispatch is enabled; BullMQ messages are wakeups or local dispatch hints, not ownership grants.

### Task contract and persistence

Use versioned JSON Schema as the cross-language wire contract; generate TS and Python types and test shared fixtures. A task contains taskId, workspaceId (server derived), projectId, revisionId, taskType, schemaVersion, executorVersion, validated parameters, immutable input manifest with content hashes, resource requirements, execution policy, attempt, deadline and idempotency key. No arbitrary command strings, host paths, provider secrets or executable Python from job payloads. Executors are installed and allowlisted by the operator; native HTML/JS remains untrusted render input. Model identifiers must be allowlisted, pinned to revisions, and license-compatible; disable remote model code by default.

Add migrations in M3 for `compute_workers` (owner/workspace scope, mode, capability snapshot, lastSeen, revokedAt), `worker_credentials` (hashed token, scope, expiration), `task_attempts` (jobId, attempt, workerId, leaseId, fencingToken, expiresAt, deadline, state), and `task_artifacts` (attemptId, logicalPath, checksum, size, verified state). In M7 add `workflow_runs` and `workflow_steps` with immutable DAG definition and dependencies. Existing jobs remain the user-visible source of truth. Enforce uniqueness of attempt numbers, one active lease per task, and immutable artifact publication. Backfill existing jobs with local execution defaults without destroying data.

### Scheduling and lifecycle

Execution modes: local-only (default), hybrid, remote-only, manual-notebook. Match task type, executor/schema version, model, available CPU/RAM/VRAM, supported precision, GPU runtime, disk, concurrency and workspace policy before scoring. Prefer cached models among compatible workers; optionally rank by configured cost, speed or VRAM. Unknown cost/throughput is unknown, not zero. CPU fallback only if explicitly allowed and executor supports it; never silently substitute model or reduce quality. Show waiting-for-compatible-worker and actionable failure reasons. Manual notebook tasks require explicit user selection and cannot be claimed by automatic workers unless operator changes policy.

States: queued -> leased -> running -> succeeded/failed/cancelled; cancellation may pass through cancelling; lease expiry returns eligible jobs to queued or waiting for manual intervention. Atomic claim transaction uses row locking or compare-and-set; increment fencing token on each claim. All progress, renew, failure and completion requests must match active worker, attempt and fencing token. Expired or stale attempts cannot publish results. Renew only during actual active work; default dedicated worker heartbeat 15s, lease 90s (configurable), bounded total deadline. Interactive notebook may renew during a user-initiated task only where permitted; otherwise use a bounded manual batch lease. A dedicated-worker disconnect can be retried on a compatible worker; a notebook disconnect must not auto-start another notebook. Cancel is cooperative plus hard timeout for local processes; remote cancellation revokes publication even if remote process cannot be stopped immediately.

Retries: retain existing render retry limit (one transient retry); configurable media retry ceiling default 3, only for classified safe transient failures. Never automatically repeat uncertain billable provider calls. Progress is monotonic within an attempt, unknown when unmeasurable. Checkpoint at independently verifiable outputs (e.g. completed images), not arbitrary model state; resume only when executor/model/input hashes match. Duplicate complete requests return the prior result or conflict without republishing. Garbage collect abandoned attempt artifacts after retention.

### Worker API (proposed application endpoints)

All routes under `/api/v1/workers`; authenticated HTTPS, version negotiation, strict request schemas, bounded payloads, rate limits and audit logs.

| Method / path | Purpose |
|---|---|
| POST /register | Exchange short-lived single-use enrollment code for scoped credential |
| POST /heartbeat | Update capability snapshot and liveness for authorized connected worker |
| GET /jobs | List permitted eligible jobs for manual notebook selection |
| POST /jobs/claim | Claim selected job or next compatible job for connected workers |
| GET /jobs/:id/manifest | Get attempt-scoped inputs and transfer tickets |
| POST /jobs/:id/progress | Record phase/progress/checkpoint references |
| POST /jobs/:id/renew | Renew active lease subject to deadline |
| POST /jobs/:id/artifacts | Request bounded upload ticket for named output |
| POST /jobs/:id/complete | Verify artifacts and atomically publish result |
| POST /jobs/:id/fail | Record classified sanitized failure |
| GET /jobs/:id/status | Check cancellation and lease state |

Separate owner-only UI endpoints for enrollment, revoke, disable/drain, capabilities and execution preferences. Credential is workspace-scoped and task permissions limited; lease token is attempt-specific. Use TLS, token expiry/rotation, revocation and redacted logs. No master storage credentials in worker. Use short-lived signed object URLs or authenticated streaming endpoints for local storage; bind to exact object, size, method, attempt and expiration. Support resumable transfers where practical, validate SHA-256 and actual media with bounded probes before publication. Never trust remote worker to enforce security or report hardware honestly; only enroll trusted workers for confidential assets. Notebook providers can see inputs and outputs; require explicit consent for external processing. No patient/customer secrets by default. Do not expose worker tokens in notebooks, outputs, shared repositories or persisted browser storage. Use getpass or platform secrets.

### Executor SDKs and hardware compatibility

TypeScript SDK handles HyperFrames and FFmpeg; Python SDK handles ML and can invoke pinned local Node CLI as optional adapter. Both implement probe, validate, prepare, execute, cancel/checkpoint and cleanup. Probe actual CUDA availability, GPU model/count/VRAM, precision support, disk/RAM, installed model and runtime versions, FFmpeg encoders and browser GPU capability. A CUDA device does not imply NVENC or WebGL. Probe actual short encoding/render, use CPU encoder/software browser only when policy allows. Verify installed HyperFrames flags before enabling optional GPU acceleration; do not hardcode unsupported CLI arguments. GPU primarily benefits ML inference; no guaranteed render speedup.

Notebook setup: `notebooks/Google_Colab.ipynb`, `Kaggle_GPU.ipynb`, `Jupyter_Local.ipynb`. Cells: instructions and terms; install pinned SDK from this repository or a versioned release; hardware probe; authenticate using secret prompt; select one task or import job bundle; download/verify inputs; explicitly execute finite batch; show actual progress; verify/upload or export results; clean temporary files and credentials. Internet-disabled Kaggle uses approved pre-staged dependencies/model assets and manual bundle/result transfer. Do not embed a secret or claim a pip package exists before publishing it. Bundle import/export uses manifest checksums and authorized task/attempt identity; reject stale results or mismatched revisions. Session termination is expected; persist completed artifact checkpoints on control plane where authorized. Notebook GPU support is opt-in and experimental until verified on each platform.

### GPU executor catalog and UI

Implement in M5 incrementally: `audio.transcribe` (faster-whisper), `image.diffusers` (small compatible model first), optional `image.comfyui`, `audio.tts`, `video.diffusers` / Wan, upscaling and local LLM via separately verified adapters. Each declares supported models, parameter schema, resource requirements and output formats. Do not install every model automatically; cache pinned model weights within permitted session/storage limits. Validate license, memory and model access; fail clearly on OOM or gated weights. Provide CPU or API alternatives only where compatible. Start with one real GPU transcription and one image generation fixture, not all executors simultaneously.

Compute Workers UI: actual connected/offline/draining state, capability probe timestamp, environment, GPU/VRAM, task/model support, queue, attempts, logs, enrollment/revocation, manual notebook instructions and execution policy. Never fabricate telemetry or progress. Settings default to local-only; hybrid opt-in, prefer cached compatible models, configurable retry and fallback. Show policy, privacy and platform constraints before exporting workloads.

## 10. Security architecture — release blockers

HyperFrames compositions contain executable browser code. Treat all imported, generated and user-written HTML/JS as hostile, even for single-user deployment.

- Preview on a separate origin (prefer separate registrable domain) with no app session cookies, sandboxed iframe, restrictive CSP, scoped short-lived read-only asset grants, no top-navigation/popups/forms. Enable only required capabilities; never combine unsafe same-origin privileges with scripts for untrusted content on app origin. Restrict network and prevent service worker persistence; verify runtime compatibility via tests.
- Render untrusted code in disposable least-privilege isolated execution environment, no host mounts except dedicated input/output, input read-only, no secrets, no Docker socket, no host networking, no privileged containers. Use non-root, seccomp/capability restrictions, read-only root where possible, tmpfs and resource limits. Prefer network-disabled execution with all dependencies/assets staged locally. Do not rely on Chromium flags alone as a security boundary. Orchestrator cannot launch arbitrary user-specified containers/commands.
- For MVP, if a safe per-job executor cannot be delivered, restrict to trusted operator-only deployment behind VPN/Access and explicitly mark untrusted/multi-tenant render as unsupported. Do not expose it publicly. Public multi-user release requires tested isolation, preferably dedicated sandbox runner or stronger VM boundary.
- Provider Base URL is an SSRF surface. Default allow public HTTPS only, reject credentials in URL, metadata/link-local/loopback/private ranges, DNS rebinding and unsafe redirects; enforce at connection/egress level, not string validation alone. Local Ollama is explicit admin-approved host/port allowlist, isolated network and no arbitrary user internal endpoints. Bound response and timeouts.
- Validate uploads by content and metadata, limit archive expansion/file count, reject symlinks, absolute paths and traversal; use opaque IDs, not user filenames for storage paths. Media parsing in bounded sandbox. No serving untrusted HTML from API origin. Sanitize filenames and download headers.
- Authentication: Argon2id password hash, login rate limits, session rotation/revocation, CSRF, explicit workspace access checks, viewer/editor/owner matrix; provider secrets accessible only to owner/config admin. No anonymous render or upload. Redact secrets from logs and prompts. Audit security-sensitive operations.
- Use reverse proxy with TLS, explicit trusted proxy ranges, host/origin allowlist, upload limits and timeouts. No wildcard credentialed CORS. Dependency scanning, lockfile, no default credentials. Backups encrypted and restore-tested.

## 11. Deployment and operations

Compose services: `proxy`, `web`, `api`, `preview`, `worker`, `postgres`, `redis`, plus isolated executor integration. Build immutable images; pin browser/FFmpeg/fonts/runtime dependencies. Only proxy exposes public ports. DB/Redis/internal worker endpoints private. Local artifact volume shared with trusted services; isolated executor gets per-job scoped input/output only. Separate preview host, production TLS, health checks, restart policies, migrations as explicit one-shot deployment step. Do not mount Docker socket into API/worker. Use a controlled runner interface or documented operator-only fallback per security section.

Example environment names (application contract, not upstream HyperFrames env):

```dotenv
NODE_ENV=production
APP_URL=https://studio.example.com
PREVIEW_ORIGIN=https://preview.example.net
DATABASE_URL=postgresql://...
REDIS_URL=redis://redis:6379
SESSION_SECRET=
PROVIDER_ENCRYPTION_KEY=
STORAGE_DRIVER=local
STORAGE_ROOT=/data/artifacts
RENDER_CONCURRENCY=1
RENDER_TIMEOUT_MS=900000
MAX_VIDEO_DURATION_SECONDS=120
MAX_UPLOAD_BYTES=524288000
AI_TIMEOUT_MS=120000
ALLOW_PUBLIC_SIGNUP=false
LOG_LEVEL=info
```

Validate config at startup and reject missing production secrets. Store secrets via deployment secret mechanism, not git. `localhost` within container is that container; configure local model endpoint through explicitly allowed Docker network host/service. Initial sizing estimate 4 vCPU/8 GB RAM, SSD; recommend 8 vCPU/16 GB for headroom, benchmark actual workloads. GPU not required for basic render, may be required for local media generation. Document install, upgrade, rollback, backup/restore of DB + artifacts + encryption keys, Redis job recovery, cleanup and troubleshooting.

Operational metrics: queue depth/age, render duration and failures, CPU/RAM/disk, AI latency/usage, SSE reconnects; structured request/job correlation IDs. Health readiness verifies essential dependencies; do not leak secrets or internal topology on public probes. Graceful shutdown stops accepting new jobs and drains/cancels safely.

## 12. Implementation milestones and acceptance criteria

### M0 — Technical spike / foundation [COMPLETED — operator reported]

- Scaffold workspace, strict TS, lint/test/build, Docker development services and pinned HyperFrames dependencies.
- Verify official Player, SDK, CLI contracts on a native fixture with text, image, finite animation and audio; record actual commands/API signatures in `docs/adr/001-hyperframes.md`.
- Implement isolated preview/render approach or document trusted-only restriction. Verify a real 5-second 720p/1080p fixture renders; ffprobe confirms expected dimensions, duration tolerance within one frame or documented encoder tolerance, playable output and audio.
- Acceptance: fresh clone documented commands run; no Claude credential needed; no fake render. Identify upstream API gaps before M1.

### M1 — Manual video studio MVP + compute-ready foundation [NEXT]

- Preserve M0. Auth/workspaces, project CRUD, revision commits, assets, Monaco source editor, isolated preview, local render queue, SSE, download/export.
- Add versioned task envelope, executor registry abstraction and immutable artifact manifest; use local executor only. Keep remote compute disabled. No Python SDK or remote scheduling implementation yet.
- Acceptance: create/edit/save/preview/render/download real MP4 without any AI/GPU credentials; restart preserves state; stale revisions rejected; standalone export renders; cancel works; cross-workspace access denied; local job contract tests pass and M0 fixture still renders.

### M2 — Provider-neutral AI

- Provider configuration, encrypted secrets, connection test, generation/edit jobs, bounded repair, candidate review/apply, usage metadata. Reuse M1 job abstraction.
- Acceptance: actual OpenAI-compatible and local endpoint tests when operator supplies access; missing/invalid key, timeouts, unsafe edits and prompt injection handled; manual mode still works. External tests lacking credentials are explicitly blocked, not marked passed.

### M3 — Distributed compute and remote workers

- Implement section 9A persistence, scheduler, enrollment, leases/fencing, scoped transfers, dedicated TypeScript remote worker, worker management UI and compute settings. Migrate existing jobs additively; retain local default.
- Acceptance: actual remote CPU render on another process/container/host using HTTPS protocol, matching revision/hash and playable output; no public Redis/DB; race tests for duplicate claims, stale completion, cancel, lost worker, retry, transfer integrity, token revocation and workspace isolation; local render regression passes. GPU not required yet.

### M4 — Python SDK and interactive notebook integration

- Generate Python wire types, implement client, hardware probes and manual batch workflow; deliver three runnable notebooks and offline bundle transfer; document platform rules and test prerequisites.
- Acceptance: real notebook task round-trip with verified artifact and CUDA computation on an available permitted GPU; test lost session, expired lease, missing internet/dependencies, no GPU and manual export/import. Record Colab and Kaggle results separately; if unavailable mark platform verification blocked, do not claim support proven or rerun M0. Local Jupyter/CPU tests are not substitutes for actual GPU tests. No unattended free-notebook worker.

### M5 — AI media generation and GPU executors

- Real transcription and image generation adapters first; TTS, video, ComfyUI and other adapters incrementally behind capability flags. Integrate generated media as normal assets with provenance and model revision; preserve user consent and quotas.
- Acceptance: real GPU transcription and image fixtures when compatible hardware/model access provided; verify output and checkpoint recovery, capability mismatch, OOM and provider errors; composition with generated media renders; CPU/manual workflow remains independent. Optional adapters must not be advertised until verified.

### M6 — Advanced visual editor and timeline

- Native inspection, scene manager, timeline tracks, playhead sync, typed edits, inspector, undo/redo, source round-trip, templates and brand kits.
- Acceptance: drag/trim updates canonical source and preview; render matches committed revision; unsupported scripts code-only; round-trip preserves unknown source; undo/redo and conflicts tested.

### M7 — Workflow builder and automation

- Versioned DAG tasks, dependency validation, typed inputs/outputs, per-step executor selection, explicit cost/consent gates, pause/resume, manual notebook waiting states, partial checkpoint reuse. No arbitrary shell workflow nodes.
- Acceptance: actual script/media/composition/render workflow using local and remote executors; dependency failure propagation, cancellation, resume and duplicate delivery tested; no automatic notebook launch; billable calls not silently repeated.

### M8 — Production hardening

- Quotas, audit, monitoring, backups, restore, load testing, dependency scanning, S3 adapter if required, remote security review and operator documentation. All earlier security gates apply from their first implementation, not deferred here.
- Acceptance: cross-tenant and malicious composition tests, worker abuse and credential revocation tests, restore rehearsal, load/cancel/restart tests, documented release checklist. No public multi-tenant readiness claim until security blockers pass.

## 13. Test matrix and definition of done

Unit: schema, timing edits, manifest hashing, safe paths, role checks, provider normalization, job transitions. Integration: migrations, scoped CRUD, encryption, outbox idempotency, retries/cancellation races, storage cleanup, SSE auth/reconnect. E2E: login -> create -> edit -> preview -> render -> download; AI candidate apply and stale conflict; provider failure and offline manual mode. Security: unauthorized object access, CSRF, SSRF (including redirect/DNS), ZIP traversal/bomb, malicious composition attempting network/files/secrets, preview origin escape, resource exhaustion. Render: real Chromium + FFmpeg, fixed font/assets fixture, selected frame comparison with documented tolerance, output probe and audio. CI may use a small deterministic fixture and mocked external AI; real provider smoke is opt-in with secrets.

For each milestone run `pnpm lint`, `pnpm typecheck`, `pnpm test`, `pnpm build` and relevant integration/E2E/render tests. Report exact pass/fail, skipped tests and remaining risks. README must contain reproducible local run and Docker deployment. All new endpoints documented and authorized. No TODO substituting a required feature. Maintain `IMPLEMENTATION_STATUS.md` with completed work, test evidence, decisions and next milestone.

## 14. Agent kickoff prompt

> Read ARCHITECTURE.md v2.0 fully. M0 is completed according to the operator. Inspect the existing repository, IMPLEMENTATION_STATUS.md and ADRs; preserve working code and run targeted regression checks. Do not scaffold again or restart M0. Update the implementation checklist to the revised roadmap and implement M1 only, including the local compute-ready task envelope and executor abstraction. Do not implement remote scheduling, Python SDK or notebooks yet. Follow all M1 acceptance criteria, verify a real MP4 and report exact commands/results, deviations, blockers and next steps. Stop at the milestone review before proceeding to M2. Never require Claude subscription, invent upstream APIs, expose Redis publicly or sacrifice native composition portability.

## 15. References and verification notes

- https://github.com/heygen-com/hyperframes
- https://github.com/heygen-com/hyperframes/blob/main/docs/developers/overview.mdx — SDK, Player, CLI integration surfaces.
- https://github.com/heygen-com/hyperframes/blob/main/docs/packages/cli.mdx — rendering/validation CLI; installed version is authoritative.
- https://github.com/heygen-com/hyperframes/blob/main/docs/reference/html-schema.mdx — native composition contract.
- https://github.com/heygen-com/hyperframes/blob/main/docs/concepts/compositions.mdx — nested compositions.

Architecture is proposed, not implemented or benchmarked. Upstream documentation was reviewed for integration direction; package compatibility and security isolation evidence from completed M0 must be retained and regression-tested as needed. All limits, stack choices and product name are proposed defaults, adjustable by ADR without changing the provider-neutral and native-composition goals.

- https://research.google.com/colaboratory/faq.html — review current runtime restrictions before notebook execution.
- https://www.kaggle.com/docs/notebooks — review current notebook policies, internet settings and accelerators.

Version 2.0 adds proposed distributed compute contracts; actual platform availability, GPU drivers, model licenses and performance have not been verified in this repository by the architecture author. M0 status is operator-reported, not independently audited.
