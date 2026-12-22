#!/bin/sh
# Build Hematite.app and Hematite.dmg for Apple Silicon, on any Mac. Run from the repo root.
set -eu
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
target=aarch64-apple-darwin
cargo build --release --locked --target $target
out=target/macos
app=$out/Hematite.app
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/$target/release/hematite "$app/Contents/MacOS/hematite"
lipo "$app/Contents/MacOS/hematite" -verify_arch arm64
cp LICENSE THIRD-PARTY-NOTICES.txt "$app/Contents/Resources/"

# icon set: 16..512 points at 1x and 2x
set_dir=$out/hematite.iconset
mkdir -p "$set_dir"
for s in 16 32 128 256 512; do
    sips -z $s $s assets/hematite-1024.png --out "$set_dir/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) assets/hematite-1024.png --out "$set_dir/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$set_dir" -o "$app/Contents/Resources/hematite.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Hematite</string>
    <key>CFBundleDisplayName</key><string>Hematite</string>
    <key>CFBundleIdentifier</key><string>app.hematite.Hematite</string>
    <key>CFBundleExecutable</key><string>hematite</string>
    <key>CFBundleIconFile</key><string>hematite</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# ad-hoc signature: no Apple Developer ID, so Gatekeeper still asks once
codesign --force --deep --sign - "$app"

dmg_root=$out/dmg
mkdir -p "$dmg_root"
cp -R "$app" "$dmg_root/"
ln -s /Applications "$dmg_root/Applications"
hdiutil create -quiet -volname Hematite -srcfolder "$dmg_root" -ov -format UDZO "$out/Hematite-$version-macos-arm64.dmg"
echo "Built $out/Hematite-$version-macos-arm64.dmg"
