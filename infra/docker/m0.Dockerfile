FROM mwader/static-ffmpeg:8.0.1@sha256:252705ff88532fa338e7065c21792756552f8fe7c212f84bc503d3c340689594 AS ffmpeg
FROM mcr.microsoft.com/playwright:v1.61.1-noble@sha256:5b8f294aff9041b7191c34a4bab3ac270157a28774d4b0660e9743297b697e48 AS browser

FROM node:24.22.3-bookworm-slim@sha256:873f586f3794f52281bd039bf02c048a0be08fde619338f9941bad1eb6b34530
ENV CI=true \
    PLAYWRIGHT_BROWSERS_PATH=/opt/playwright \
    HYPERFRAMES_BROWSER_PATH=/usr/local/bin/ponta-chromium-headless \
    PNPM_CONFIG_VERIFY_DEPS_BEFORE_RUN=false \
    HYPERFRAMES_CHROME_SANDBOX=0
COPY --from=ffmpeg /ffmpeg /ffprobe /usr/local/bin/
COPY --from=browser /ms-playwright/chromium_headless_shell-1228/ /opt/playwright/chromium_headless_shell-1228/
RUN npm install --global --ignore-scripts pnpm@12.18.0
WORKDIR /workspace
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY packages/hyperframes/package.json packages/hyperframes/package.json
RUN pnpm install --frozen-lockfile \
    && pnpm exec playwright-core install-deps chromium \
    && shell_path="$(find "$PLAYWRIGHT_BROWSERS_PATH" -type f -name chrome-headless-shell -print -quit)" \
    && test -x "$shell_path" \
    && ln -s "$shell_path" "$HYPERFRAMES_BROWSER_PATH" \
    && rm -rf /var/lib/apt/lists/*
COPY tsconfig.json tsconfig.build.json eslint.config.mjs ./
COPY packages/ packages/
COPY apps/ apps/
COPY tests/ tests/
COPY fixtures/ fixtures/
RUN chown -R node:node /workspace
USER node
CMD ["pnpm", "smoke"]
