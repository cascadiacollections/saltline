#!/usr/bin/env bash
# Dual-build check: rustc and proved Rattle run the same share-code vectors
# and must print the same transcript. Needs Linux x86-64 with AVX2 and a
# Rattle toolchain on PATH (`rattle-run`). CI runs the same comparison
# through KevinTCoughlin/rattle-action.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

python3 tools/gen_rattle_codec.py --check

rustc_out=$(mktemp)
rattle_out=$(mktemp)
trap 'rm -f "$rustc_out" "$rattle_out"' EXIT

cargo run --quiet --manifest-path verify/codec/Cargo.toml > "$rustc_out"

if ! command -v rattle-run > /dev/null; then
  echo "rattle-run is not on PATH" >&2
  exit 1
fi

# Proved mode: bodies, theorem, verdict. Not `rattle build --unproved`.
# The crate name is the folder name, which is what rattle-action passes too.
rattle-run --proved --name rattle verify/codec/rattle > "$rattle_out"

if ! diff -u "$rustc_out" "$rattle_out"; then
  echo "rustc and proved Rattle transcripts differ" >&2
  exit 1
fi

grep -E '^digest [0-9a-f]{16}$' "$rustc_out"
echo "dual-build codec check passed"
