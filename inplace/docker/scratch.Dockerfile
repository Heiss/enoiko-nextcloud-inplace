# syntax=docker/dockerfile:1.7
# A `FROM scratch` runtime image for the in-place layer.
#
# It does NOT build anything itself. The build context named `app` is
# upstream's `Dockerfile`, stage `app` (binary at /app/release/enoiko, SPA at
# /app/static-dist, themes at /app/resources/themes); docker-bake.hcl wires it
# with `contexts = { app = "target:app" }`. So the compile steps stay in the
# one upstream file and an upstream change to them reaches this image without
# a merge here. Decision and trade-offs:
# inplace/docs/decisions/scratch-runtime-image.md
#
#   docker buildx bake -f inplace/docker/docker-bake.hcl     (= just inplace image)

# ─── The few files a static binary still reads from disk ─────────────────────
FROM alpine:3.24.0 AS rootfs
# ca-certificates: rustls-native-certs (sqlx, reqwest, lettre, OIDC) loads the
#   system trust store; without it every outbound TLS handshake fails.
# tzdata: chrono-tz is compiled in, but a TZ=Europe/… in the environment is
#   resolved through /usr/share/zoneinfo by musl and chrono.
# /tmp: std::env::temp_dir() — chunked uploads, extracted locales, transcodes.
# passwd/group: no shell, no login; only so `ps`/`docker top` and any
#   getpwuid() lookup name uid 1001 instead of failing.
RUN apk --no-cache add ca-certificates tzdata && \
    mkdir -p /rootfs/etc/ssl/certs /rootfs/usr/share /rootfs/tmp /rootfs/app/storage && \
    cp /etc/ssl/certs/ca-certificates.crt /rootfs/etc/ssl/certs/ && \
    cp -a /usr/share/zoneinfo /rootfs/usr/share/ && \
    printf 'root:x:0:0:root:/:/sbin/nologin\nenoiko:x:1001:1001:enoiko:/app:/sbin/nologin\n' > /rootfs/etc/passwd && \
    printf 'root:x:0:\nenoiko:x:1001:\n' > /rootfs/etc/group && \
    chmod 1777 /rootfs/tmp && \
    chown 1001:1001 /rootfs/app/storage

# ─── Gate: the binary must run with no loader and no libc on disk ────────────
# A dynamically linked binary fails right here ("no such file or directory"
# for the interpreter), at build time, instead of in production.
FROM scratch AS static-check
COPY --from=app /app/release/enoiko /enoiko
RUN ["/enoiko", "--version"]

# ─── Runtime ─────────────────────────────────────────────────────────────────
FROM scratch

ARG OXICLOUD_VERSION=""
LABEL org.opencontainers.image.title="Enoiko (Nextcloud in-place, scratch)" \
      org.opencontainers.image.description="Enoiko as a drop-in Nextcloud server, on an empty base image" \
      org.opencontainers.image.source="https://github.com/Heiss/enoiko-nextcloud-inplace" \
      org.opencontainers.image.version="${OXICLOUD_VERSION}" \
      org.opencontainers.image.licenses="MIT"

COPY --from=rootfs /rootfs/ /
COPY --from=static-check --chmod=755 /enoiko /usr/local/bin/enoiko
# Same layout as upstream's alpine image, so OXICLOUD_STATIC_PATH, the
# locales lookup (<static>/locales) and the themes path need no new config.
COPY --from=app --chown=1001:1001 /app/static-dist /app/static
COPY --from=app --chown=1001:1001 /app/resources/themes /app/resources/themes

# OXICLOUD_SERVER_HOST: the server defaults to 127.0.0.1, which nothing
# outside the container can reach.
# PATH: there is no shell, so `enoiko` in CMD / `docker exec` is found only
# through an explicit PATH. MIMALLOC_PURGE_DELAY: as upstream (RSS tracks the
# live set). SSL_CERT_FILE: pins the trust store rustls-native-certs reads.
ENV PATH=/usr/local/bin \
    OXICLOUD_SERVER_HOST=0.0.0.0 \
    MIMALLOC_PURGE_DELAY=0 \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt

WORKDIR /app
# No entrypoint.sh: no shell to run it. The process starts unprivileged;
# PUID/PGID become `user: <uid>:<gid>` in compose, and a bind-mounted storage
# directory must already be owned by that uid (a named volume is seeded
# from /app/storage, owned by 1001).
USER 1001:1001
EXPOSE 8086
# No HEALTHCHECK: upstream's uses wget, which this image does not have.
# Probe GET /health from outside (compose healthcheck in a sidecar, k8s
# httpGet). See the decision for the planned in-binary probe.
CMD ["enoiko"]
