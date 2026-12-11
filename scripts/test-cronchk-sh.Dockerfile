# Test image for cronchk.sh with bash 5 (make test-sh-docker).
# Build it with the scripts/ folder as the context:
#   docker build -t cronchk-sh-test -f scripts/test-cronchk-sh.Dockerfile scripts
FROM bash:5
RUN apk add --no-cache curl python3
WORKDIR /test
COPY cronchk.sh fake-server.py test-cronchk-sh.sh ./
# The test runs as root, so that it also tests the real /etc/cronchk.conf.
CMD ["bash", "/test/test-cronchk-sh.sh"]
