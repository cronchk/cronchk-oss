#!/usr/bin/env bash
# Fail if a crate brings in aws-lc-rs or aws-lc-sys.
# The project uses the ring crypto provider of rustls only.
# The check looks at all features and all targets.
set -u

found=0
for crate in aws-lc-rs aws-lc-sys; do
  if out=$(cargo tree --workspace --all-features --target all -i "$crate" 2>&1); then
    # Exit 0 with "nothing to print" means that the crate is in Cargo.lock
    # but no enabled feature builds it. That is not a failure.
    if ! grep -q "nothing to print" <<<"$out"; then
      echo "error: $crate is in the dependency tree. Use the ring features." >&2
      echo "$out" >&2
      found=1
    fi
  elif grep -q "is ambiguous" <<<"$out"; then
    # Two or more versions of the crate are in Cargo.lock. This branch is
    # strict on purpose: it fails even if no enabled feature builds them,
    # because two aws-lc versions show that a dependency wants aws-lc.
    echo "error: $crate is in the dependency tree (more than one version). Use the ring features." >&2
    echo "$out" >&2
    found=1
  elif ! grep -q "did not match any packages" <<<"$out"; then
    # cargo tree failed for another reason. Do not report a pass.
    echo "error: cargo tree failed:" >&2
    echo "$out" >&2
    exit 2
  fi
done

if [ "$found" -ne 0 ]; then
  exit 1
fi
echo "deps-check: no aws-lc crates."
