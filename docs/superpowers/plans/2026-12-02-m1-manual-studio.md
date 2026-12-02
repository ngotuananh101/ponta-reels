# M1 Manual Studio Implementation Plan

**Goal:** Deliver the authenticated manual editing-to-MP4 workflow and a stable local executor boundary without AI credentials or GPU resources.

**Spec:** [Architecture v2.0](../../../ARCHITECTURE.md), especially §§4–6, 8–11 and 12 (M1).

**Architecture:** PostgreSQL owns revisions, access and job state; BullMQ signals the trusted consumer. Native sources and assets are immutable SHA-256 blobs. A local render adapter exchanges only scoped manifests, inputs and results with a separate process; the deployable executor is credential-free and has no external network. Initial deployment is strictly for trusted operators behind a private access boundary, not a public service.

**Tech stack:** Existing HyperFrames 0.10.7 and Node 24 toolchain; Fastify, Zod, Drizzle/PG, BullMQ, React/Vite, Monaco, Tailwind, Zustand and TanStack Query.

## Global constraints

- Preserve the M0 fixture, pinned toolchain and smoke verification. Extend the workspace without moving or recreating the foundation.
- Use native HTML/CSS/JS and local assets. A committed revision is immutable, its manifest is canonical and restore creates a new revision. Stale source saves return HTTP 409.
- Operators are bootstrapped explicitly. Authenticated application and preview run on different origins. No arbitrary shell commands, credentials or physical storage paths in the task contract. Do not publish host ports in tests.
- Keep M1 local-only. No remote worker API, leases, AI/provider setup, Python, notebooks, GPUs or visual timeline.

## Checklist

### 1. Reconcile and retain M0

- [x] Inventory Git, v2.0 diff, workspace, status, ADR and M0 evidence. Keep the operator's `ARCHITECTURE.md` change.
- [x] Run M0 lint, typecheck, 10 unit tests and full Chromium/Player/MP4 smoke in disposable Docker with no network or ports.

### 2. Native bundle and compute contract — `packages/contracts`, `packages/storage`

- [x] Validate normalized paths, file limits and media allowlists. Reject absolute, traversal, duplicate, case-colliding and unsafe paths. Stage immutable blobs before writing their DB pointers.
- [x] Hash sorted manifest entries with SHA-256. Verify bytes on materialization and prevent directory traversal. Ship checked-in JSON Schema and an executor registry keyed by task type/version.
- [x] Validate that tasks cannot request network, arbitrary executables or host paths; bind expected output name, formats, counts, sizes and deadline to the attempt.
- [x] Stage M0's fixture for the built-in template (includes local GSAP and WAV). ZIP exports contain a root `index.html` and all dependencies, and are independently renderable.

### 3. API, persistence and permissions — `apps/api`, `packages/database`

- [x] Add checked-in migrations and explicit bootstrap; require Argon2id, hashed session tokens, host-only cookies, CSRF/origin checks and login rate limits.
- [ ] Extend permission coverage to the viewer write matrix and cross-workspace asset references. Project, revision, render and asset routes are implemented; see the acceptance report for covered operations.
- [ ] Add bounded metadata probes for uploaded media. Upload size and media signatures are checked, but signature matching does not validate the whole file.
- [ ] Complete OpenAPI request and response schemas and audit coverage. Validation, sanitized error envelopes and server-side role checks are implemented.

### 4. Preview — `apps/preview`

- [x] Sign an expiring read-only grant for one immutable manifest. Render a trusted Player shell from a separate origin and place composition code in an opaque sandbox. Limit CSP, routing, asset reads and response caching; no app credentials or trusted app-side bridge.
- [x] Load the saved preview from the editor in Chromium and exercise Player controls, composition CSP and missing-file denial. The M0 smoke separately verifies actual seek, playback and pause timing. Grant expiry is covered by a unit test, not a browser test.

### 5. Queue/executor — `apps/worker`, `apps/executor`, `packages/jobs`

- [x] Submit explicit revision/options via scoped idempotency key in one transaction with outbox. Use deterministic dispatch IDs and guard claims, phase, cancellation and publication in PostgreSQL.
- [x] Provide authenticated snapshot and SSE, with sequence and heartbeat support; the web also polls. The journey checks snapshot delivery and authorization, not reconnect or heartbeat timing.
- [x] Validate with the installed CLI and real browser; invoke trusted processes with fixed arguments, bounded logs, a clean environment and timeouts. Use ffprobe and FFmpeg decode before publication, and fence publication by active attempt.
- [ ] Rehearse working-directory cleanup after an abrupt worker or executor exit and define retention for abandoned files.
- [x] Exercise concurrent same-key replays, mismatched-key payload denial, running cancellation without a downloadable artifact, and persistence across a full service restart.
- [ ] Exercise duplicate queue delivery, in-flight worker loss, and Redis hint reconstruction while a render is queued. The restart check covers persisted data, not in-flight recovery.

### 6. Manual studio web — `apps/web`

- [x] Implement Vietnamese-first login, workspace navigation, projects, Monaco source editing, revisions, assets and render status, with an English toggle. The automated browser journey covers the primary Vietnamese editing flow.
- [ ] Review keyboard accessibility and the English locale across all routes.
- [x] Preview committed revisions only; surface unsaved edits and conflicts. Export source and download actual MP4. Show job controls only when authorized and never offer AI actions in M1.

### 7. Deploy and accept — `infra`, `tests/integration`, `tests/e2e`, `README.md`

- [x] Keep M0 Compose unchanged. Provide separate private M1 Compose with durable database/artifact volumes, explicit migration/bootstrap and no default credentials. Put the executor on `network_mode: none`; give it its local mailbox, not DB/storage secrets or the Docker socket.
- [x] Run frozen install, lint, typecheck, unit tests and build. Run PostgreSQL/Redis integration and Chromium E2E in temporary isolated Docker, decode both a UI-downloaded MP4 and a standalone render from the exported ZIP, and check persistence after restart.
- [x] Record exact results and remaining constraints in `IMPLEMENTATION_STATUS.md` and ADR 002. Stop at M1 review without starting M2 or committing/pushing without instruction.

## Review focus

- Conflict and access checks must apply to restore, export, render and download, not only editable project metadata.
- Treat Redis dispatch as recoverable; a stale local attempt must not change a terminal job or attach an artifact late.
- Signed preview URLs are borne by the browser but do not grant API, arbitrary blob listing or mutation access. Never serve composition HTML on the application origin.
- Never treat CLI exit zero or partial output as proof of a playable file. Cancellation wins until success is committed.
- Rehearse a full restart with durable storage in disposable containers. Never test against a workstation service or production credentials.
