#!/usr/bin/env bash
# The Nextcloud 35.0.4 reference instance the differential suite records
# its golden answers from.
#
#   nc-reference.sh up      start (idempotent) and configure
#   nc-reference.sh seed    create the fixture accounts → .work/nextcloud.json
#   nc-reference.sh down    remove the container and its volume
#
# Everything that decides what Nextcloud answers is pinned here: the image
# digest, and the app releases with their sha256. Changing a pin changes the
# spec, so it is a deliberate commit that also re-records golden/.
#
# The app set is the one a typical self-hosted instance runs (see the OKF
# concept inplace/docs/decisions/nextcloud-35-is-the-spec.md): shipped apps
# as the image enables them, minus `office`, `firstrunwizard` and
# `nextcloud_announcements`, plus
# notes / calendar / contacts from their GitHub releases. SQLite is enough — the suite compares wire behaviour, and the
# database engine does not change it.
#
# Requires: docker, curl, sha256sum, python3

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
CONTAINER="${NC_REF_CONTAINER:-nc-compat-ref}"
PORT="${NC_REF_PORT:-8095}"
BASE_URL="http://localhost:$PORT"
WORK="$HERE/.work"

# nextcloud:35.0.4-apache, pinned by digest (tags are mutable).
IMAGE="nextcloud@sha256:5595ae2387a168ecb18f68deb26bd6d18da38e10da689a1b229cc74a231a40cc"

# app  version  sha256 of the release tarball
APPS=(
  "notes    v6.1.2  f5ecc32c73f2f2ec9fff9e6246aea23a1b426dbd6436d22955d38e849a40ba59"
  "calendar v6.7.1  8fcbbf54ef7a7965e28f090bb2e3605f9f130e5714d1f15c3d85745ddda2fe3c"
  "contacts v8.10.2 6f38ac5ab51bcab300def212b9cf71d72cdc99e83282ce928b15f812a7922e0e"
  "impersonate v6.0.0 03fe448867e07bf4e6e3dd95f3550f8a07b5c89683a2baf1382b1cd5cf0a17bd"
  "integration_paperless v1.0.14 293f57dda0afc91e4222c38adb51b0bc846ec9409730a979ba0751e371872ea4"
  "files_automatedtagging v6.0.1 1e0f3a86b44be79a0dba7a6ab94f219244e14b7135f731f74fdb4b4344d0f489"
  "workflow_script v6.1.0 aca2e61b7e30a05a6b2998592de17ca39f7b2f9764cfd4ed3b5786dd15719a2e"
)
# nextcloud_announcements posts a notification into every new account, which
# would make the notifications listing depend on the image, not the protocol.
# One more "name version sha256" entry, for the importer suite.
[[ -n "${NC_REF_EXTRA_APP:-}" ]] && APPS+=("$NC_REF_EXTRA_APP")
DISABLE_APPS=(office firstrunwizard nextcloud_announcements)

# Reference admin — NOT a real secret; matches fixtures/users.json.
ADMIN_USER=admin
ADMIN_PASSWORD='CompatAdmin1!'

log() { echo "[nc-reference] $*"; }
die() { echo "[nc-reference] ERROR: $*" >&2; exit 1; }
occ() { docker exec -u www-data "$CONTAINER" php occ --no-interaction "$@"; }

up() {
    if docker ps --format '{{.Names}}' | grep -qx "$CONTAINER"; then
        log "already running at $BASE_URL"
    else
        docker rm -f "$CONTAINER" >/dev/null 2>&1 || true
        log "starting $IMAGE as $CONTAINER on :$PORT"
        # The importer suite (inplace/tests/nc-import/) runs the same
        # reference on MariaDB; NC_REF_DOCKER_ARGS then replaces the SQLite
        # setting with its network, volume and MYSQL_* arguments.
        local db_args=(-e SQLITE_DATABASE=nextcloud)
        [[ -n "${NC_REF_DOCKER_ARGS:-}" ]] && read -ra db_args <<<"$NC_REF_DOCKER_ARGS"
        docker run -d --name "$CONTAINER" -p "$PORT:80" "${db_args[@]}" \
            -e NEXTCLOUD_ADMIN_USER="$ADMIN_USER" \
            -e NEXTCLOUD_ADMIN_PASSWORD="$ADMIN_PASSWORD" \
            -e NEXTCLOUD_TRUSTED_DOMAINS="localhost 127.0.0.1" \
            "$IMAGE" >/dev/null
    fi

    log "waiting for installation"
    local deadline=$(( $(date +%s) + 300 ))
    until curl -sf "$BASE_URL/status.php" | grep -q '"installed":true'; do
        [[ $(date +%s) -ge $deadline ]] && die "not installed within 300s (docker logs $CONTAINER)"
        sleep 3
    done

    # New accounts start empty: skeleton files would make every listing
    # depend on the image's sample content.
    occ config:system:set skeletondirectory --value='' >/dev/null
    occ config:system:set templatedirectory --value='' >/dev/null
    # The suite fires requests faster than a person; brute-force throttling
    # would turn that into 429s that no real client sees.
    occ config:system:set auth.bruteforce.protection.enabled --type=boolean --value=false >/dev/null
    # Same for its limit of ten new calendars per hour.
    occ config:app:set dav rateLimitCalendarCreation --type=integer --value=100000 >/dev/null

    mkdir -p "$WORK/apps"
    for entry in "${APPS[@]}"; do
        read -r app version sha <<<"$entry"
        if occ app:list --output=json | python3 -c "import json,sys; sys.exit(0 if '$app' in json.load(sys.stdin)['enabled'] else 1)"; then
            continue
        fi
        local tarball="$WORK/apps/$app-$version.tar.gz"
        if [[ ! -f "$tarball" ]]; then
            log "downloading $app $version"
            curl -sSfL -o "$tarball" \
                "https://github.com/nextcloud-releases/$app/releases/download/$version/$app-$version.tar.gz"
        fi
        echo "$sha  $tarball" | sha256sum -c --quiet - || die "$app $version: checksum mismatch"
        local unpack="$WORK/apps/$app-$version"
        rm -rf "$unpack" && mkdir -p "$unpack"
        tar -xzf "$tarball" -C "$unpack"
        docker cp "$unpack/$app" "$CONTAINER:/var/www/html/custom_apps/"
        docker exec "$CONTAINER" chown -R www-data:www-data "/var/www/html/custom_apps/$app"
        occ app:enable "$app" >/dev/null
        log "enabled $app $version"
    done
    for app in "${DISABLE_APPS[@]}"; do occ app:disable "$app" >/dev/null 2>&1 || true; done
    log "ready: $(curl -s "$BASE_URL/status.php")"
}

seed() {
    python3 "$HERE/occ_shim.py" --target nextcloud --base-url "$BASE_URL" --container "$CONTAINER" \
        seed --out "$WORK/nextcloud.json"
}

down() {
    docker rm -f -v "$CONTAINER" >/dev/null 2>&1 || true
    log "removed $CONTAINER"
}

case "${1:-}" in
    up) up ;;
    seed) seed ;;
    down) down ;;
    *) die "usage: $0 up|seed|down" ;;
esac
