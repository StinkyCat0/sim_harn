#!/usr/bin/env bash
# Build this checkout and install sim_harn for the current user.
# Fedora and Ubuntu both use the XDG layout; the only optional tool is
# update-desktop-database, and its absence is not an error.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"

data="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
desktop="$data/applications/sim_harn.desktop"
icon="$data/icons/hicolor/scalable/apps/sim_harn.svg"

if [[ "${1:-}" == "--uninstall" ]]; then
  rm -f "$bin/sim_harn" "$bin/sim_harn-desktop" "$desktop" "$icon"
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$data/applications" || true
  fi
  echo "removed sim_harn"
  exit 0
fi

echo "building…"
cargo build --release -p harness-cli -p harness-desktop

install -Dm755 target/release/sim_harn "$bin/sim_harn"
install -Dm755 target/release/sim_harn-desktop "$bin/sim_harn-desktop"
install -Dm644 ui/icon.svg "$icon"
install -d "$data/applications"
cat > "$desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=sim_harn
GenericName=Coding agent harness
Comment=Context, tools, sandbox, loop, evals, and SIM in one native window
Exec="$bin/sim_harn-desktop"
Icon=sim_harn
Terminal=false
Categories=Development;
Keywords=agent;llm;harness;context;eval;sim;
StartupNotify=true
StartupWMClass=sim_harn-desktop
DESKTOP
chmod 644 "$desktop"
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$data/applications" || true
fi

echo
echo "installed $bin/sim_harn and $bin/sim_harn-desktop"
echo "launch: press Super and type sim_harn, or run: sim_harn-desktop"
echo "provider keys: export OPENAI_API_KEY / DEEPSEEK_API_KEY / ANTHROPIC_API_KEY,"
echo "or save them once from the Provider tab (mode 0600)."

# Probe only; root changes stay in an explicit, separate step.
if command -v bwrap >/dev/null 2>&1 &&
  ! bwrap --unshare-all --cap-drop ALL --ro-bind / / --proc /proc --dev /dev -- /bin/true 2>/dev/null; then
  echo
  echo "warning: bwrap is installed but cannot create namespaces, so sandboxed tools will fail."
  echo "on Ubuntu 23.10+ this is the AppArmor user-namespace restriction; fix it with:"
  echo "  tools/setup-bwrap-apparmor.sh"
fi
