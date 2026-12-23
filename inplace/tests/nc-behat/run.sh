#!/usr/bin/env bash
# Nextcloud's own integration suites (Behat, `build/integration`) against Enoiko.
#
#   run.sh                       every suite of suites.txt
#   run.sh sharing               one of them
#   run.sh sharing <file[:line]> one file or scenario of it
#
# The suites are fetched from Nextcloud at the reference's version, never
# copied into this repository. `door.py` stands in front of the server and
# says why it has to.
#
# Knobs:
#   NC_SERVER_DIR=<dir>   a checkout of nextcloud/server to use
#   BUILD_TARGET=debug|release|ci  which target/<dir>/enoiko (default debug)
#
# Requires: docker, python3, git, php (>= 8.2) with composer.

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HERE/../../.." && pwd)"
COMMON="$REPO_ROOT/tests/common"
WORK="$HERE/.work"
VERSION=v35.0.4
SERVER_PORT=8094
# The suites have this one written into them.
DOOR_PORT=8080

log() { echo "[nc-behat] $*"; }
die() { echo "[nc-behat] ERROR: $*" >&2; exit 1; }

for bin in docker python3 git php composer; do
    command -v "$bin" >/dev/null 2>&1 || die "$bin not found"
done
mkdir -p "$WORK/results"

# ── the suites and what they run with ────────────────────────────────────
NC="${NC_SERVER_DIR:-$WORK/server}"
if [[ ! -d "$NC/build/integration" ]]; then
    git clone -q --depth 1 --branch "$VERSION" --filter=blob:none --sparse \
        https://github.com/nextcloud/server "$NC"
    git -C "$NC" sparse-checkout set build/integration core/skeleton
fi
LIBS="$WORK/libs"
if [[ ! -x "$LIBS/vendor/bin/behat" ]]; then
    mkdir -p "$LIBS"
    cp "$HERE/composer.json" "$LIBS/"
    (cd "$LIBS" && composer install -q --no-interaction)
fi
# Where the suites look for their libraries, and for occ.
for dir in "$NC/vendor-bin/behat/vendor" "$NC/3rdparty"; do
    mkdir -p "$dir"
    echo "<?php require_once '$LIBS/vendor/autoload.php';" >"$dir/autoload.php"
done
mkdir -p "$NC/build/integration/work/local_storage"
cp "$HERE/console.php" "$NC/console.php"

PIDS=()
cleanup() {
    for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
    wait 2>/dev/null || true
    [[ "${NC_BEHAT_KEEP_DB:-0}" == 1 ]] || bash "$COMMON/stop-db.sh"
}
trap cleanup EXIT

bash "$COMMON/spawn-db.sh"
set -a
# shellcheck source=../../../tests/common/server.env
source "$COMMON/server.env"
OXICLOUD_SERVER_PORT=$SERVER_PORT
OXICLOUD_STORAGE_PATH="$HERE/storage"
# The passwords of the suites are "admin" and "123456", and they try wrong
# ones too.
OXICLOUD_AUTH_MIN_PASSWORD_LENGTH=5
OXICLOUD_LOCKOUT_MAX_FAILURES=1000000
ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS=true
# Upstream's tests want small uploads refused; the suites send parts of 5 to
# 9 MB.
OXICLOUD_CHUNK_MAX_BYTES=104857600
OXICLOUD_DIRECT_PUT_MAX_BYTES=104857600
set +a
mkdir -p "$OXICLOUD_STORAGE_PATH"
# shellcheck source=../../../tests/common/wipe-storage.sh
source "$COMMON/wipe-storage.sh"
wipe_storage "$OXICLOUD_STORAGE_PATH"

BIN="$REPO_ROOT/target/${BUILD_TARGET:-debug}/enoiko"
[[ -x "$BIN" ]] || die "$BIN is missing: build it first"
(cd "$REPO_ROOT" && exec "$BIN" --config "$COMMON/server.env") >"$WORK/server.log" 2>&1 &
PIDS+=($!)
for _ in $(seq 90); do
    curl -sf "http://localhost:$SERVER_PORT/ready" >/dev/null && break
    kill -0 "${PIDS[0]}" 2>/dev/null || die "enoiko exited during startup, see $WORK/server.log"
    sleep 1
done
curl -sf -o /dev/null -H 'Content-Type: application/json' "http://localhost:$SERVER_PORT/api/setup" \
    -d "{\"username\":\"admin\",\"password\":\"admin\",\"email\":\"admin@example.com\"}" ||
    die "the administrator was not set up"
python3 "$HERE/door.py" "$DOOR_PORT" "$SERVER_PORT" "$NC/core/skeleton" 2>"$WORK/door.log" &
PIDS+=($!)

# ── run ──────────────────────────────────────────────────────────────────
mapfile -t SUITES < <(grep -vE '^(#|$)' "$HERE/suites.txt")
[[ $# -gt 0 ]] && { SUITES=("$1"); shift; }
export TEST_SERVER_URL="http://localhost:$DOOR_PORT/ocs/"
for suite in "${SUITES[@]}"; do
    log "$suite"
    rm -f "$WORK/results/$suite.txt"
    (cd "$NC/build/integration" &&
        timeout 1500 php "$LIBS/vendor/bin/behat" -c config/behat.yml --strict --no-colors -f pretty -s "$suite" "$@") \
        >"$WORK/results/$suite.txt" 2>&1 || true
    tail -n 4 "$WORK/results/$suite.txt"
done
