#!/usr/bin/env bash
set -euo pipefail

# Install Rowser's desktop entry and hicolor icons into the user's XDG data dir
# so app launchers (Rofi, Walker, GNOME, KDE, etc.) display the official logo.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"

ICON_DIR="$DATA_HOME/icons/hicolor"
APP_DIR="$DATA_HOME/applications"

for size in 32 64 128 256; do
    src="$REPO_DIR/assets/icon-${size}.png"
    dst="$ICON_DIR/${size}x${size}/apps/rowser.png"
    mkdir -p "$(dirname "$dst")"
    cp "$src" "$dst"
done

mkdir -p "$ICON_DIR/512x512/apps"
cp "$REPO_DIR/assets/logo.png" "$ICON_DIR/512x512/apps/rowser.png"

mkdir -p "$APP_DIR"
cat > "$APP_DIR/rowser.desktop" <<EOF
[Desktop Entry]
Name=Rowser
Comment=Cyberpunk Chromium-based browser in Rust with persistent tab folders
Exec=$REPO_DIR/run.sh %U
Icon=rowser
Terminal=false
Type=Application
Categories=Network;WebBrowser;
StartupWMClass=rowser
MimeType=x-scheme-handler/unknown;x-scheme-handler/about;text/html;application/xhtml+xml;x-scheme-handler/http;x-scheme-handler/https;
EOF
chmod 644 "$APP_DIR/rowser.desktop"

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$ICON_DIR" >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi

mkdir -p "$HOME/.local/bin"
ln -sfn "$REPO_DIR/target/release/rowser" "$HOME/.local/bin/rowser"

echo "[rowser] Installed icons to $ICON_DIR, launcher to $APP_DIR/rowser.desktop, and CLI symlink to $HOME/.local/bin/rowser"
