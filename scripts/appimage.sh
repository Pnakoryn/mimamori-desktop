#!/usr/bin/env bash
# appimage.sh [outdir]: build the Linux AppImage (docs/decisions/2026-12-23-203-appimage.md).
# Needs cargo-zigbuild, zig 0.15.2 (`mise x zig@0.15.2 -- scripts/appimage.sh`), curl, unzip and desktop-file-validate.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")/.."
out=$(realpath -m "${1:-dist}")
cache=${XDG_CACHE_HOME:-$HOME/.cache}/mimamori-appimage
# The oldest glibc the AppImage runs on: Ubuntu 22.04's, Debian 12 has 2.36.
glibc=2.35
target=x86_64-unknown-linux-gnu
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)

# fetch <name> <sha256> <url>: a pinned download, checked every time it is used.
fetch() {
  mkdir -p "$cache"
  [ -f "$cache/$1" ] || curl -sSfL -o "$cache/$1" "$3"
  echo "$2  $cache/$1" | sha256sum -c --quiet -
}
fetch appimagetool ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0 \
  https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage
fetch runtime 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d \
  https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
fetch NotoSansJP.zip 2bbdd2c20f30670b39ca735c96d75f1fdabdb348103e43b820cf17701fd22b18 \
  https://github.com/notofonts/noto-cjk/releases/download/Sans2.004/16_NotoSansJP.zip

cargo zigbuild --release --locked --target "$target.$glibc"
bin=${CARGO_TARGET_DIR:-target}/$target/release/mimamori-desktop

app=$(mktemp -d)
trap 'find "$app" -delete' EXIT
install -Dm755 "$bin" "$app/usr/bin/mimamori-desktop"
install -Dm644 packaging/mimamori-desktop.desktop \
  "$app/usr/share/applications/mimamori-desktop.desktop"
install -Dm644 packaging/mimamori-desktop.svg \
  "$app/usr/share/icons/hicolor/scalable/apps/mimamori-desktop.svg"
install -Dm644 LICENSE "$app/usr/share/licenses/mimamori-desktop/LICENSE"
fonts=$app/usr/share/mimamori-desktop/fonts
mkdir -p "$fonts"
unzip -qj "$cache/NotoSansJP.zip" '*NotoSansJP-Regular.otf' '*NotoSansJP-Bold.otf' -d "$fonts"
unzip -qjp "$cache/NotoSansJP.zip" '*LICENSE*' >"$app/usr/share/licenses/mimamori-desktop/NotoSansJP"
desktop-file-validate "$app/usr/share/applications/mimamori-desktop.desktop"
ln -s usr/share/applications/mimamori-desktop.desktop "$app/mimamori-desktop.desktop"
ln -s usr/share/icons/hicolor/scalable/apps/mimamori-desktop.svg "$app/mimamori-desktop.svg"
ln -s usr/bin/mimamori-desktop "$app/AppRun"

mkdir -p "$out"
file=$out/mimamori-desktop-$version-x86_64.AppImage
chmod +x "$cache/appimagetool"
# Extract-and-run: the build machine may have no FUSE.
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$cache/appimagetool" \
  --runtime-file "$cache/runtime" "$app" "$file"
(cd "$out" && sha256sum "$(basename "$file")" >"$(basename "$file").sha256")
echo "$file"
