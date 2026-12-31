# Desktop implementation status

Updated December 31, 2026. Verification in this checkout used Linux x86_64.

## Delivered implementation

The 21 implementation tasks in the Desktop Tauri plan have commits. Platform verification remains tracked separately below.

| Tasks | Scope | Final task commit |
| --- | --- | --- |
| 1–14 | Tauri foundation, SQLite, storage, contracts, projects, assets, provider credentials, relay and agent sidecar | `b8ee3cd` |
| 16 | Sequential render queue, GPU defaults, cancellation and MP4 verification | `8499e58` |
| 15 | AI run history, candidate validation and apply | `6da0f38` |
| 17 | Scoped preview grants, CSP and media ranges | `3e9529d` |
| 18 | React desktop UI and Tauri bridge | `8c352dd` |
| 19 | Native commands, startup recovery and shutdown | `e386d2a` |
| 20 | Bundled assets, pinned runtimes and packaging | `36c12fa` |
| 21 | Integration tests with the real SDK and renderer | `c09e25b` |

Task 16 preceded Task 15 because candidate validation uses the render backend.

## Follow-up fixes

- `03ed130` unified desktop controls on HeroUI and added browser interaction checks.
- `7dde0b9` added the Linux WebKit DMA-BUF compatibility default. Five minimize/restore cycles passed, and the user confirmed the app worked.
- `c68eb51` kept local project work available during provider key store failures. Credential operations report the original storage error and preserve existing encrypted data. AI becomes available after the original key store is restored and the app is reopened.
- `46e124a` excluded archived worktrees and generated desktop resources from source checks. Existing worktrees were retained.

## Verification on December 30, 2026

- [x] Rust unit suite passed with 270 tests.
- [x] Domain persistence, provider, AI history and preview protocol integration targets passed.
- [x] Real bundled SDK verified a synthetic provider and proposed/applied an edit against a scripted loopback gateway.
- [x] Real HyperFrames render, FFprobe/FFmpeg verification, cancellation, interrupted-job recovery and output cleanup passed.
- [x] Root TypeScript suite passed with 114 tests across 22 files.
- [x] Root ESLint and typecheck passed with the existing web/server changes present.
- [x] Desktop UI typecheck, interaction smoke test and production build passed.
- [x] Strict Rust Clippy passed for all Linux host crate targets.
- [x] Native desktop test used a separate temporary data directory with an intentionally invalid provider key. Creating and saving a project, loading its five-second Player preview, and rendering a verified MP4 succeeded. Credential creation was rejected and the original test key remained unchanged.
- [x] Linux DEB and RPM packages were rebuilt from the current desktop sources. The extracted DEB launched successfully, reopened the saved project and render history, and completed another render with the GPU-default configuration. FFprobe reported H.264/AAC, 1280×720, 24 fps and exactly five seconds.
- [x] SDK and render integration tests passed again using resources extracted from the new DEB. RPM metadata, runtime paths and executable permissions were checked. RPM installation on an RPM-based distribution was not exercised.

The key-store interaction tests cover Vietnamese and English warnings, disabled AI submission and retained AI history. The native check uses real Tauri IPC and WebKitGTK. It does not modify the user's profile or contact a live AI provider.

Both the software-only setting and the GPU-default render path succeeded. Hardware acceleration utilization was not measured. Package verification used extraction and did not replace an installed application. The user's existing app session was left running.

Build warnings remain for ignored HeroUI `use client` directives and the large Monaco chunk. They do not fail the production UI build.

## Long-running AI edits on December 31, 2026

The desktop app no longer limits the elapsed time of an AI edit. Provider verification and render jobs retain separate deadlines. Tests with a simulated clock cover an hour-long response followed by a second request, manual cancellation and cancellation during candidate validation. The bundled SDK completed the local gateway test in 129.4 seconds, including a 125-second delay before the first edit response. The test verified the preview and applied the proposed change in a temporary project.

## AI timeout investigation on December 30, 2026

One recorded user edit ended after 120,001 ms with `TIMEOUT`. The older running app had no request timing logs, so its final waiting boundary cannot be recovered. The shared edit deadline was 120 seconds, including agent startup, every model/tool turn and candidate validation.

Added content-free diagnostic logs correlated by run and independent attempt identifiers. Controlled tests cover pending HTTP headers, pending SSE data, a stalled stream after one event, complete responses, HTTP 401 and an agent timeout before any HTTP request. The full Rust suite, strict Clippy, the 114-test TypeScript suite and the real SDK integration against a scripted gateway passed.

With the user's approval, a small CSS-comment edit ran through their configured live gateway on a separate diagnostic project. It succeeded in 16,146 ms with three completed HTTP 200 requests and successful candidate validation. The candidate was not applied. This establishes that the current SDK/relay/gateway path can complete a small edit. It does not establish why the earlier edit exceeded its deadline. That diagnostic build kept the original timeout. The local release executable was rebuilt with diagnostics. Installer bundles still reflect the earlier verification snapshot.

## Remaining platform verification

- [ ] Windows build and Rust tests on an actual Windows runner.
- [ ] Windows reserved filenames and process-tree cancellation at runtime.
- [ ] WebView2 preview, sandbox and media range behavior.
- [ ] NSIS installation and launch with all packaged runtimes.
- [ ] Windows GPU rendering and software fallback.

Windows build/tests not executed in this environment. No Windows runner was available in this Linux session.

## Reproduce checks

Run from the repository root after preparing desktop assets and runtimes as described in [README.md](README.md).

~~~sh
corepack pnpm test
corepack pnpm lint
corepack pnpm typecheck
corepack pnpm --filter @ponta/desktop-ui typecheck
corepack pnpm --filter @ponta/desktop-ui test:controls
corepack pnpm --filter @ponta/desktop-ui build
cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml
cargo clippy --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets -- -D warnings
PONTA_REAL_SIDECAR=1 cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --test real_sidecar --test render_flow -- --nocapture
~~~

The real-sidecar integration targets require `PONTA_REAL_SIDECAR=1` to execute their runtime checks.
