FROM mwader/static-ffmpeg:8.0.1@sha256:252705ff88532fa338e7065c21792756552f8fe7c212f84bc503d3c340689594 AS ffmpeg
FROM mcr.microsoft.com/playwright:v1.61.1-noble@sha256:5b8f294aff9041b7191c34a4bab3ac270157a28774d4b0660e9743297b697e48 AS browser
FROM node:24.22.3-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530 AS build
ENV CI=true PNPM_CONFIG_VERIFY_DEPS_BEFORE_RUN=false
WORKDIR /workspace
RUN npm install --global --ignore-scripts pnpm@12.18.0
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY packages/hyperframes/package.json packages/hyperframes/package.json
RUN pnpm install --frozen-lockfile
COPY tsconfig.json tsconfig.build.json eslint.config.mjs ./
COPY packages/ packages/
COPY apps/ apps/
COPY tests/ tests/
COPY fixtures/ fixtures/
RUN pnpm build

FROM build AS media
COPY --from=ffmpeg /ffmpeg /ffprobe /usr/local/bin/
COPY --from=browser /ms-playwright/chromium_headless_shell-1228/ /opt/playwright/chromium_headless_shell-1228/
ENV PLAYWRIGHT_BROWSERS_PATH=/opt/playwright HYPERFRAMES_BROWSER_PATH=/usr/local/bin/ponta-chromium-headless HYPERFRAMES_CHROME_SANDBOX=0
RUN pnpm exec playwright-core install-deps chromium \
    && shell_path="$(find "$PLAYWRIGHT_BROWSERS_PATH" -type f -name chrome-headless-shell -print -quit)" \
    && test -x "$shell_path" && ln -s "$shell_path" "$HYPERFRAMES_BROWSER_PATH" \
    && rm -rf /var/lib/apt/lists/*
RUN install -d -o node -g node -m 0750 /data/blobs /exchange
USER node

FROM build AS studio
RUN install -d -o node -g node -m 0750 /data/blobs /exchange
USER node

FROM caddy:2.10.2-alpine@sha256:4c6e91c6ed0e2fa03efd5b44747b625fec79bc9cd06ac5235a779726618e530d AS proxy
COPY --from=build /workspace/apps/web/dist /srv/web
COPY infra/docker/Caddyfile.m1 /etc/caddy/Caddyfile
COPY infra/docker/Caddyfile.test-m1 /etc/caddy/Caddyfile.test