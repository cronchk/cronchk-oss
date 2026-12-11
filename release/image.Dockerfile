# syntax=docker/dockerfile:1
# The release image (T22): the static binary of a release for each
# platform, and the CA certificates. scripts/release.sh builds it from the
# binaries in dist/<version>/ (the build context) for linux/amd64 and
# linux/arm64. The Dockerfile at the repository root builds from source.

# The certificates do not depend on the platform: take them on the build
# platform, with no emulation.
FROM --platform=$BUILDPLATFORM alpine:3.22 AS certs
RUN apk add --no-cache ca-certificates

FROM scratch
ARG TARGETARCH
ARG VERSION
COPY --from=certs /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY cronchk-linux-${TARGETARCH} /cronchk
ENV SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
LABEL org.opencontainers.image.title="cronchk" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.licenses="MIT"
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/cronchk"]
CMD ["serve"]
