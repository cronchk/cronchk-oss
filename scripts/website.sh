#!/usr/bin/env bash
# Build the website of cronchk.com (T25, website/) with Zola. It also copies
# scripts/cronchk.sh into the site, so that /cronchk.sh is always the script
# of this repository.
#
# Usage:
#   scripts/website.sh [output folder] [base URL]
# The default output folder is target/website of the repository; a relative
# folder is from the current folder. The default base URL is the base_url of
# website/config.toml (https://cronchk.com). For a local preview:
#   scripts/website.sh target/website-preview http://127.0.0.1:8000
#   python3 -m http.server --directory target/website-preview 8000
#
# Zola: the zola in PATH when it has ZOLA_VERSION, else that version when
# mise has installed it (mise install zola@<version>). The script installs
# nothing. The site uses the configuration of this Zola version.
set -euo pipefail

fail() { printf 'website: %s\n' "$*" >&2; exit 1; }

repo=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$repo/target/website}
base_url=${2:-}
case $out in
/*) ;;
*) out="$PWD/$out" ;;
esac
out=${out%/}
cd "$repo"

ZOLA_VERSION=${ZOLA_VERSION:-0.23.6}

# The script replaces the output folder after a good build. It never
# replaces a folder that is not an earlier build of this script: such a
# build has the stamp file next to it (not in it, so that a deploy of the
# folder does not publish the stamp).
stamp="$out.cronchk-website"
if [ -e "$out" ] && [ -n "$(ls -A "$out" 2>/dev/null)" ] && [ ! -f "$stamp" ]; then
    fail "$out is not empty and is not a build of this script: choose another output folder"
fi

# A mise shim with no version set prints no version: check the output.
zola_version() { zola --version 2>/dev/null | sed -n 's/^zola //p' || true; }
zola=()
if [ "$(zola_version)" = "$ZOLA_VERSION" ]; then
    zola=(zola)
elif command -v mise >/dev/null 2>&1 && folder=$(mise where "zola@$ZOLA_VERSION" 2>/dev/null); then
    # The place of the binary depends on the mise backend.
    for binary in "$folder/zola" "$folder/bin/zola"; do
        if [ -x "$binary" ]; then
            zola=("$binary")
            break
        fi
    done
fi
[ "${#zola[@]}" -gt 0 ] ||
    fail "zola $ZOLA_VERSION is missing: install it (for example: mise install zola@$ZOLA_VERSION)"

# Build into a new folder next to the output, then put it in place: a
# failed build does not change the output folder.
mkdir -p "$(dirname "$out")"
new=$(mktemp -d "$(dirname "$out")/.website.XXXXXX")
trap 'rm -rf "$new"' EXIT
args=(--root website build --output-dir "$new" --force)
[ -z "$base_url" ] || args+=(--base-url "$base_url")
"${zola[@]}" "${args[@]}"
cp scripts/cronchk.sh "$new/cronchk.sh"
rm -rf "$out"
mv "$new" "$out"
printf 'The folder %s is a build of scripts/website.sh: the script can build into it again.\n' \
    "$(basename "$out")" >"$stamp"
trap - EXIT
printf 'website: %s\n' "$out"
