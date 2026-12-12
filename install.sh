#!/bin/sh
# Build Hematite and install it for the current user (no root needed).
set -eu
cd "$(dirname "$0")"
# a release tarball ships the binary next to this script; a source checkout builds it
if [ -x ./hematite ]; then
    bin=./hematite
else
    cargo build --release
    bin=target/release/hematite
fi
mkdir -p ~/.local/bin ~/.local/share/applications
install -m 755 "$bin" ~/.local/bin/hematite
for s in 16 24 32 48 64 128 256 512; do
    install -D -m 644 assets/hematite-$s.png ~/.local/share/icons/hicolor/${s}x${s}/apps/hematite.png
done
install -D -m 644 assets/hematite.svg ~/.local/share/icons/hicolor/scalable/apps/hematite.svg
install -m 644 assets/hematite.desktop ~/.local/share/applications/hematite.desktop
gtk-update-icon-cache -qtf ~/.local/share/icons/hicolor 2>/dev/null || true
update-desktop-database -q ~/.local/share/applications 2>/dev/null || true
echo "Installed: ~/.local/bin/hematite and the Hematite launcher."
