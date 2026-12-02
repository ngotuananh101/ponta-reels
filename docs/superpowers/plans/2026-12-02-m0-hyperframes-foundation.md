# M0 HyperFrames Foundation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Establish a reproducible TypeScript workspace and prove that a native HyperFrames composition can be edited, played, and rendered to a real MP4 without AI credentials.

**Architecture:** Keep all version-specific SDK, browser, and CLI integration in `packages/hyperframes`. Exercise a single checked-in fixture in a temporary working directory and run real browser and rendering checks in a disposable container with no external network or published ports. Record a trusted-operator-only decision until a production isolation boundary is built and tested.

**Tech Stack:** Node.js 24.22.3, pnpm 12.18.0, strict TypeScript, ESLint, Vitest, HyperFrames 0.10.7, Playwright Core 1.61.1, Chromium, FFmpeg/ffprobe, and Docker Compose.

**Spec:** `ARCHITECTURE.md`, especially sections 0, 3, 5, 10, 12 (M0), and 13.

## Global Constraints

- Implement M0 only. Do not add project CRUD, auth, migrations, provider calls, a queue consumer, or product-facing UI in this milestone.
- Pin `hyperframes`, `@hyperframes/player`, and `@hyperframes/sdk` to `0.10.7` and check in `pnpm-lock.yaml`. Confirm each uses the pinned release; upstream `main` documentation is not authoritative for the installed version.
- Use a native five-second fixture with text, an image, finite seekable animation, and local audio. The target output is 1280×720 H.264 MP4, 30 fps, with AAC audio and a duration within one frame of five seconds.
- Verification uses disposable Docker resources only, with no host ports, shared database, host Docker socket, or host service changes. Do not run PostgreSQL or Redis on the host. No externally served preview.
- Browser and render checks are real; use no Claude subscription, AI key, external visual assets, or runtime package download. Do not claim production or multi-tenant readiness.
- This directory has no Git metadata. Do not initialize Git or commit unless explicitly requested.

## Review Focus

1. A missing browser or a browser check that silently falls back to static lint must fail the real smoke command (Task 3).
2. An SDK rewrite must preserve an unknown attribute and the animation script while changing the title (Task 2).
3. MP4 files with no audio, wrong dimensions, incorrect timing, or undecodable streams must fail verification rather than count as successful renders (Task 3).
4. The Player smoke must fail if a composition is ready but seeking does not move the playhead or playback does not advance it (Task 3).
5. Local smoke must exercise the offline route with no runtime browser download or host mount; check those flags and verify that the development services publish no ports (Task 4).

---

### Task 1: Reproducible workspace and development services

**Files:** Create `.gitignore`, `.dockerignore`, `.node-version`, `package.json`, `pnpm-workspace.yaml`, `pnpm-lock.yaml`, `tsconfig.json`, `tsconfig.build.json`, `eslint.config.mjs`, `.env.example`, and `docker-compose.yml`.

**Interfaces:** Root scripts `pnpm lint`, `pnpm typecheck`, `pnpm test`, and `pnpm build`; workspace globs `apps/*` and `packages/*`; development-only Compose services `postgres` and `redis`.

- [ ] Pin the Node and pnpm versions above, enable strict NodeNext TypeScript, and split emit from type checking. Configure Vitest for local tests and ESLint for TypeScript. Install with explicitly allowlisted dependency build scripts only where required; do not enable all lifecycle scripts.
- [ ] Add container-only database services with health checks, an internal network, temporary storage, and no published ports. Use `postgres:17.12-alpine@sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73` and `redis:8.10.3-alpine@sha256:7958cfbb9d152f87dadfbc89f1b0b15938f0b81ff8982feb327476f4911935c3`. Set Redis to `noeviction`. `.env.example` describes development-only settings; no real secret is checked in.
- [ ] Check `docker compose config --quiet`, inspect rendered config for zero `ports` entries, and confirm it does not attach to an external network. Once Task 2 provides the first test and source, all four root scripts must pass on a frozen install.

### Task 2: Native fixture and SDK round trip

**Files:** Create `packages/hyperframes/package.json`, `packages/hyperframes/src/edit-title.ts`, `packages/hyperframes/src/edit-title.test.ts`, `fixtures/demo/index.html`, `fixtures/demo/styles.css`, `fixtures/demo/animation.js`, and `fixtures/demo/assets/mark.svg`. Update the lockfile.

**Interfaces:** `editTitle(html: string, title: string): Promise<string>`. Stable fixture root ID `ponta-demo` and title ID `hf-title`. `fixtures/demo/index.html` is the bundle entrypoint. `assets/tone.wav` and the pinned local GSAP script are materialized in the temporary fixture by Task 3, not fetched in the browser.

- [ ] Write `test('edits the title without rewriting unrelated source', ...)`: `openComposition(await editTitle(html, 'Rendered locally'))` must find `hf-title` by the new text; serialized HTML must preserve `data-m0-marker="keep"` and the original animation script reference. Write `test('rejects a source without the expected title', ...)`: rejects with a message containing `hf-title`.
- [ ] Run `pnpm test packages/hyperframes/src/edit-title.test.ts` and confirm the tests fail because the implementation is absent.
- [ ] Add the 1280×720, five-second composition with explicit dimensions, stable IDs, native clip timing, a local vector image, and a paused `window.__timelines['ponta-demo']` timeline using GSAP 3.14.2. Implement the title edit using the pinned SDK's `openComposition`, `setText`, and `serialize` rather than string replacement.
- [ ] Run `pnpm test packages/hyperframes/src/edit-title.test.ts` and the root lint/typecheck/build commands. Expect both edit tests and all checks to pass.

### Task 3: Real offline browser and MP4 smoke

**Files:** Create `packages/hyperframes/src/verify-mp4.ts`, `packages/hyperframes/src/verify-mp4.test.ts`, `tests/render/smoke.ts`, `tests/render/player-smoke.ts`, and `infra/docker/m0.Dockerfile`. Update `package.json` and the lockfile.

**Interfaces:** `verifyMp4Probe(probe: unknown): void` throws a descriptive error on invalid metadata. `pnpm smoke` runs the SDK/CLI/Player smoke in the M0 image, explicitly fails on a missing dependency, and cleans up its own files and browser. `tests/render/player-smoke.ts` exports `verifyPlayer(directory: string, browserExecutable: string): Promise<void>`.

- [ ] Write probe tests with one accepted result (1280×720, 30 fps, 5 s, H.264/AAC, MP4 container) and rejection cases for missing audio, 1920×1080, out-of-tolerance duration, and invalid probe data. Run `pnpm test packages/hyperframes/src/verify-mp4.test.ts`, expecting failure before implementation. Implement `verifyMp4Probe` and repeat, expecting all cases to pass.
- [ ] Build the smoke image from `node:24.22.3-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530`. Provision Chromium during image build with the pinned Playwright Core package. Use the pinned upstream FFmpeg 8.0.1 archive and architecture-specific SHA-256 from the packaged CLI Dockerfile; fail rather than using a runtime download. Use the bundled font files available in the image and record actual versions. Run smoke as a non-root account with a writable ephemeral work and home directory.
- [ ] Materialize the fixture in a temporary directory. Copy pinned GSAP, generate a local five-second WAV with FFmpeg, and use the SDK to make the title edit. Check whether the pinned `hyperframes check --json` and the selected browser path work without network; fail if the installed command reports `ok !== true` or `browserSkipped !== false`. If the command requires a different supported flag, record the actual command and equivalent failure checks in the ADR.
- [ ] Run the Player in a browser against loopback HTTP listeners bound to ephemeral ports **inside** the smoke container. Serve only known fixture and bundled runtime files, and use an opaque composition iframe on a separate loopback origin. Use the installed Player events and methods to assert `ready` with duration 5, successful seek to 2 seconds (within 0.1 s), advancing playback, and a stationary playhead after pause. Do not read the cross-origin frame DOM or build an app-facing message bridge during M0. Close listeners and browser in `finally`.
- [ ] Run the pinned CLI's render command with `--output`, `--fps 30`, and a verified local quality preset. Use argument arrays, an explicit working directory and bounded timeouts; fail on a nonzero exit. Validate the real output with `ffprobe -show_format -show_streams -of json` and `verifyMp4Probe`, then use `ffmpeg -v error -xerror` to decode both streams. Require a nonempty MP4 and print the probed dimensions, codecs, duration, and fps. No artifact in the repository by default.
- [ ] Run `docker build -f infra/docker/m0.Dockerfile -t ponta-studio-m0 .` then `docker run --rm --init --network none --cap-drop ALL --security-opt no-new-privileges --shm-size=256m ponta-studio-m0`. Expect a real Player pass and a decoded five-second MP4. Do not switch to a privileged container or host Chrome if the offline check is blocked; record the blocker instead.

### Task 4: Acceptance checks and the isolation decision

**Files:** Create `README.md`, `docs/adr/001-hyperframes.md`, and `IMPLEMENTATION_STATUS.md`.

**Interfaces:** The README gives the frozen install and exact local/offline verification commands. The ADR records the dependency pins, verified package interfaces, unresolved upstream gaps, and the production security decision. Status records evidence, not planned work presented as delivered.

- [ ] Run `pnpm install --frozen-lockfile`, all four root checks, and the offline smoke from a clean project copy or a fresh Docker build. Review the final `docker run` invocation and Compose config to confirm no mounts of host data, no service ports, and only isolated networking. Remove verification-only images or containers created for the run without touching pre-existing resources.
- [ ] If validating DB/Redis health, run only the documented Compose services under a unique temporary project name with its private network and no published ports, then remove its containers and network. This does not prove migrations, persistence, or queue behavior. Record if the health check is skipped.
- [ ] Record the actual CLI, SDK, and Player behavior, runtime acquisition, version outputs, and any differences from `ARCHITECTURE.md`. Clearly separate a controlled fixture in a disposable offline container from a sandbox that can safely accept hostile user code. Keep deployment trusted-operator-only; no public render service or untrusted multi-tenant preview supported by M0.
- [ ] Report the exact observed results, including skips or failures, and stop at the M0 review. If a real SDK, Player, or render check remains blocked, leave M0 open; do not proceed to M1.
