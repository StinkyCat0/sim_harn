#!/usr/bin/env bash
# Build this checkout and install sim_harn as a desktop application.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$PATH"

data="${XDG_DATA_HOME:-$HOME/.local/share}"
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
desktop="$data/applications/sim_harn.desktop"
icon="$data/icons/hicolor/scalable/apps/sim_harn.svg"

if [[ "${1:-}" == "--uninstall" ]]; then
  rm -f "$bin/sim_harn" "$desktop" "$icon"
  command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
  echo "removed sim_harn"
  exit 0
fi

echo "building…"
cargo build --release -p harness-daemon

install -Dm755 target/release/sim_harn "$bin/sim_harn"
install -Dm644 ui/icon.svg "$icon"
install -d "$data/applications"
cat > "$desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=sim_harn
GenericName=Coding agent harness
Comment=Context, tools, sandbox, loop, and evals in one window
Exec="$bin/sim_harn" desktop
Icon=sim_harn
Terminal=false
Categories=Development;
Keywords=agent;llm;harness;context;eval;
StartupNotify=true
StartupWMClass=sim_harn
DESKTOP
chmod 644 "$desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true

echo
echo "installed $bin/sim_harn"
echo "launch: press Super and type sim_harn, or run: sim_harn desktop"
