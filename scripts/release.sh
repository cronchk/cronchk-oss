#!/usr/bin/env bash
# Release build (T22). It makes, in dist/<version>/:
#   cronchk-<version>-x86_64-unknown-linux-musl   (static, cargo-zigbuild)
#   cronchk-<version>-aarch64-unknown-linux-musl  (static, cargo-zigbuild)
#   cronchk-<version>-aarch64-apple-darwin        (system libraries)
#   cronchk-<version>-x86_64-apple-darwin         (system libraries)
#   SHA256SUMS
# and the container image cronchk:<version> for linux/amd64 and linux/arm64
# (from the Linux binaries). Then it runs `cronchk --version` with each
# binary: the Linux binaries in a plain Debian container, the image on both
# platforms.
#
# It needs a macOS host (for the macOS binaries), Rust with the four
# targets, cargo-zigbuild, zig (in PATH, or through mise), and Docker with
# buildx, a multi-platform image store and emulation of the other platform.
set -euo pipefail

cd "$(dirname "$0")/.."

ZIG_VERSION=${ZIG_VERSION:-0.14.1}
LINUX_TARGETS=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl)
MACOS_TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
DEBIAN_IMAGE=debian:bookworm-slim

step() { printf '== %s\n' "$*"; }
fail() { printf 'release: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || fail "build the release on macOS: the macOS binaries need the macOS SDK"
cargo zigbuild --help >/dev/null 2>&1 || fail "cargo-zigbuild is missing: cargo install cargo-zigbuild --locked"
# zig: the zig in PATH, else the pinned version through mise. A mise shim
# with no version set prints no version: check the output.
zig_version() { "$@" zig version 2>/dev/null || true; }
if [ -n "$(zig_version)" ]; then
    zig_run=()
elif command -v mise >/dev/null 2>&1 && [ -n "$(zig_version mise exec "zig@$ZIG_VERSION" --)" ]; then
    zig_run=(mise exec "zig@$ZIG_VERSION" --)
else
    fail "zig is missing: install it (for example: mise install zig@$ZIG_VERSION)"
fi
printf 'zig %s\n' "$(zig_version ${zig_run[@]+"${zig_run[@]}"})"
docker buildx version >/dev/null 2>&1 || fail "docker buildx is missing"
installed=$(rustup target list --installed)
for target in "${LINUX_TARGETS[@]}" "${MACOS_TARGETS[@]}"; do
    grep -qx "$target" <<<"$installed" ||
        fail "the Rust target $target is missing: run 'rustup target add $target' in the repository"
done

# The version of the cronchk package: the binary prints it.
version=$(cargo pkgid -p cronchk | sed 's/.*[@#]//')
[ -n "$version" ] || fail "no version for the cronchk package"
# The target folder of Cargo (CARGO_TARGET_DIR or build.target-dir can
# move it): copy the binaries of this build, never old ones.
target_dir=$(cargo metadata --format-version 1 --no-deps |
    sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[ -d "$target_dir" ] || mkdir -p "$target_dir"
dist="dist/$version"
# Each run starts again; also remove the image folders of a stopped run.
rm -rf "$dist" dist/image.*
mkdir -p "$dist"

# The build reads the sqlx offline data: it needs no database.
export SQLX_OFFLINE=true

for target in "${LINUX_TARGETS[@]}"; do
    step "build $target"
    ${zig_run[@]+"${zig_run[@]}"} cargo zigbuild --release --locked -p cronchk --target "$target"
    cp "$target_dir/$target/release/cronchk" "$dist/cronchk-$version-$target"
done
for target in "${MACOS_TARGETS[@]}"; do
    step "build $target"
    cargo build --release --locked -p cronchk --target "$target"
    cp "$target_dir/$target/release/cronchk" "$dist/cronchk-$version-$target"
done

expected="cronchk $version"
check() {
    local name=$1 output=$2
    [ "$output" = "$expected" ] || fail "$name printed \"$output\", not \"$expected\""
    printf '   %s: %s\n' "$name" "$output"
}
# The binaries that this host cannot run: the summary names them.
unchecked=()

step "run each binary"
for pair in amd64:x86_64 arm64:aarch64; do
    platform=${pair%%:*}
    file="cronchk-$version-${pair#*:}-unknown-linux-musl"
    # The output goes to a variable first, so that a failed run stops the
    # script with its own error.
    output=$(docker run --rm --platform "linux/$platform" \
        -v "$PWD/$dist:/dist:ro" "$DEBIAN_IMAGE" "/dist/$file" --version)
    check "$file" "$output"
done
# A macOS binary runs only on a host that can run it: arm64 on an arm64
# Mac, x86_64 on an Intel Mac or with Rosetta.
if [ "$(uname -m)" = arm64 ]; then
    output=$("$dist/cronchk-$version-aarch64-apple-darwin" --version)
    check "cronchk-$version-aarch64-apple-darwin" "$output"
else
    unchecked+=("cronchk-$version-aarch64-apple-darwin (not an arm64 Mac)")
fi
if arch -x86_64 /usr/bin/true 2>/dev/null; then
    output=$(arch -x86_64 "$dist/cronchk-$version-x86_64-apple-darwin" --version)
    check "cronchk-$version-x86_64-apple-darwin" "$output"
else
    unchecked+=("cronchk-$version-x86_64-apple-darwin (no Rosetta)")
fi

step "write SHA256SUMS"
(cd "$dist" && shasum -a 256 cronchk-* >SHA256SUMS)
cat "$dist/SHA256SUMS"

step "build the image cronchk:$version"
# Inside dist/<version>/ (Colima shares only the home folder); the next run
# removes it if this one stops.
image_context="$dist/.image"
mkdir -p "$image_context"
trap 'rm -rf "$image_context"' EXIT
cp "$dist/cronchk-$version-x86_64-unknown-linux-musl" "$image_context/cronchk-linux-amd64"
cp "$dist/cronchk-$version-aarch64-unknown-linux-musl" "$image_context/cronchk-linux-arm64"
docker buildx build --platform linux/amd64,linux/arm64 \
    -f release/image.Dockerfile --build-arg "VERSION=$version" \
    -t "cronchk:$version" --load "$image_context"

step "run the image"
for platform in amd64 arm64; do
    output=$(docker run --rm --platform "linux/$platform" "cronchk:$version" --version)
    check "cronchk:$version ($platform)" "$output"
done

step "release $version is in $dist and the image cronchk:$version"
for binary in ${unchecked[@]+"${unchecked[@]}"}; do
    printf 'WARNING: this host did not run %s: run it on another host before you publish it.\n' "$binary"
done
