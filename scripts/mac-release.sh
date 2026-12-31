#!/bin/bash
# 构建并签名 macOS 通用安装包，产物和 SHA-256 输出到本机。
set -euo pipefail
cd "$(dirname "$0")/.."
if [ -z "${SPARKLE_DIR:-}" ] || [ ! -d "$SPARKLE_DIR/Sparkle.framework" ]; then
  echo "打包正式版需要将 SPARKLE_DIR 指向含 Sparkle.framework 的解压目录" >&2
  exit 1
fi
export PATH="$HOME/.cargo/bin:$PATH"
source scripts/app.env

VERSION="$(app_version)"
DIST=target/dist
DMG="$APP_NAME-$VERSION-macos-universal.dmg"
mkdir -p "$DIST"
WORK="$(mktemp -d "$DIST/.mac-release.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/bin" "$WORK/volume"

ARCHS=(x86_64-apple-darwin aarch64-apple-darwin)
PRODUCTS=(tabtile tabtile-iconhelper tabtile-settings)
for arch in "${ARCHS[@]}"; do
  echo "构建 $arch"
  cargo build --locked --release --target "$arch" --target-dir target --bins \
    -p tabtile -p tabtile-iconhelper -p tabtile-settings \
    --message-format json-render-diagnostics > "$WORK/$arch.jsonl"
done
for product in "${PRODUCTS[@]}"; do
  lipo -create "target/${ARCHS[0]}/release/$product" "target/${ARCHS[1]}/release/$product" \
    -output "$WORK/bin/$product"
done

for crate in app iconhelper settings; do
  cargo about generate --locked --fail --format json --config packaging/macos-about.toml \
    --manifest-path "crates/$crate/Cargo.toml" --output-file "$WORK/$crate-licenses.json"
done
python3 -B packaging/macos-licenses.py "$WORK" \
  "$WORK/volume/THIRD-PARTY-LICENSES" "${ARCHS[@]}"
cp LICENSE NOTICE "$WORK/volume/"

scripts/mac-app-bundle.sh --prebuilt "$WORK"
ln -s /Applications "$WORK/volume/Applications"
hdiutil create -format ULMO -fs HFS+ -volname "$APP_NAME" \
  -srcfolder "$WORK/volume" "$WORK/$DMG"
mv -f "$WORK/$DMG" "$DIST/$DMG"
shasum -a 256 "$DIST/$DMG"
