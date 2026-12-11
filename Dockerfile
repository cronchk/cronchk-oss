# syntax=docker/dockerfile:1
# The cronchk engine image: one static binary (musl) and the CA
# certificates. Build it with `docker compose build` or
# `docker build -t cronchk .` from the repository root, with the provider
# catalog in providers/.

FROM rust:1.96-alpine AS build
# The C compiler and the musl headers for ring (rustls).
RUN apk add --no-cache musl-dev
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The provider catalog: a path dependency of the engine.
COPY providers ./providers
# The sqlx offline data: the build needs no database.
COPY .sqlx ./.sqlx
ENV SQLX_OFFLINE=true
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked -p cronchk \
    && cp target/release/cronchk /cronchk

FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /cronchk /cronchk
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
# No root user: a fixed user with no account in the image.
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/cronchk"]
CMD ["serve"]
