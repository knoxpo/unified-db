# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
FROM rust:1.93.1-alpine3.23@sha256:4fec02de605563c297c78a31064c8335bc004fa2b0bf406b1b99441da64e2d2d AS rust-build
RUN apk add --no-cache build-base binutils
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# `--cfg chacha20_force_neon` as in .cargo/config.toml, which this variable replaces.
ENV RUSTFLAGS="-C target-feature=+crt-static --cfg chacha20_force_neon"
ARG TARGETARCH
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target,id=unified-db-target-${TARGETARCH},sharing=locked \
    target="$(rustc -vV | sed -n 's/^host: //p')" \
    && cargo build --release --locked --target "$target" -p db-server -p db-admin --bins \
    && mkdir /out \
    && cp "target/$target/release/db-server" "target/$target/release/db-admin" /out/ \
    && strip /out/db-server /out/db-admin \
    && ! readelf -l /out/db-server /out/db-admin | grep -q INTERP \
    && ! readelf -d /out/db-server /out/db-admin | grep -q NEEDED
RUN mkdir -p /layout/database/data /layout/database/backups /layout/studio /layout/runtime \
    && chown -R 65532:65532 /layout && chmod 700 /layout/studio /layout/runtime

FROM oven/bun:1.4.0@sha256:5ff609364c049b54eb0ff560ec96319729a972078ef2c755d758f0c6ef89c2d6 AS studio-build
WORKDIR /app
COPY studio/package.json studio/bun.lock ./
RUN bun install --frozen-lockfile
COPY studio/src ./src
RUN bun run build

FROM oven/bun:1.4.0@sha256:5ff609364c049b54eb0ff560ec96319729a972078ef2c755d758f0c6ef89c2d6 AS studio-dependencies
WORKDIR /app
COPY studio/package.json studio/bun.lock ./
RUN bun install --production --frozen-lockfile

FROM alpine:3.23.8@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2 AS alpine
COPY --from=rust-build /out/ /usr/local/bin/
COPY --from=rust-build --chown=65532:65532 /layout/database/ /var/lib/unified-db/
USER 65532:65532
WORKDIR /var/lib/unified-db
EXPOSE 6432
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/db-server"]
CMD ["/etc/unified-db/server.json"]

FROM oven/bun:1.4.0@sha256:5ff609364c049b54eb0ff560ec96319729a972078ef2c755d758f0c6ef89c2d6 AS studio
WORKDIR /app
COPY --from=rust-build /out/db-admin /usr/local/bin/db-admin
COPY --from=studio-build /app/dist ./dist
COPY --from=studio-dependencies /app/node_modules ./node_modules
COPY studio/server.ts studio/bridge.ts studio/hosted.ts ./
COPY --from=rust-build --chown=65532:65532 /layout/studio/ /var/lib/unified-db-studio/
COPY --from=rust-build --chown=65532:65532 /layout/runtime/ /run/unified-db-studio/
ENV UNIFIED_DB_STUDIO_DIR=/app STUDIO_ASSETS_DIR=/app/dist \
    STUDIO_STATE_DIR=/var/lib/unified-db-studio STUDIO_RUNTIME_DIR=/run/unified-db-studio
USER 65532:65532
EXPOSE 5555
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/db-admin"]
CMD ["studio", "--hosted"]

FROM gcr.io/distroless/static-debian13:nonroot@sha256:aafe993665bf6200db38a02c11a9351e782a84b6a45e7f33b6695638c88e3931 AS distroless
COPY --from=rust-build /out/ /usr/local/bin/
COPY --from=rust-build --chown=65532:65532 /layout/database/ /var/lib/unified-db/
USER 65532:65532
WORKDIR /var/lib/unified-db
EXPOSE 6432
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/db-server"]
CMD ["/etc/unified-db/server.json"]
