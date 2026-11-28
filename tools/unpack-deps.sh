#!/usr/bin/env bash
# Collaborator side: unpack dist/sim_harn-cargo-cache.tar.gz into the local
# cargo cache so `cargo build --offline` works with no network.
set -euo pipefail
bundle="${1:-dist/sim_harn-cargo-cache.tar.gz}"
[[ -f "$bundle" ]] || { echo "usage: $0 <sim_harn-cargo-cache.tar.gz>" >&2; exit 1; }
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
cache="$cargo_home/registry/cache"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
tar -C "$tmp" -xzf "$bundle"
mapfile -t dirs < <(find "$cache" -mindepth 1 -maxdepth 1 -type d 2>/dev/null || true)
if [[ ${#dirs[@]} -eq 0 ]]; then
  mkdir -p "$cache/index.crates.io-6f17d22bba15001f"
  dirs=("$cache/index.crates.io-6f17d22bba15001f")
fi
for dir in "${dirs[@]}"; do
  cp -n "$tmp"/crates/*.crate "$dir"/
done
echo "unpacked $(ls -1 "$tmp"/crates/*.crate | wc -l) crates into ${#dirs[@]} cache dir(s) under $cache"
echo "next: cargo build --offline"
