#!/bin/sh
# Builds dist/Harkara-VERSION-ARCH.dmg: packaging/macos.sh [TARGET]
# With MACOS_IDENTITY ("Developer ID Application: ..."), the app is signed for other computers. With NOTARY_PROFILE
# too (see `xcrun notarytool store-credentials`), Apple checks it. Without both, macOS warns when it was downloaded.
set -eu
cd "$(dirname "$0")/.."
target=${1:-$(rustc -vV | sed -n 's/^host: //p')}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release --locked --target "$target" -p harkara-app -p harkara-cli
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app="$work/dmg/Harkara.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work/icon.iconset" dist
cp "target/$target/release/harkara-desktop" "target/$target/release/harkara" "$app/Contents/MacOS/"
for s in 16 32 128 256 512; do
    sips -z $s $s packaging/icon.png --out "$work/icon.iconset/icon_${s}x$s.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) packaging/icon.png --out "$work/icon.iconset/icon_${s}x$s@2x.png" >/dev/null
done
iconutil -c icns "$work/icon.iconset" -o "$app/Contents/Resources/icon.icns"
cp js/vendor/*LICENSE* "$app/Contents/Resources/"
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Harkara</string>
<key>CFBundleIdentifier</key><string>app.harkara.desktop</string>
<key>CFBundleExecutable</key><string>harkara-desktop</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
if [ -n "${MACOS_IDENTITY:-}" ]; then
    codesign --force --options runtime --timestamp --sign "$MACOS_IDENTITY" "$app/Contents/MacOS/harkara"
    codesign --force --options runtime --timestamp --sign "$MACOS_IDENTITY" "$app"
else
    codesign --force --sign - "$app/Contents/MacOS/harkara"
    codesign --force --sign - "$app"
fi
codesign --verify --deep --strict "$app"
ln -s /Applications "$work/dmg/Applications"
dmg="dist/Harkara-$version-${target%%-*}.dmg"
hdiutil create -quiet -ov -volname Harkara -srcfolder "$work/dmg" -format UDZO "$dmg"
if [ -n "${MACOS_IDENTITY:-}" ] && [ -n "${NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$dmg" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$dmg"
fi
echo "$dmg"
