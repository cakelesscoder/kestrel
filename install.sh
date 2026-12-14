#!/bin/sh
# Install Kestrel for this user: binary in ~/Programs/Kestrel, launcher + icon in ~/.local/share.
# Usage: ./install.sh [path/to/kestrel-binary]   (default: target/release/kestrel)
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
SRC=${1:-$HERE/target/release/kestrel}
DEST=$HOME/Programs/Kestrel
[ -x "$SRC" ] || { echo "No binary at $SRC — build with: cargo build --release -p kestrel"; exit 1; }
mkdir -p "$DEST" "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/scalable/apps" "$HOME/.local/bin"
# Keep the previous build so a bad update can be rolled back by hand.
[ -f "$DEST/kestrel" ] && mv -f "$DEST/kestrel" "$DEST/kestrel.old"
cp "$SRC" "$DEST/kestrel"
cp "$HERE/data/kestrel.svg" "$DEST/kestrel.svg"
cp "$HERE/data/kestrel.svg" "$HOME/.local/share/icons/hicolor/scalable/apps/kestrel.svg"
sed "s|@BIN@|$DEST/kestrel|g" "$HERE/data/kestrel.desktop" > "$HOME/.local/share/applications/kestrel.desktop"
ln -sf "$DEST/kestrel" "$HOME/.local/bin/kestrel"
command -v update-desktop-database >/dev/null && update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
echo "Installed Kestrel to $DEST (launcher: Kestrel, command: kestrel)."
echo "To make it the default browser: xdg-settings set default-web-browser kestrel.desktop"
