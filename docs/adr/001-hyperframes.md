# ADR 001: HyperFrames integration and M0 isolation

**Status:** Accepted for M0 only. See [implementation status](../../IMPLEMENTATION_STATUS.md) for verification evidence.

## Decision

Pin `hyperframes`, `@hyperframes/player`, and `@hyperframes/sdk` to `0.10.7` in one pnpm lockfile. Use the SDK for source edits, the Player for playback, and the CLI for rendering. No lower-level render fork and no required AI or hosted-service credentials. The chosen Node 24 LTS version is `24.22.3`; the CLI and its `undici` dependency both declare a minimum of Node `22.19.0`.

### Installed interfaces

| Package | Interface used |
|---|---|
| `@hyperframes/sdk` | `await openComposition(html)`, `getElement(id)`, `setText(id, value)`, `serialize()`. `find({ text })` is used in the round-trip test. |
| `@hyperframes/player` | Import the registered `hyperframes-player` element. Use `src`, `sandbox-origin="opaque"`, the `ready` event, `duration`, `currentTime`, `seek(seconds)`, `play()`, and `pause()`. |
| `hyperframes` | Run the installed `bin/hyperframes.mjs` with Node and an argument array. `check --json --no-browser-gpu` must pass its browser phase; static lint alone does not satisfy acceptance. `render --output <path> --fps 30 --quality high --workers 1 --no-browser-gpu --no-best-effort` produces the MP4. |

The browser smoke serves the Player's standalone `script` bundle (`hyperframes-player.global.js`); the ESM entry requires sibling chunks and cannot be served as a single file. The Player shell and composition are served by separate loopback origins inside the container. For cross-origin loading, stage the runtime on the composition origin; the currently bundled runtime file is `dist/hyperframe.runtime.iife.js`, located relative to the CLI's exported `package.json`. That file is not a public export. Its path is isolated in the smoke integration and must be rechecked on upgrades. Local GSAP and WAV are staged into the smoke bundle; no CDN is needed at runtime.

The pinned Playwright Core `1.61.1` package drives Chromium Headless Shell `149.0.7827.55` (revision `1228`). The shell comes from the matching digest-pinned Microsoft Playwright image; `playwright-core install-deps chromium` installs the OS libraries in the final image. The image also includes FFmpeg `8.0.1` and its matching `ffprobe` from a digest-pinned `mwader/static-ffmpeg` image. This replaces the initial upstream GitHub archive download, which failed in the build network, without adding a runtime download. `ffprobe` validates the format, streams and duration; `ffmpeg -xerror` decodes both streams rather than treating metadata alone as proof of a usable file.

## Isolation and release limit

This milestone proves a **trusted fixture** workflow only. The browser and CLI run as a non-root user inside a disposable Docker container with no external network or host mounts, dropped capabilities, and no new privileges. The browser sandbox is disabled within that container because the smoke configuration does not grant the privileges Chromium requires to start its sandbox. An opaque iframe and these container flags do not establish a production isolation boundary for hostile compositions.

Do not expose uploads, rendering, or preview publicly or run code from untrusted users with this setup. Restrict any development use to a trusted operator and trusted compositions. Before public or multi-tenant support, deliver a separate credential-free renderer, resource and time limits, process-tree cancellation, restricted per-job input/output, and a dedicated preview origin with a tested browser policy and explicit message validation. Do not expose a Docker socket to either an app or a renderer. No production executor, session bridge, or asset-grant mechanism ships in M0.

## Upgrade checklist

Confirm package exports and Node engines, verify runtime packaging and browser resolution, rerun lint/typecheck/unit tests/build and isolated browser/render smoke, and record any changed API or CLI flags. Re-test isolation guarantees separately before expanding who can submit code.
