#!/bin/bash
# 构建常驻程序 target/TabTile.app（LSUIElement，菜单栏应用）。
# Contents/MacOS 里同时放图标辅助进程 tabtile-iconhelper 与设置程序 tabtile-settings（常驻进程从可执行文件同目录启动它们）。
# 用项目自建证书签名，重建后辅助功能授权仍保留。
# 用法：scripts/mac-app-bundle.sh [--release]
# 设置 SPARKLE_DIR 为框架解压目录时随包分发更新组件，未设置的开发构建保留下载入口。
# 发布构建使用 --prebuilt <暂存目录>，从 bin/ 取通用二进制，向 volume/ 写入应用包。
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
source scripts/app.env
APP_VERSION="$(app_version)"
PROFILE=debug
APP="target/$APP_NAME.app"
if [ "${1:-}" = "--prebuilt" ]; then
  PROFILE=universal
  BIN_DIR="${2:?缺少发布暂存目录}/bin"
  APP="$2/volume/$APP_NAME.app"
  mkdir "$APP"
else
  if [ "${1:-}" = "--release" ]; then
    PROFILE=release
    cargo build -q --release -p tabtile -p tabtile-iconhelper -p tabtile-settings
  else
    cargo build -q -p tabtile -p tabtile-iconhelper -p tabtile-settings
  fi
  BIN_DIR="target/$PROFILE"
  rm -rf "$APP"
fi

mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_DIR/tabtile" "$APP/Contents/MacOS/tabtile"
cp assets/icons/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
cp "$BIN_DIR/tabtile-iconhelper" "$APP/Contents/MacOS/tabtile-iconhelper"
cp "$BIN_DIR/tabtile-settings" "$APP/Contents/MacOS/tabtile-settings"
if [ "$PROFILE" = universal ]; then
  cp LICENSE "$2/volume/THIRD-PARTY-LICENSES" "$APP/Contents/Resources/"
fi
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$APP_ID</string>
  <key>CFBundleName</key><string>$APP_NAME</string>
  <key>CFBundleExecutable</key><string>tabtile</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$APP_VERSION</string>
  <key>CFBundleVersion</key><string>$APP_VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
if [ -n "${SPARKLE_DIR:-}" ]; then
  FRAMEWORK="$APP/Contents/Frameworks/Sparkle.framework"
  mkdir -p "$APP/Contents/Frameworks"
  ditto "$SPARKLE_DIR/Sparkle.framework" "$FRAMEWORK"
  PUBLIC_KEY="$(tr -d '[:space:]' < packaging/update-public-key.txt)"
  PLIST="$APP/Contents/Info.plist"
  plutil -insert SUPublicEDKey -string "$PUBLIC_KEY" "$PLIST"
  plutil -insert SUEnableAutomaticChecks -bool false "$PLIST"
  plutil -insert SUAllowsAutomaticUpdates -bool false "$PLIST"
  plutil -insert CFBundleLocalizations -json '["en","zh_CN"]' "$PLIST"

  # 外层签名会记录内层组件的签名，必须由内向外签。
  VERSION_DIR="$FRAMEWORK/Versions/Current"
  for component in "$VERSION_DIR"/XPCServices/*.xpc "$VERSION_DIR/Autoupdate" "$VERSION_DIR/Updater.app"; do
    codesign --force -s "$SIGN_IDENTITY" "$component"
  done
  codesign --force -s "$SIGN_IDENTITY" "$FRAMEWORK"
fi
codesign --force -s "$SIGN_IDENTITY" "$APP/Contents/MacOS/tabtile-iconhelper"
codesign --force -s "$SIGN_IDENTITY" "$APP/Contents/MacOS/tabtile-settings"
codesign --force -s "$SIGN_IDENTITY" "$APP"
codesign --verify --deep --strict "$APP"
echo "bundle: $APP ($PROFILE)"
