#!/bin/sh
# Builds dist/harkara_VERSION_ARCH.deb, and an AppImage when `appimagetool` is installed.
# Needs dpkg-deb and the build packages listed in .github/workflows/release.yml.
set -eu
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
arch=$(dpkg --print-architecture)
cargo build --release --locked -p harkara-app -p harkara-cli
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root="$work/deb"
install -Dm755 target/release/harkara-desktop "$root/usr/bin/harkara-desktop"
install -Dm755 target/release/harkara "$root/usr/bin/harkara"
install -Dm644 packaging/harkara.desktop "$root/usr/share/applications/harkara.desktop"
install -Dm644 packaging/icon.png "$root/usr/share/icons/hicolor/1024x1024/apps/harkara.png"
for f in js/vendor/*LICENSE*; do install -Dm644 "$f" "$root/usr/share/doc/harkara/$(basename "$f")"; done
mkdir -p "$root/DEBIAN" dist
cat >"$root/DEBIAN/control" <<CONTROL
Package: harkara
Version: $version
Architecture: $arch
Maintainer: Harkara
Section: devel
Priority: optional
Depends: libc6, libstdc++6, libgcc-s1, libfontconfig1, libfreetype6, libxkbcommon0, libxkbcommon-x11-0, libxcb1, libwayland-client0, libvulkan1
Description: API client for Postman collections
 Sends requests, runs collections and their tests, and keeps everything on this computer.
CONTROL
dpkg-deb --root-owner-group --build "$root" "dist/harkara_${version}_$arch.deb"
if command -v appimagetool >/dev/null; then
    dir="$work/Harkara.AppDir"
    mkdir -p "$dir"
    cp -R "$root/usr" "$dir/usr"
    cp packaging/harkara.desktop packaging/icon.png "$dir/"
    mv "$dir/icon.png" "$dir/harkara.png"
    ln -s usr/bin/harkara-desktop "$dir/AppRun"
    appimagetool "$dir" "dist/Harkara-$version-$(uname -m).AppImage"
fi
ls dist
