# Ponta Studio desktop

See [STATUS.md](STATUS.md) for delivered tasks, current verification and remaining platform checks.

Build on the target system. Use x64 Node 24.22.3, Corepack with the repository's pnpm 12.18.0, stable Rust and Tauri CLI 2.13.1. Install Tauri's platform prerequisites including WebKitGTK 4.1 on Linux or MSVC and WebView2 on Windows. Runtime preparation uses curl and tar, plus unzip and xz on Linux.

Run from the repository root on Linux x64.

~~~sh
corepack pnpm install --frozen-lockfile
corepack pnpm desktop:assets
corepack pnpm desktop:runtimes --target linux-x64
node apps/desktop/scripts/prepare-assets.mjs --check
cargo install tauri-cli --version 2.13.1 --locked
corepack pnpm build:desktop --no-bundle
corepack pnpm build:desktop --bundles deb,rpm
~~~

On Windows x64 use the same installation and asset commands. Select the Windows runtimes and NSIS installer.

~~~powershell
corepack pnpm desktop:runtimes --target win32-x64
corepack pnpm build:desktop --bundles nsis
~~~

The equivalent npm Tauri CLI can run from src-tauri with the same build flags. The build hook compiles the local UI. Never ship the executable alone. Include the full resources tree. The source checkout ignores generated binaries, runtime archives and build output.

## Runtime inputs

- Node 24.22.3, Chrome Headless Shell 158.0.8127.88 and FFmpeg/ffprobe n8.1.4-54-gc9f829d653 GPL (2026-12-28 build). The fetch script checks each archive against scripts/checksums.json before extraction. Review licenses and redistribution requirements before distribution.
- HyperFrames CLI and player 0.10.7, GSAP 3.14.2, Claude Agent SDK 0.3.330 and Zod 4.1.12. Asset preparation copies production dependencies from the frozen install on the host and verifies the SDK executable against the same checksum file. Run it again after changing dependencies or the demo. The check compares template contents with the storage template manifest, including the synthesized WAV.
- Debug builds accept PONTA_RESOURCES_DIR, PONTA_NODE_BIN, PONTA_HYPERFRAMES_DIR, PONTA_BROWSER_BIN, PONTA_FFMPEG_BIN and PONTA_FFPROBE_BIN. Use absolute paths. Release builds use packaged resources.

## Verification

On Linux, startup defaults `WEBKIT_DISABLE_DMABUF_RENDERER` to `1` before initializing GTK/WebKit. This avoids a frozen WebKit surface after minimizing and restoring on affected graphics stacks. An explicitly supplied value is preserved. This setting applies to the desktop webview and leaves the MP4 rendering preference unchanged.

If the selected provider key store is unavailable or contains invalid material, the app still opens for local project work. AI settings show a warning and operations requiring credentials remain blocked. Existing encrypted credentials and key files are preserved. Restore access to the original key store, then reopen the app to enable AI again.

Run the following after preparing assets and runtimes.

~~~sh
corepack pnpm test:desktop
corepack pnpm --filter @ponta/desktop-ui typecheck
corepack pnpm --filter @ponta/desktop-ui test:controls
PONTA_REAL_SIDECAR=1 cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test real_sidecar --test render_flow -- --nocapture
~~~

The UI control smoke test uses the prepared Chrome Headless Shell and mocked desktop commands. It checks provider form values and errors, credential clearing, file uploads, the CPU rendering checkbox, assistant selections, disclosures and file-tab keyboard navigation without accessing local user data or contacting an AI provider. Set `STUDIO_TEST_BROWSER` to an alternative Chromium executable when needed.

The Linux integration tests use a scripted gateway and synthetic credentials. Windows build/tests not executed in this environment. Verify reserved filenames, process tree cleanup, WebView2 preview protocol and ranges, NSIS installation and both GPU and software rendering on a Windows runner.

## Long-running AI edits and diagnostics

Ponta Studio sets no time limit on AI edits, including agent startup, provider responses, tool calls and candidate validation. Use Cancel if a request stalls. An active edit occupies the single AI worker until it finishes, fails or is cancelled. The SDK and provider may still enforce their own limits. Turn, cost and response size limits still apply. Provider verification retains its 25-second deadline. Render time limits are unchanged.

To check a slow edit with the bundled SDK, run the following command after preparing resources. A local fixture waits 125 seconds before returning the first edit response. The test then checks preview and apply without contacting a live provider.

~~~sh
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test real_sidecar bundled_sdk_completes_edit_after_two_minutes_without_headers -- --ignored
~~~

The app writes timing metadata to `ponta-studio.log` in Tauri's application log directory. On Linux the default path is `~/.local/share/studio.ponta.desktop/logs/ponta-studio.log`. New diagnostics require restarting an older running executable.

Follow `run_id` from `ai_run_started` to `ai_agent_started`, then use its independent `attempt_id` to correlate provider requests. Each request records DNS progress, dispatch, HTTP status, the first forwarded SSE event, received byte count and completion/drop timing. `provider_request_finished` retains the last stage when an unfinished request is dropped. `provider_attempt_finished` records started/completed request counts, including zero requests. `ai_run_finished` retains the final error and the phase that was active before completion.

No provider address, model name, API key, relay capability, prompt, source text or raw SDK output is recorded. A dispatch without response headers narrows the wait to connection establishment or upstream processing. Headers without forwarded SSE events narrow it to response streaming and local event filtering. Completed responses with no agent return narrow it to later SDK/tool work. These observations alone cannot identify an upstream service's internal cause. The first SSE event may be a keepalive.
