# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
FROM rust:1.93.1-alpine3.23@sha256:4fec02de605563c297c78a31064c8335bc004fa2b0bf406b1b99441da64e2d2d AS build
RUN apk add --no-cache build-base
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
ENV RUSTFLAGS="-C target-feature=+crt-static --cfg chacha20_force_neon"
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target,id=udb-evaluation-build,sharing=locked \
    target="$(rustc -vV | sed -n 's/^host: //p')" \
    && cargo build --release --locked --target "$target" -p db-server -p db-admin --bins \
    && cargo build --release --locked --target "$target" -p db-sim --example cold_memory \
    && mkdir /out && cp "target/$target/release/db-server" "target/$target/release/db-admin" "target/$target/release/examples/cold_memory" /out/ \
    && sha256sum Cargo.toml Cargo.lock > /out/source.sha256 \
    && find crates -type f -print0 | sort -z | xargs -0 sha256sum >> /out/source.sha256
FROM alpine:3.23.8@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2
RUN apk add --no-cache su-exec
COPY --from=build /out/db-server /out/db-admin /out/cold_memory /usr/local/bin/
COPY --from=build /out/source.sha256 /usr/local/share/evaluation-source.sha256
ENTRYPOINT ["/usr/local/bin/db-server"]
