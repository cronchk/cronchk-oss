# syntax=docker/dockerfile:1
# The image of the load test tool (crates/loadtest, T23). scripts/load-test.sh
# builds it from the repository root and runs it on the Compose network of
# the test install.

FROM rust:1.96-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /build
# Cargo reads each manifest of the workspace, also the engine and the
# provider catalog, but it builds only the tool.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY providers ./providers
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked -p cronchk-loadtest \
    && cp target/release/cronchk-loadtest /cronchk-loadtest

FROM scratch
COPY --from=build /cronchk-loadtest /cronchk-loadtest
USER 65532:65532
ENTRYPOINT ["/cronchk-loadtest"]
