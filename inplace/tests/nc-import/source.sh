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
# With NC_IMPORT_STORAGE=s3 Nextcloud keeps its files in this one's bucket.
S3_CONTAINER=nc-import-s3
S3_PORT="${NC_IMPORT_S3_PORT:-9010}"
STORAGE="${NC_IMPORT_STORAGE:-disk}"
# rustfs/rustfs, pinned by digest.
S3_IMAGE="rustfs/rustfs@sha256:2b7ab5b97481d4670de29826b09999ec809ad94e1825cec39642023477742620"
REFERENCE="$HERE/../nc-compat/nc-reference.sh"

log() { echo "[nc-import source] $*"; }

down() {
    docker rm -f -v "$NC_REF_CONTAINER" "$DB_CONTAINER" "$S3_CONTAINER" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$WORK/source"
}

up() {
    down
    mkdir -p "$WORK/source"
    docker network create "$NET" >/dev/null
    # Test-only credentials, reachable from this machine alone. The importer
    # gets an account of its own that may only read, as the playbook advises:
    # a write to Nextcloud's database would fail the suite.
    local db_args url ready
    case "$ENGINE" in
        mariadb)
            docker run -d --name "$DB_CONTAINER" --network "$NET" -p "127.0.0.1:$DB_PORT:3306" \
                -e MARIADB_DATABASE=nextcloud -e MARIADB_USER=nextcloud \
                -e MARIADB_PASSWORD=nextcloud -e MARIADB_ROOT_PASSWORD=nextcloud \
                "$MARIADB_IMAGE" --transaction-isolation=READ-COMMITTED >/dev/null
            ready=(mariadb -h127.0.0.1 -unextcloud -pnextcloud nextcloud -e 'SELECT 1')
            db_args="-e MYSQL_HOST=$DB_CONTAINER -e MYSQL_DATABASE=nextcloud -e MYSQL_USER=nextcloud -e MYSQL_PASSWORD=nextcloud"
            url="mysql://reader:reader@127.0.0.1:$DB_PORT/nextcloud" ;;
        pgsql)
            docker run -d --name "$DB_CONTAINER" --network "$NET" -p "127.0.0.1:$DB_PORT:5432" \
                -e POSTGRES_DB=nextcloud -e POSTGRES_USER=nextcloud -e POSTGRES_PASSWORD=nextcloud \
                "$PGSQL_IMAGE" >/dev/null
            ready=(psql -h127.0.0.1 -Unextcloud nextcloud -c 'SELECT 1')
            db_args="-e POSTGRES_HOST=$DB_CONTAINER -e POSTGRES_DB=nextcloud -e POSTGRES_USER=nextcloud -e POSTGRES_PASSWORD=nextcloud"
            url="postgres://reader:reader@127.0.0.1:$DB_PORT/nextcloud" ;;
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

    local s3_args="" s3_env=""
    if [[ "$STORAGE" == s3 ]]; then
        docker run -d --name "$S3_CONTAINER" --network "$NET" -p "127.0.0.1:$S3_PORT:9000" \
            -e RUSTFS_ACCESS_KEY=nextcloud -e RUSTFS_SECRET_KEY=nextcloud-s3 "$S3_IMAGE" >/dev/null
        s3_env="OBJECTSTORE_S3_BUCKET=nextcloud OBJECTSTORE_S3_KEY=nextcloud OBJECTSTORE_S3_SECRET=nextcloud-s3 \
OBJECTSTORE_S3_SSL=false OBJECTSTORE_S3_USEPATH_STYLE=true OBJECTSTORE_S3_REGION=us-east-1"
        s3_args="-e ${s3_env// / -e } -e OBJECTSTORE_S3_HOST=$S3_CONTAINER -e OBJECTSTORE_S3_PORT=9000"
        # The importer reaches it from outside the network.
        s3_env+=" OBJECTSTORE_S3_HOST=127.0.0.1 OBJECTSTORE_S3_PORT=$S3_PORT"
        for _ in $(seq 60); do
            curl -s -o /dev/null "http://127.0.0.1:$S3_PORT/" && break
            sleep 1
        done
    fi

    # Accounts that sign in through OpenID Connect come from this app.
    NC_REF_EXTRA_APP="user_oidc v8.11.0 887920504c2f0e0d055abd66225ee7b66d756f50fe5a3739779d6b2ce108633f" \
    NC_REF_DOCKER_ARGS="--network $NET $db_args $s3_args" \
        bash "$REFERENCE" up
    log "seeding"
    python3 "$HERE/seed.py" --base-url "http://localhost:$NC_REF_PORT" \
        --container "$NC_REF_CONTAINER" --out "$WORK/expected.json" \
        --workers "$([[ "$ENGINE" == sqlite ]] && echo 1 || echo 4)"

    case "$ENGINE" in
        mariadb) docker exec "$DB_CONTAINER" mariadb -uroot -pnextcloud -e \
            "CREATE USER reader IDENTIFIED BY 'reader'; GRANT SELECT ON nextcloud.* TO reader" ;;
        pgsql) docker exec "$DB_CONTAINER" psql -q -v ON_ERROR_STOP=1 -h127.0.0.1 -Unextcloud nextcloud -c \
            "CREATE ROLE reader LOGIN PASSWORD 'reader'; GRANT CONNECT ON DATABASE nextcloud TO reader; GRANT SELECT ON ALL TABLES IN SCHEMA public TO reader" ;;
    esac

    docker stop "$NC_REF_CONTAINER" >/dev/null
    docker cp -q "$NC_REF_CONTAINER:/var/www/html/config" "$WORK/source/config"
    docker cp -q "$NC_REF_CONTAINER:/var/www/html/data" "$WORK/source/data"
    echo "$ENGINE $STORAGE" >"$WORK/source/engine"
    tr ' ' '\n' <<<"$s3_env" >"$WORK/source/s3.env"
    echo "$url" >"$WORK/source/db-url"
    log "source ready: $WORK/source ($ENGINE, $STORAGE)"
}

case "${1:-}" in
    up) up ;;
    down) down ;;
    *) echo "usage: $0 up|down" >&2; exit 2 ;;
esac
