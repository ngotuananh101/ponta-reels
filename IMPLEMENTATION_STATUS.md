# Implementation status

## M0 — HyperFrames foundation

**Status:** M0 acceptance checks passed on Linux/amd64 on 2026-12-02; baseline commit `f2ed3d8`. Architecture v2.0 is additive; it does not invalidate this evidence.

| Check | Evidence |
| --- | --- |
| `pnpm install --frozen-lockfile` | Passed against the pinned lockfile, including a fresh install in the Docker build. |
| `pnpm lint`, `pnpm typecheck`, `pnpm build` | All passed in the Node.js 24.22.3 verification image. |
| `pnpm test` | Passed: 10 tests in two files for SDK title editing and MP4 metadata validation. |
| `hyperframes check` | Passed its browser phase on Chromium Headless Shell 149.0.7827.55; it did not skip the browser. |
| HyperFrames Player | Loaded the cross-origin, opaque-iframe composition and passed readiness, seek, playback and pause checks. |
| Real render and decode | `ffprobe` 8.0.1 reported a 454,756-byte MP4, 1280×720, 30 fps, H.264 video and AAC audio; container and both streams were exactly 5.000000 seconds. FFmpeg 8.0.1 decoded both streams without errors. The smoke ran with `--network none` and no AI credentials. |
| Docker Compose development dependencies | PostgreSQL and Redis were healthy in temporary containers; zero published ports; Redis reported `noeviction`. The containers, network and verification image references were removed after use. |

The initial image build failed downloading the upstream FFmpeg archive (`curl: (35) Recv failure: Connection reset by peer`); the final build used digest-pinned sources for the media tools and browser. The first Player run also failed because the ESM bundle required sibling chunks; the second run passed with the standalone bundle. Linux/arm64 and production isolation for untrusted compositions were not tested. M0 supports only a trusted composition fixture; it does not provide a production renderer for untrusted code. See [ADR 001](docs/adr/001-hyperframes.md).

## Architecture v2.0 reconciliation

The M0 commit contains a workspace, a native fixture and verified SDK/CLI/Player adapters. There were no application services, DB migrations, immutable revision storage, asset grants, authenticated API, persistent queue, editor or local task contract to migrate. M1 adds these without moving the M0 fixture or changing the HyperFrames versions. The v2.0 architecture update remains the implementation contract, not evidence that its features ship.

Baseline regression on 2026-12-02: `pnpm lint && pnpm typecheck && pnpm test && pnpm smoke` passed in the pinned M0 Docker image (10/10 tests). The container had no network or published ports. The browser check, Player readiness/seek/play/pause, real 454,756-byte H.264/AAC MP4 (1280×720 at 30 fps, 5 seconds) and complete FFmpeg decode passed again.

## M1 — Private manual studio and local compute

The studio adds authenticated workspaces, immutable native HyperFrames revisions, assets, Monaco editing, a separate-origin Player, and a PostgreSQL-backed render queue with a credential-free local executor. The executor consumes the versioned [`video.render` contract](packages/contracts/render-task.v1.schema.json). Remote scheduling, AI providers, Python SDKs, notebooks and GPU integration are not implemented. See [ADR 002](docs/adr/002-m1-local-compute.md) for the trust boundary.

### Acceptance commands

```sh
pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test && pnpm build
bash tests/integration/run-m1.sh
```

The first browser run reached save but failed because a synthetic multiline edit triggered Monaco's auto-indentation. The journey now changes only the title via the real editor and compares the complete stored HTML with the expected source. The M0 step runs the already-built JavaScript in a network-disabled container rather than compiling into the root-owned image as user `node`.

### Results — 2026-12-02

Both acceptance commands exited `0` on Linux/amd64. Workspace checks ran with Node 26.13.1 and pnpm 12.18.0; the Docker build and render used pinned Node 24.22.3, HyperFrames 0.10.7 and FFmpeg/ffprobe 8.0.1. Build warnings for ignored `use client` directives and large Monaco chunks did not fail the build.

| Architecture §12 M1 acceptance criterion | Observed result |
| --- | --- |
| Create, edit, save, preview, render and download without AI/GPU credentials | Passed in Chromium using the real editor, Monaco and separate-origin Player. The UI download was a 459,624-byte MP4, 1280×720, 30 fps, H.264/AAC, five seconds within one frame; FFmpeg decoded both streams. |
| Preserve state after restart | Passed. The same temporary stack retained projects, finished jobs and downloadable artifacts after all services restarted. |
| Reject stale revisions | Save and restore with stale bases returned `409`. A valid restore created a new revision, reset the current source and left the edited revision intact. |
| Render an export independently | The ZIP contained the six expected files with exact committed HTML. Running the pinned CLI in the extracted bundle without using the studio API produced a 464,038-byte MP4 with the expected probe metadata; both streams decoded. |
| Cancel | The journey waited for `running`, cancelled the job, observed `cancelled` and got `404` when requesting its output. Concurrent replays returned the same job; the same key with different parameters returned `409`. Authenticated SSE returned a snapshot. |
| Deny cross-workspace access | A separate authenticated workspace was denied project read, render SSE and download, asset download/delete and revision restore. Missing CSRF was rejected; valid WAV bytes round-tripped, and an unsupported body claiming to be WAV returned `415`. |
| Pass local contract tests and preserve M0 | 29/29 tests across seven files, including path, task policy and manifest integrity checks. M0 CLI browser validation and Player ready/seek/play/pause passed. The network-disabled smoke decoded a 454,756-byte MP4, 1280×720, 30 fps, H.264/AAC, with exactly 5.000000 seconds for the container and both streams. |

The runner applied both checked-in migrations and bootstrapped two disposable workspaces. Compose used internal networks and no host port mappings; the executor had no network. The test project removed its containers, networks, volumes and local image tags.

### Remaining limits

- The restart check verifies durable data and finished artifacts, not recovery of an in-flight job after worker loss or Redis data loss. Duplicate BullMQ delivery, SSE reconnect/heartbeat timing, the full viewer write matrix and cross-workspace asset references still need dedicated tests.
- Uploads are signature-checked, not probed in a bounded media sandbox. OpenAPI request/response schemas and audit coverage are incomplete. Keyboard/accessibility and English-route coverage, backup restoration, quota enforcement and blob reclamation have not been verified or delivered in this milestone.
- Only trusted operators behind private access are supported. The reusable executor is not a per-job security boundary for untrusted or public multi-tenant code. The journey uses an ephemeral TLS test proxy, not a deployed VPN or production gateway. Linux/arm64 was not tested.

## Roadmap

| Milestone | Status | Boundary |
| --- | --- | --- |
| M0 | Verified | HyperFrames foundation and trusted fixture |
| M1 | §12 acceptance checks passed; awaiting operator review | Private manual studio and local-only compute contract |
| M2 | Pending M1 review | Provider-neutral AI |
| M3 | Deferred | Remote worker protocol, scheduling, leases and fencing |
| M4 | Deferred | Python SDK and interactive notebooks |
| M5 | Deferred | GPU/media executors |
| M6 | Deferred | Visual editor and timeline |
| M7 | Deferred | Workflow DAG and automation |
| M8 | Deferred | Production hardening |

See the [M1 implementation and acceptance checklist](docs/superpowers/plans/2026-12-02-m1-manual-studio.md). No public or untrusted multi-tenant rendering readiness is claimed.
