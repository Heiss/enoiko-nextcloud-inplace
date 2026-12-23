#!/usr/bin/env bash
# Nextcloud compatibility suite: does Enoiko answer like Nextcloud 35.0.4?
#
#   run.sh                 compare Enoiko with the recorded golden answers
#   run.sh record          re-record golden/ from the reference container
#   run.sh [record] -k X   extra args go to pytest
#
# Compare mode spins up Postgres (tests/common/spawn-db.sh) and an Enoiko
# server on :8093, seeds the fixture accounts through occ_shim.py and runs
# test_diff.py + test_litmus.py. It does NOT need the Nextcloud container:
# the reference answers are committed under golden/, so CI only needs
# Docker for Postgres.
#
# Record mode starts the pinned reference (nc-reference.sh), seeds it the
# same way and overwrites golden/. Review the golden diff like code: it IS
# the spec change.
#
# Knobs:
#   BUILD_TARGET=debug|release|ci  which target/<dir>/enoiko (default debug)
#   NC_COMPAT_KEEP=1             leave the server / reference running after
#
# Requires: docker, python3 (>= 3.11), curl; litmus optional.

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
COMMON="$REPO_ROOT/tests/common"
WORK="$HERE/.work"
PORT="${NC_COMPAT_PORT:-8093}"
BASE_URL="http://localhost:$PORT"

log() { echo "[nc-compat] $*"; }
die() { echo "[nc-compat] ERROR: $*" >&2; exit 1; }

MODE=compare
if [[ "${1:-}" == "record" ]]; then MODE=record; shift; fi

for bin in docker python3 curl; do
    command -v "$bin" >/dev/null 2>&1 || die "$bin not found"
done
mkdir -p "$WORK"

# ── Python venv (pytest, requests; cryptography for the push keys) ─────────
VENV="$HERE/.venv"
[[ -d "$VENV" ]] || python3 -m venv "$VENV"
if ! "$VENV/bin/python" -c "import pytest, requests, cryptography" 2>/dev/null; then
    "$VENV/bin/pip" install --quiet 'pytest>=8,<9' 'requests>=2.31,<3' 'cryptography>=42,<47'
fi

run_pytest() {
    local target_file="$1"; shift
    (cd "$HERE" && "$VENV/bin/pytest" -p no:cacheprovider -v --tb=short \
        --target-file "$target_file" "$@")
}

# ── record: golden answers from the reference ────────────────────────────────
if [[ "$MODE" == "record" ]]; then
    bash "$HERE/nc-reference.sh" up
    bash "$HERE/nc-reference.sh" seed
    [[ "${NC_COMPAT_KEEP:-0}" == 1 ]] || trap 'bash "$HERE/nc-reference.sh" down' EXIT
    run_pytest "$WORK/nextcloud.json" --record "$@"
    log "golden/ re-recorded — review 'git diff -- $HERE/golden' before committing"
    exit 0
fi

# ── compare: Enoiko against golden/ ──────────────────────────────────────────
SERVER_PID=""
SUITE_EXIT=0
SERVER_LOG="$WORK/server.log"

cleanup() {
    if [[ $SUITE_EXIT -ne 0 && -f "$SERVER_LOG" ]]; then
        log "── server log tail ──"; tail -n 40 "$SERVER_LOG" >&2
    fi
    if [[ "${NC_COMPAT_KEEP:-0}" != 1 ]]; then
        [[ -n "$SERVER_PID" ]] && { kill "$SERVER_PID" 2>/dev/null || true; wait "$SERVER_PID" 2>/dev/null || true; }
        bash "$COMMON/stop-db.sh"
    fi
}
trap cleanup EXIT

bash "$COMMON/spawn-db.sh"

set -a
# shellcheck source=../../../tests/common/server.env
source "$COMMON/server.env"
OXICLOUD_SERVER_PORT=$PORT
OXICLOUD_STORAGE_PATH="$HERE/storage"
# The suite serves its own calendar feed.
ENOIKO_NEXTCLOUD_ALLOW_LOCAL_FEEDS=true
# ... and its own push proxy.
ENOIKO_NEXTCLOUD_ALLOW_LOCAL_PUSH_PROXY=true
# ... and its own Paperless.
ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS=true
# The suite signs in "from" other addresses (suspicious logins).
OXICLOUD_TRUST_PROXY_CIDR=127.0.0.1/32
# Rules may run commands; test_flow_scripts.py has some.
ENOIKO_NEXTCLOUD_FLOW_SCRIPTS=true
# Federation directions still being built are tested before they ship.
ENOIKO_NEXTCLOUD_FEDERATION_UNFINISHED=1
set +a

# shellcheck source=../../../tests/common/wipe-storage.sh
source "$COMMON/wipe-storage.sh"
wipe_storage "$OXICLOUD_STORAGE_PATH"
rm -f "$WORK/enoiko-occ-state.json"

# Any profile dir works when the binary already exists (CI builds
# `--profile ci` → target/ci/enoiko); only debug/release are built here.
BUILD_TARGET="${BUILD_TARGET:-debug}"
BIN="$REPO_ROOT/target/$BUILD_TARGET/enoiko"
if [[ ! -x "$BIN" ]]; then
    log "building enoiko ($BUILD_TARGET)"
    case "$BUILD_TARGET" in
        debug)   (cd "$REPO_ROOT" && cargo build --features dev --bin enoiko) ;;
        release) (cd "$REPO_ROOT" && cargo build --features plugins --release --bin enoiko) ;;
        *) die "BUILD_TARGET must be debug or release" ;;
    esac
fi

log "starting enoiko on :$PORT (log: $SERVER_LOG)"
# From the repo root: static assets and locales resolve relative to it.
(cd "$REPO_ROOT" && exec "$BIN" --config "$COMMON/server.env") >"$SERVER_LOG" 2>&1 &
SERVER_PID=$!
deadline=$(( $(date +%s) + 90 ))
until curl -sf "$BASE_URL/ready" >/dev/null 2>&1; do
    kill -0 "$SERVER_PID" 2>/dev/null || die "enoiko exited during startup"
    [[ $(date +%s) -ge $deadline ]] && die "enoiko not ready within 90s"
    sleep 1
done

# The shim records case-preserving uids (`Alice`) the way the importer
# would, straight into the test database.
export NC_COMPAT_PSQL="docker compose -f $COMMON/docker-compose.test.yml exec -T postgres-test psql -U oxicloud_test -d oxicloud_test"
python3 "$HERE/occ_shim.py" --target enoiko --base-url "$BASE_URL" seed --out "$WORK/enoiko.json"

set +e
run_pytest "$WORK/enoiko.json" "$@"
SUITE_EXIT=$?
set -e
exit "$SUITE_EXIT"
