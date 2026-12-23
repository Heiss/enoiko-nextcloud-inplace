#!/usr/bin/env bash
# Importer suite: does an account look the same to its clients after
# `enoiko nextcloud import`?
#
#   run.sh             source.sh up if needed, fresh Enoiko database, import,
#                      compare (verify.py)
#   run.sh --reseed    build the Nextcloud source from scratch first
#   run.sh rehearsal   the whole move, in the playbook's order (rehearse.py):
#                      Nextcloud goes on running until the switch. Uses the
#                      source up; the next run builds a new one.
#   run.sh bulk …      a large generated account: speed, memory, and going on
#                      after being killed (bulk.py, which takes the rest)
#
# The source is built once and kept, so the importer can be run over and
# over against the same data; every run starts from an empty Enoiko.
#
# Knobs: BUILD_TARGET=debug|release|ci (default debug, must be built),
#        NC_IMPORT_DB=mariadb|pgsql|sqlite, the database under Nextcloud,
#        NC_IMPORT_STORAGE=disk|s3, where Nextcloud keeps its files,
#        NC_IMPORT_KEEP=1 leaves server and databases running.
#
# Requires: docker, python3 (>= 3.11); the rehearsal also nextcloudcmd

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
COMMON="$REPO_ROOT/tests/common"
WORK="$HERE/.work"
PORT="${NC_IMPORT_PORT:-8097}"
BIN="$REPO_ROOT/target/${BUILD_TARGET:-debug}/enoiko"

log() { echo "[nc-import] $*"; }
die() { echo "[nc-import] ERROR: $*" >&2; exit 1; }
[[ -x "$BIN" ]] || die "$BIN is not built (cargo build --features dev --bin enoiko)"

if [[ "${1:-}" == "--reseed" || ! -f "$WORK/expected.json" || ! -d "$WORK/source/data" ]] \
    || [[ "$(cat "$WORK/source/engine" 2>/dev/null)" != "${NC_IMPORT_DB:-mariadb} ${NC_IMPORT_STORAGE:-disk}" ]] \
    || { [[ "${NC_IMPORT_STORAGE:-disk}" == s3 ]] && ! docker ps --format '{{.Names}}' | grep -qx nc-import-s3; } \
    || { [[ "${NC_IMPORT_DB:-mariadb}" != sqlite ]] && ! docker ps --format '{{.Names}}' | grep -qx nc-import-db; }; then
    bash "$HERE/source.sh" up
fi

cleanup() {
    local code=$?
    if [[ $code -ne 0 && -f "$WORK/server.log" ]]; then
        log "── server log tail ──"; tail -n 30 "$WORK/server.log" >&2
    fi
    [[ "${NC_IMPORT_KEEP:-0}" == 1 ]] && return
    bash "$COMMON/stop-db.sh" >/dev/null 2>&1 || true
}
trap cleanup EXIT
rm -f "$WORK/server.log"

bash "$COMMON/spawn-db.sh" >"$WORK/db.log" 2>&1 || { cat "$WORK/db.log" >&2; exit 1; }
set -a
# shellcheck source=../../../tests/common/server.env
source "$COMMON/server.env"
OXICLOUD_SERVER_PORT=$PORT
ENOIKO_NEXTCLOUD_FLOW_SCRIPTS=true
OXICLOUD_STORAGE_PATH="$WORK/storage"
OXICLOUD_NEXTCLOUD_INSTANCE_ID="$(sed -n "s/.*'instanceid' => '\(.*\)'.*/\1/p" "$WORK/source/config/config.php")"
ENOIKO_NEXTCLOUD_DB_URL="$(cat "$WORK/source/db-url")"
# shellcheck source=/dev/null
source "$WORK/source/s3.env"
set +a
rm -rf "$WORK/storage"
mkdir -p "$WORK/storage"

# The scenario itself — what is imported when, when the server restarts, and
# what must hold after each step — is in verify.py, next to its assertions.
export NC_IMPORT_CLI="$BIN" NC_IMPORT_SOURCE="$WORK/source"
export NC_IMPORT_PSQL="docker compose -f $COMMON/docker-compose.test.yml exec -T postgres-test psql -U oxicloud_test -d oxicloud_test"
export NC_IMPORT_SERVER_LOG="$WORK/server.log" NC_IMPORT_KEEP="${NC_IMPORT_KEEP:-0}"
cd "$REPO_ROOT"  # the server serves its assets from here
if [[ "${1:-}" == rehearsal ]]; then
    export NC_REF_CONTAINER=nc-import-nextcloud NC_IMPORT_WORK="$WORK" NC_IMPORT_SOURCE=/var/www/html
    NEXTCLOUD="http://localhost:${NC_IMPORT_NC_PORT:-8096}"
    log "starting the prepared Nextcloud again"
    # It goes on from here, so it no longer matches expected.json.
    rm -f "$WORK/source/engine"
    docker start "$NC_REF_CONTAINER" >/dev/null
    for _ in $(seq 60); do curl -sf "$NEXTCLOUD/status.php" >/dev/null && break; sleep 1; done
    # As an operator does it: a container that sees Nextcloud's volume,
    # read-only, as a member of the web server's group.
    names=$(compgen -e | grep -E '^(OXICLOUD|ENOIKO|OBJECTSTORE)_' | sed 's/^/-e /' | tr '\n' ' ')
    export NC_IMPORT_RUN="docker run --rm --network host --user $(id -u):$(id -g) --group-add 33 \
--volumes-from $NC_REF_CONTAINER:ro -v $REPO_ROOT:$REPO_ROOT -w $REPO_ROOT -e RUST_LOG $names \
--entrypoint $BIN $(docker inspect -f '{{.Image}}' "$NC_REF_CONTAINER")"
    python3 "$HERE/rehearse.py" --base-url "http://localhost:$PORT" --nextcloud-url "$NEXTCLOUD" \
        --server-config "$COMMON/server.env" --expected "$WORK/expected.json"
    exit
fi
if [[ "${1:-}" == bulk ]]; then
    [[ "${NC_IMPORT_DB:-mariadb} ${NC_IMPORT_STORAGE:-disk}" == @(mariadb|pgsql)\ disk ]] \
        || die "bulk needs MariaDB or PostgreSQL, and files on disk"
    python3 "$HERE/bulk.py" --base-url "http://localhost:$PORT" \
        --server-config "$COMMON/server.env" "${@:2}"
    exit
fi
python3 "$HERE/verify.py" --base-url "http://localhost:$PORT" \
    --server-config "$COMMON/server.env" --expected "$WORK/expected.json"
