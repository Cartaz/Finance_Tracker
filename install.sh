#!/usr/bin/env bash
set -Eeuo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

export PATH="$HOME/.cargo/bin:$PATH"

if ! command -v cargo >/dev/null 2>&1; then
  echo "[ERROR] cargo not found in PATH or \$HOME/.cargo/bin." >&2
  exit 1
fi

echo "[INFO] Building Finance Tracker (Rust --release --locked)..."
cargo build --release --locked --bin finance-tracker

BIN_SRC="$ROOT_DIR/target/release/finance-tracker"
INSTALL_DIR="$HOME/Programmi/Finance_Tracker"
BIN_DST="$INSTALL_DIR/finance-tracker"
DESKTOP_DIR="$HOME/.local/share/applications"
DESKTOP_FILE="$DESKTOP_DIR/finance-tracker.desktop"

mkdir -p "$INSTALL_DIR" "$DESKTOP_DIR"
install -m 0755 "$BIN_SRC" "$BIN_DST"

cat >"$DESKTOP_FILE" <<EOF
[Desktop Entry]
Version=1.5
Type=Application
Name=Finance Tracker
Comment=Gestione delle finanze personali, locale e senza cloud
Comment[en]=Local-first personal finance tracker
Exec=$BIN_DST
Path=$INSTALL_DIR
Icon=finance-tracker
Terminal=false
Categories=Office;Finance;
Keywords=finance;budget;bank;money;finanze;spese;conti;
StartupNotify=true
StartupWMClass=Finance Tracker
EOF

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$DESKTOP_DIR" >/dev/null 2>&1 || true
fi

echo "[OK] Installed binary: $BIN_DST ($(du -h "$BIN_DST" | cut -f1))"
echo "[OK] Installed desktop entry: $DESKTOP_FILE"
