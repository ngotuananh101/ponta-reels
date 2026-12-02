#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
project="ponta-m1-test-$(date +%s)-$$"
export STUDIO_IMAGE="$project:studio" EXECUTOR_IMAGE="$project:executor" PROXY_IMAGE="$project:proxy"
export POSTGRES_PASSWORD="$(openssl rand -hex 24)" PREVIEW_SIGNING_KEY="$(openssl rand -hex 32)"
export DATABASE_URL="postgresql://ponta:${POSTGRES_PASSWORD}@postgres:5432/ponta"
export STUDIO_HOST=studio.test PREVIEW_HOST=preview.test
export APP_URL="https://${STUDIO_HOST}:8443" PREVIEW_ORIGIN="https://${PREVIEW_HOST}:8443"
export OWNER_EMAIL=operator@example.invalid OTHER_EMAIL=other@example.invalid
export OWNER_PASSWORD="$(openssl rand -hex 24)" OTHER_PASSWORD="$(openssl rand -hex 24)"
compose=(docker compose -p "$project" -f docker-compose.m1.yml -f docker-compose.test-m1.yml)
cleanup() {
  local code=$?
  if (( code != 0 )); then "${compose[@]}" logs --no-color --tail 50 api preview proxy worker executor || true; fi
  "${compose[@]}" down --volumes --remove-orphans --timeout 10 || true
  docker image rm "$STUDIO_IMAGE" "$EXECUTOR_IMAGE" "$PROXY_IMAGE" >/dev/null 2>&1 || true
}
trap cleanup EXIT
"${compose[@]}" config --quiet
"${compose[@]}" build api executor proxy
"${compose[@]}" up -d --wait postgres redis
"${compose[@]}" run --rm --no-deps api node dist/packages/database/migrate.js
"${compose[@]}" run --rm --no-deps -e OWNER_EMAIL -e OWNER_PASSWORD -e WORKSPACE_NAME=Integration api node dist/apps/api/bootstrap.js
"${compose[@]}" run --rm --no-deps -e OWNER_EMAIL="$OTHER_EMAIL" -e OWNER_PASSWORD="$OTHER_PASSWORD" -e WORKSPACE_NAME=Foreign api node dist/apps/api/bootstrap.js
"${compose[@]}" up -d --no-build api preview worker executor proxy
for _ in $(seq 1 40); do
  if "${compose[@]}" exec -T api node -e 'fetch("http://127.0.0.1:8080/api/v1/health/ready").then(r => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))' >/dev/null 2>&1; then break; fi
  sleep 0.5
done
"${compose[@]}" run --rm --no-deps -e OWNER_EMAIL -e OWNER_PASSWORD -e OTHER_EMAIL -e OTHER_PASSWORD journey
"${compose[@]}" restart postgres redis api preview worker executor proxy
for _ in $(seq 1 40); do
  if "${compose[@]}" exec -T api node -e 'fetch("http://127.0.0.1:8080/api/v1/health/ready").then(r => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))' >/dev/null 2>&1; then break; fi
  sleep 0.5
done
"${compose[@]}" run --rm --no-deps -e OWNER_EMAIL -e OWNER_PASSWORD -e OTHER_EMAIL -e OTHER_PASSWORD -e CHECK_RESTART=1 journey
docker run --rm --init --network none --cap-drop ALL --security-opt no-new-privileges \
  --shm-size=256m "$EXECUTOR_IMAGE" node dist/tests/render/smoke.js
