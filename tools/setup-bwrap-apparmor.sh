#!/usr/bin/env bash
# Let bubblewrap create user namespaces on hosts that restrict them through
# AppArmor (Ubuntu 23.10+: kernel.apparmor_restrict_unprivileged_userns=1).
# Without this, every sandboxed tool call fails with
#   bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted
# and the harness-eval suite scores 5/8 instead of 8/8.
#
# Installs AppArmor's upstream `bwrap-userns-restrict` profile, vendored in
# tools/apparmor/ and pinned by checksum. It grants user namespaces to
# /usr/bin/bwrap only, and strips capabilities from everything bwrap runs, so
# bwrap cannot be used to bypass the restriction. The system-wide setting is
# left untouched.
#
# Usage: tools/setup-bwrap-apparmor.sh [--uninstall]
# Runs sudo only for the install/remove/load steps, and only when needed.
set -euo pipefail
cd "$(dirname "$0")/.."

# Upstream: https://gitlab.com/apparmor/apparmor
#   profiles/apparmor/profiles/extras/bwrap-userns-restrict
#   commit 1979af7710d0f38db6680bd7c19c80902f11f969 (last revision on abi/4.0)
src="tools/apparmor/bwrap-userns-restrict"
src_sha256="634d3d3427c483f123cb5ed53b71ea13040187e07d9f67ca74421d42a6170f0e"
dest="/etc/apparmor.d/bwrap-userns-restrict"
bwrap_path="/usr/bin/bwrap"
sysctl_key="kernel.apparmor_restrict_unprivileged_userns"

die() { echo "error: $*" >&2; exit 1; }

as_root() {
  if [[ $EUID -eq 0 ]]; then "$@"; else sudo -- "$@"; fi
}

# The same namespaces and capability drop the harness sandbox uses.
probe() {
  "$bwrap_path" --unshare-all --cap-drop ALL --ro-bind / / \
    --proc /proc --dev /dev -- /bin/true 2>/dev/null
}

if [[ "${1:-}" == "--uninstall" ]]; then
  [[ -e "$dest" ]] || { echo "nothing to remove: $dest does not exist"; exit 0; }
  cmp -s "$src" "$dest" || die "$dest differs from $src; not removing a file this script did not install"
  as_root apparmor_parser -R "$dest"
  as_root rm -f -- "$dest"
  echo "removed $dest"
  exit 0
fi
[[ $# -eq 0 ]] || die "usage: $0 [--uninstall]"

[[ "$(uname -s)" == "Linux" ]] || die "bubblewrap sandboxing is Linux-only"
command -v bwrap >/dev/null 2>&1 || die "bwrap is not installed (Ubuntu/Debian: sudo apt install bubblewrap; Fedora: sudo dnf install bubblewrap)"
resolved="$(readlink -f "$(command -v bwrap)")"
[[ "$resolved" == "$bwrap_path" ]] || die "bwrap resolves to $resolved; the profile only attaches to $bwrap_path"

if probe; then
  echo "ok: bwrap can already create namespaces; nothing to do"
  exit 0
fi

restricted="$(sysctl -n "$sysctl_key" 2>/dev/null || echo absent)"
[[ "$restricted" == "1" ]] || die "bwrap cannot create namespaces, but $sysctl_key=$restricted, so AppArmor is not the cause; this script does not apply"
command -v apparmor_parser >/dev/null 2>&1 || die "apparmor_parser not found (Ubuntu/Debian: sudo apt install apparmor)"

echo "$src_sha256  $src" | sha256sum --check --quiet - \
  || die "$src does not match the pinned upstream checksum; refusing to install it"

# A second profile attaching to bwrap would conflict with this one.
others="$(grep -lE "^[[:space:]]*profile[[:space:]]+bwrap[[:space:]]" /etc/apparmor.d/* 2>/dev/null | grep -vxF "$dest" || true)"
[[ -z "$others" ]] || die "another AppArmor profile already defines 'bwrap': $others; remove it or reconcile it first"
if [[ -e "$dest" ]] && ! cmp -s "$src" "$dest"; then
  die "$dest exists with different contents; not overwriting it"
fi

# Parse-only check before anything is installed or loaded.
apparmor_parser --skip-kernel-load --skip-cache --ofile /dev/null "$src" >/dev/null \
  || die "apparmor_parser rejected $src on this system"

echo "installing $dest (root:root 0644) and loading it; sudo may prompt"
as_root install -o root -g root -m 0644 -- "$src" "$dest"
as_root apparmor_parser --replace "$dest"

probe || die "profile loaded but bwrap still cannot create namespaces; check: sudo dmesg | grep -i apparmor"
echo "ok: bwrap can create namespaces; undo with: $0 --uninstall"
