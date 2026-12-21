#!/usr/bin/env bash
# Smoke test for the FROM scratch image: it boots against a real Postgres,
# answers like Nextcloud on /status.php, runs unprivileged and carries no
# shell. Usage: verify-scratch-image.sh <image>
set -euo pipefail

IMAGE="${1:?usage: verify-scratch-image.sh <image>}"
NET="enoiko-scratch-$$"
PG="enoiko-scratch-pg-$$"
APP="enoiko-scratch-app-$$"

fail() { printf '❌ %s\n' "$1" >&2; docker logs "$APP" 2>&1 | tail -40 >&2 || true; exit 1; }
ok()   { printf '✅ %s\n' "$1"; }
cleanup() { docker rm -f "$APP" "$PG" >/dev/null 2>&1 || true; docker network rm "$NET" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker image ls "$IMAGE"

# There is nothing to run but the binary.
if docker run --rm --entrypoint /bin/sh "$IMAGE" -c true >/dev/null 2>&1; then
    fail "/bin/sh exists in the image — it is not a scratch image"
fi
ok "no shell in the image"

user="$(docker image inspect "$IMAGE" --format '{{ .Config.User }}')"
[ "$user" = "1001:1001" ] || fail "image user is '$user', expected 1001:1001"
ok "runs as 1001:1001"

docker run --rm "$IMAGE" enoiko --version || fail "'enoiko --version' did not run"
ok "binary found through PATH, no loader needed"

docker network create "$NET" >/dev/null
docker run -d --name "$PG" --network "$NET" \
    -e POSTGRES_USER=enoiko -e POSTGRES_PASSWORD=enoiko -e POSTGRES_DB=enoiko \
    postgres:17-alpine >/dev/null
for _ in $(seq 60); do
    docker exec "$PG" pg_isready -U enoiko -d enoiko >/dev/null 2>&1 && break
    sleep 1
done

docker run -d --name "$APP" --network "$NET" -p 127.0.0.1:18086:8086 \
    -e OXICLOUD_DB_CONNECTION_STRING="postgres://enoiko:enoiko@$PG:5432/enoiko" \
    -e OXICLOUD_JWT_SECRET="scratch-smoke-test-secret-minimum-32-chars" \
    -e OXICLOUD_NEXTCLOUD_ENABLED=true \
    "$IMAGE" >/dev/null

deadline=$(( $(date +%s) + 120 ))
until curl -sf http://127.0.0.1:18086/ready >/dev/null 2>&1; do
    [ "$(docker inspect -f '{{ .State.Running }}' "$APP")" = "true" ] || fail "enoiko exited during startup"
    [ "$(date +%s)" -ge "$deadline" ] && fail "enoiko not ready within 120s"
    sleep 1
done
ok "boots, migrates the database and reports ready"

# Read the uid from the host's /proc: `docker top -o uid` needs a pid
# column, and the image has no `id` to ask from inside.
pid="$(docker inspect -f '{{ .State.Pid }}' "$APP")"
pid_uid="$(awk '/^Uid:/ { print $2 }' "/proc/$pid/status")"
[ "$pid_uid" = "1001" ] || fail "server process runs as uid '$pid_uid', expected 1001"
ok "server process is unprivileged"

curl -sf http://127.0.0.1:18086/status.php | tee /dev/stderr | grep -q '"installed":true' \
    || fail "/status.php does not answer like Nextcloud"
echo
ok "/status.php answers"

curl -sf http://127.0.0.1:18086/ -o /dev/null || fail "the SPA is not served from /app/static"
ok "SPA served"

printf '\n✅ scratch image verified: %s\n' "$IMAGE"
