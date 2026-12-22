#!/usr/bin/env bash
# The Nextcloud the importer is tested against: the pinned 35.0.4 reference
# on MariaDB (NC_IMPORT_DB=pgsql|sqlite for the others), filled with prepared data (seed.py), then stopped.
#
#   source.sh up      start database + Nextcloud, seed, export to .work/source/
#   source.sh down    remove both containers and the network
#
# What the importer gets is what an operator has after stopping their
# Nextcloud: the database server, config/config.php and the data directory.
# The export is a copy, so an import can be repeated without re-seeding.
#
# Requires: docker, curl, python3

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$HERE/.work"
NET=nc-import-net
export NC_REF_CONTAINER=nc-import-nextcloud
export NC_REF_PORT="${NC_IMPORT_NC_PORT:-8096}"
DB_CONTAINER=nc-import-db
ENGINE="${NC_IMPORT_DB:-mariadb}"
DB_PORT="${NC_IMPORT_DB_PORT:-3307}"
# mariadb:11.4, pinned by digest (tags are mutable).
MARIADB_IMAGE="mariadb@sha256:a106fece95d9c406df814614fb6c7922df0687a04b38810c794223e12758eca0"
# postgres:18.2-alpine3.23, the image of tests/common.
PGSQL_IMAGE="postgres@sha256:035b9ab53cfa147d7202b61f5f7782b939ae815b7d6bc81c96b7b42ff1fca950"
REFERENCE="$HERE/../nc-compat/nc-reference.sh"

log() { echo "[nc-import source] $*"; }

down() {
    docker rm -f -v "$NC_REF_CONTAINER" "$DB_CONTAINER" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK/source"
}

up() {
    down
    mkdir -p "$WORK/source"
    docker network create "$NET" >/dev/null
    # Test-only credentials, reachable from this machine alone.
    local db_args url ready
    case "$ENGINE" in
        mariadb)
            docker run -d --name "$DB_CONTAINER" --network "$NET" -p "127.0.0.1:$DB_PORT:3306" \
                -e MARIADB_DATABASE=nextcloud -e MARIADB_USER=nextcloud \
                -e MARIADB_PASSWORD=nextcloud -e MARIADB_RANDOM_ROOT_PASSWORD=1 \
                "$MARIADB_IMAGE" --transaction-isolation=READ-COMMITTED >/dev/null
            ready=(mariadb -h127.0.0.1 -unextcloud -pnextcloud nextcloud -e 'SELECT 1')
            db_args="-e MYSQL_HOST=$DB_CONTAINER -e MYSQL_DATABASE=nextcloud -e MYSQL_USER=nextcloud -e MYSQL_PASSWORD=nextcloud"
            url="mysql://nextcloud:nextcloud@127.0.0.1:$DB_PORT/nextcloud" ;;
        pgsql)
            docker run -d --name "$DB_CONTAINER" --network "$NET" -p "127.0.0.1:$DB_PORT:5432" \
                -e POSTGRES_DB=nextcloud -e POSTGRES_USER=nextcloud -e POSTGRES_PASSWORD=nextcloud \
                "$PGSQL_IMAGE" >/dev/null
            ready=(psql -h127.0.0.1 -Unextcloud nextcloud -c 'SELECT 1')
            db_args="-e POSTGRES_HOST=$DB_CONTAINER -e POSTGRES_DB=nextcloud -e POSTGRES_USER=nextcloud -e POSTGRES_PASSWORD=nextcloud"
            url="postgres://nextcloud:nextcloud@127.0.0.1:$DB_PORT/nextcloud" ;;
        sqlite)
            ready=()
            db_args="-e SQLITE_DATABASE=nextcloud"
            url="" ;;  # from config.php and --data-dir, like an operator's
        *) log "unknown NC_IMPORT_DB '$ENGINE'"; exit 2 ;;
    esac
    if [[ ${#ready[@]} -gt 0 ]]; then
        log "waiting for $ENGINE"
        local deadline=$(( $(date +%s) + 120 ))
        until docker exec "$DB_CONTAINER" "${ready[@]}" >/dev/null 2>&1; do
            [[ $(date +%s) -ge $deadline ]] && { log "$ENGINE did not come up"; exit 1; }
            sleep 1
        done
    fi

    # Accounts that sign in through OpenID Connect come from this app.
    NC_REF_EXTRA_APP="user_oidc v8.11.0 887920504c2f0e0d055abd66225ee7b66d756f50fe5a3739779d6b2ce108633f" \
    NC_REF_DOCKER_ARGS="--network $NET $db_args" \
        bash "$REFERENCE" up
    log "seeding"
    python3 "$HERE/seed.py" --base-url "http://localhost:$NC_REF_PORT" \
        --container "$NC_REF_CONTAINER" --out "$WORK/expected.json" \
        --workers "$([[ "$ENGINE" == sqlite ]] && echo 1 || echo 4)"

    docker stop "$NC_REF_CONTAINER" >/dev/null
    docker cp -q "$NC_REF_CONTAINER:/var/www/html/config" "$WORK/source/config"
    docker cp -q "$NC_REF_CONTAINER:/var/www/html/data" "$WORK/source/data"
    echo "$ENGINE" >"$WORK/source/engine"
    echo "$url" >"$WORK/source/db-url"
    log "source ready: $WORK/source ($ENGINE)"
}

case "${1:-}" in
    up) up ;;
    down) down ;;
    *) echo "usage: $0 up|down" >&2; exit 2 ;;
esac
