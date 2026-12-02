# Ponta Studio

Ponta Studio is a self-hosted manual video editor built on native HyperFrames compositions. The M1 checkout adds private accounts, a Monaco source editor, immutable revisions, an isolated preview origin and a local CPU render queue. It does not include AI, remote execution or GPU integration. Do not use it for public or untrusted multi-tenant rendering. See [architecture](ARCHITECTURE.md) and [implementation status](IMPLEMENTATION_STATUS.md) for acceptance evidence and open items.

## Private M1 deployment

Use [the M1 environment example](.env.m1.example) in an ignored configuration file. Use two distinct effective HTTPS hosts, preferably on separate registrable domains. Put an operator-controlled TLS VPN/identity-aware gateway on the private Compose `edge` network and route both allowed hosts to `proxy:8080`, preserving `Host`. The app and preview require HTTPS at the browser; traffic from the gateway to the bundled proxy stays on that private network. Do not publish direct API, preview, database, Redis or executor ports. Do not log preview paths or bypass private access checks. No default users are created.

With authentication and gateway routing configured, an operator can provision the dedicated instance explicitly:

```sh
compose() { docker compose -f docker-compose.m1.yml --env-file .env.m1 "$@"; }
compose build api executor proxy
compose up -d --wait postgres redis
compose run --rm --no-deps api node dist/packages/database/migrate.js
# Export OWNER_EMAIL and WORKSPACE_NAME; read OWNER_PASSWORD from your secret manager without echoing it.
compose run --rm --no-deps -e OWNER_EMAIL -e OWNER_PASSWORD -e WORKSPACE_NAME \
  api node dist/apps/api/bootstrap.js
compose up -d --no-build api preview worker executor proxy
```

Use the authenticated studio to create a project, edit and save `index.html`, open the saved preview, render MP4 and download the output. The ZIP export has a root `index.html` and staged dependencies; unpack it into an empty folder and run the pinned HyperFrames CLI there. Do not upload unknown compositions to this trusted-operator release. Upload policy and the isolation rationale are in [ADR 002](docs/adr/002-m1-local-compute.md).

`bash tests/integration/run-m1.sh` provisions a unique test project, generates disposable credentials, builds the pinned images, runs in private networks with zero host ports, and removes its own containers, networks and volumes. The test proxy uses an ephemeral local CA; do not use that configuration for deployment.

Back up the database volume and blob store together with the application stopped, retaining the separately managed deployment secrets. Redis is not authoritative and can be rebuilt from PostgreSQL. Do not run `down --volumes` on a deployed project. If rendering stops, check executor and worker health, disk headroom and job phase; do not mount the Docker socket or enable Internet access on the executor. After updates, run migrations explicitly before starting a new application revision. Backup restoration and public multi-tenant compliance are not part of the verified M1 scope.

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
