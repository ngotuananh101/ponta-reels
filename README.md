# Ponta Studio

Ponta Studio is a proposed self-hosted video editor built on native HyperFrames compositions. This checkout targets **M0: the integration foundation**. It does not yet provide an editor UI, public preview or render API, accounts, or AI integration. See [architecture](ARCHITECTURE.md) and [implementation status](IMPLEMENTATION_STATUS.md).

## Workspace checks

Use Node.js `24.22.3` and pnpm `12.18.0`. The workspace pins the CLI, Player, and SDK at `0.10.7`.

```sh
pnpm install --frozen-lockfile
pnpm lint
pnpm typecheck
pnpm test
pnpm build
```

## Real browser and render smoke test

The build installs locked JavaScript dependencies and copies Chromium Headless Shell and FFmpeg/ffprobe from digest-pinned images. The runtime container has no external network, host ports, or host mounts. Its temporary loopback listeners serve only the bundled test files. No Claude account, AI key, or registered HyperFrames account is required.

```sh
docker build -f infra/docker/m0.Dockerfile -t ponta-studio-m0 .
docker run --rm --init --network none --cap-drop ALL --security-opt no-new-privileges \
  --shm-size=256m ponta-studio-m0
```

The smoke runner stages [the native fixture](fixtures/demo/index.html) with a local animation dependency and generated WAV, edits the title with the SDK, checks it with the CLI, and exercises the Player's ready, seek, play, and pause behavior. It renders an MP4, checks the frame rate, dimensions, duration, and codecs with `ffprobe`, and decodes both streams with FFmpeg. The temporary bundle and MP4 are deleted; the command prints the output metadata. See [the integration decision](docs/adr/001-hyperframes.md) for exact interfaces and isolation limits.

## Optional development services

The Compose file provides only disposable PostgreSQL and Redis. Neither publishes a host port; both use a private internal network and temporary storage. These services are not needed by the M0 smoke. They are **not** a production or persistence configuration. To verify them intentionally under a unique temporary project:

```sh
project="ponta-m0-dev-$(date +%s)-$$"
trap 'docker compose -p "$project" down --volumes' EXIT
docker compose -p "$project" config --quiet
docker compose -p "$project" up --wait --wait-timeout 60
docker compose -p "$project" ps
```

Run those lines in a disposable shell so the exit trap removes the containers, network, and any project-local volumes. Defaults and optional overrides are documented in [.env.example](.env.example).

## Troubleshooting

- Build fails while fetching a dependency: permit the build environment to reach the npm registry, Debian's package mirrors, Docker Hub, and Microsoft Container Registry. The **run** command still needs `--network none`.
- Browser check or launch fails: rebuild the image and use the bundled browser. Do not work around a failure by adding `--privileged`, sharing the host network, or mounting sensitive files.
- PostgreSQL or Redis is unreachable on a host port: that is intentional. Only containers attached to the development network can reach the service names `postgres` and `redis`.
