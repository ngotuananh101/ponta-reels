# Implementation status

## M0 — HyperFrames foundation

**Status:** M0 acceptance checks passed on Linux/amd64 on 2026-12-02. M1 has not started.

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

## Next milestone

Review M0 acceptance evidence before starting M1. M1 is the manual studio path (project/revision lifecycle, source editing, isolated preview, render queue, and download). Prompt-driven generation belongs to M2 and is not required for M1.
