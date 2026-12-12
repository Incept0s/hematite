#!/bin/sh
# Pack target/release/hematite into Hematite-<version>-x86_64.AppImage.
# Needs appimagetool on PATH or in $APPIMAGETOOL.
set -eu
cd "$(dirname "$0")/.."
v=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
a=target/AppDir
rm -rf "$a"
mkdir -p "$a/usr/bin" "$a/usr/share/applications" "$a/usr/share/icons/hicolor/256x256/apps" "$a/usr/share/licenses/hematite"
cp target/release/hematite "$a/usr/bin/"
cp LICENSE THIRD-PARTY-NOTICES.txt "$a/usr/share/licenses/hematite/"
cp assets/hematite.desktop "$a/" && cp assets/hematite.desktop "$a/usr/share/applications/"
cp assets/hematite-256.png "$a/hematite.png" && cp assets/hematite-256.png "$a/usr/share/icons/hicolor/256x256/apps/hematite.png"
ln -s hematite.png "$a/.DirIcon"
ln -s usr/bin/hematite "$a/AppRun"
# the tool is an AppImage itself: extract-and-run works without FUSE
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "${APPIMAGETOOL:-appimagetool}" "$a" "target/Hematite-$v-x86_64.AppImage"
