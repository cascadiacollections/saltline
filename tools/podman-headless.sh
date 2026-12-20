#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

if [[ $(uname -s) != Linux || $EUID == 0 ]]; then
    echo 'Requires local rootless Podman on Linux; do not use sudo.' >&2
    exit 1
fi
rust_version=$(awk -F '"' '/^channel[[:space:]]*=/ {print $2}' rust-toolchain.toml)
if [[ ! $rust_version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo 'Expected an exact Rust release in rust-toolchain.toml.' >&2
    exit 1
fi

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -- "$tmp/hooks"
printf '{}\n' > "$tmp/auth.json"

CONTAINERS_CONF=/dev/null CONTAINERS_CONF_OVERRIDE=/dev/null \
    podman --remote=false --default-mounts-file=/dev/null --hooks-dir="$tmp/hooks" \
    build --no-cache --layers=false --network=private --http-proxy=false \
    --authfile "$tmp/auth.json" --build-arg "RUST_VERSION=$rust_version" \
    --ignorefile tools/podman-headless.ignore -f tools/Containerfile.headless .
