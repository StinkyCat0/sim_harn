#!/usr/bin/env bash
# Pack the local crates.io cache into one offline bundle for other machines.
# Produces dist/sim_harn-cargo-cache.tar.gz (the .crate archives only; cargo
# unpacks them on demand, so no registry index is needed for --offline builds).
set -euo pipefail
cd "$(dirname "$0")/.."
cache="${CARGO_HOME:-$HOME/.cargo}/registry/cache"
out="dist/sim_harn-cargo-cache.tar.gz"
[[ -d "$cache" ]] || { echo "no cargo cache at $cache" >&2; exit 1; }
mkdir -p dist staging
rm -rf staging/crates && mkdir -p staging/crates
find "$cache" -name '*.crate' -type f -exec cp -t staging/crates {} +
( cd staging/crates && ls -1 | sort > ../MANIFEST.txt )
tar -C staging -czf "$out" crates MANIFEST.txt
rm -rf staging
echo "packed $(wc -l < <(find "$cache" -name '*.crate')) crates -> $out ($(du -h "$out" | cut -f1))"
sha256sum "$out" | tee "$out.sha256"
