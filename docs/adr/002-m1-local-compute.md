# ADR 002: Manual studio with a private local executor

## Decision

Keep native HTML/CSS/JS plus local assets as the portable, canonical source. Checked-in PostgreSQL migrations track users, workspaces, sessions, revisions, job state and outbox. Transactions serialize the current revision pointer and job admission. Object-store keys are content hashes; no client paths become host paths. Restore writes a new revision rather than moving the pointer back to the old record.

PostgreSQL owns local claims, phase, cancel and publication, fenced by job ID and attempt number. BullMQ hints are deterministic and reconstructible after a Redis reset. A heartbeat timeout recovers an interrupted local attempt at most once; no retry is made for an ordinary validation/render error. The executor contract covers video rendering only and has a checked-in JSON Schema. The executor registry dispatches the exact contract version. This design does not ship enrollment, leases, scoped HTTP transfer, worker scheduling, notebooks, AI or GPU support.

Run an offline renderer service with a local mailbox volume, no database/Redis/AI/storage credentials, no Docker socket, no external network, a read-only image, tmpfs and CPU, memory and PID limits. The orchestrator stages a hash-checked snapshot and verifies the returned artifact digest. The executor invokes bundled HyperFrames/Chromium/FFmpeg with an allowlisted environment and fixed arguments; it checks the browser phase, probes and decodes the output before the orchestrator may publish it.

Preview uses a fixed Player shell on a separate host. A 15-minute HMAC grant covers one immutable manifest and its files. The composition is in a nested opaque sandbox and has its own restrictive CSP; the editor does not accept postMessage traffic. The app session is a host-only secure cookie. Proxy access logs must not record preview bearer URLs. Separate registrable domains are recommended. The supported preview asset set is local; service workers, forms and top navigation are not required.

## Deployment constraint

**Trusted operator only, behind private VPN/identity-aware access.** The local renderer reuses a container and a dedicated exchange volume between tasks; it is not a per-job security boundary for hostile, unrelated tenants. Chromium's sandbox is disabled within the executor container. Asset ingest identifies accepted media by file signature; it is not a full media sanitation pipeline. Native browser/codec handling and process containment have not been independently audited. Deploy exactly one local worker/executor pair, keep the Compose networks private, and do not expose studios, previews, PostgreSQL, Redis or executor services directly to the Internet.

## Follow-up and operational limits

- Maximum accepted upload is 32 MiB; maximum bundle and render artifact are 256 MiB each. CPU render defaults to a 15-minute limit, one local job and one active job per workspace, 120 seconds of media, even dimensions up to 1920 pixels on an edge and 2,073,600 pixels total. These are policy limits, not benchmarks.
- Initial lists are capped at 100 results. Workspace membership provisioning is administrative; there is no public signup, invitation workflow, or member-management UI.
- Blob reclamation, per-workspace disk quota, range streaming for larger preview media, malware screening, multi-tenant sandboxing and backup/restore rehearsals are not provided by this adapter. Keep space monitored; do not delete blobs by hand from a running or backed-up installation.