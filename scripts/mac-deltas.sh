#!/bin/bash
# 从发布镜像内的应用生成差分，只有还原版本和签名都正确的差分才进入发布目录。
set -euo pipefail
if [ "$#" -ne 2 ] || [ ! -f "$1" ] || [ ! -d "$2" ]; then
  echo "用法：scripts/mac-deltas.sh <新版 dmg> <旧版 dmg 目录>" >&2
  exit 2
fi
if [ -z "${SPARKLE_DIR:-}" ] || [ ! -x "$SPARKLE_DIR/bin/BinaryDelta" ]; then
  echo "生成差分需要将 SPARKLE_DIR 指向含 bin/BinaryDelta 的解压目录" >&2
  exit 1
fi
source "$(dirname "$0")/app.env"
BINARY_DELTA="$SPARKLE_DIR/bin/BinaryDelta"
DIST="$(cd "$(dirname "$1")" && pwd)"
WORK="$(mktemp -d "$DIST/.mac-deltas.XXXXXX")"

# 镜像只读挂载，强制卸载可避免索引进程占用卷时中断发布。
# 退出时卸载镜像并清除临时差分。卸载失败时返回非零，清理不能跨入挂载卷。
cleanup() {
  local failed=0 point
  for point in "$WORK/old" "$WORK/new"; do
    if [ -d "$point" ]; then
      hdiutil detach -force -quiet "$point" || failed=1
    fi
  done
  rm -rfx "$WORK"
  if [ "$failed" -ne 0 ]; then
    exit 1
  fi
}
trap cleanup EXIT

# 将第一个参数指定的镜像只读挂载到第二个参数指定的目录，失败时返回非零。
attach() {
  hdiutil attach -quiet -readonly -nobrowse -noautoopen -mountpoint "$2" "$1"
}

# 输出传入应用的原始版本号，读取失败时返回非零。差分匹配要求版本号逐字一致。
bundle_version() {
  plutil -extract CFBundleVersion raw -o - "$1/Contents/Info.plist"
}

attach "$1" "$WORK/new"
NEW_APP="$WORK/new/$APP_NAME.app"
NEW_VERSION="$(bundle_version "$NEW_APP")"
codesign --verify --deep --strict "$NEW_APP"

shopt -s nullglob
for dmg in "$2"/*.dmg; do
  attach "$dmg" "$WORK/old"
  old_app="$WORK/old/$APP_NAME.app"
  old_version="$(bundle_version "$old_app")"
  if [ "$old_version" = "$NEW_VERSION" ]; then
    echo "新旧应用的 CFBundleVersion 相同：$old_version" >&2
    exit 1
  fi
  if [ ! -d "$old_app/Contents/Frameworks/Sparkle.framework" ]; then
    echo "跳过 ${dmg##*/}：未包含 Sparkle.framework，不支持应用内更新"
  else
    delta="$WORK/$APP_NAME-$NEW_VERSION-macos-from-$old_version.delta"
    restored="$WORK/$APP_NAME.app"
    "$BINARY_DELTA" create "$old_app" "$NEW_APP" "$delta"
    "$BINARY_DELTA" apply "$old_app" "$restored" "$delta"
    restored_version="$(bundle_version "$restored")"
    if [ "$restored_version" != "$NEW_VERSION" ]; then
      echo "差分还原版本不符：期望 ${NEW_VERSION}，实际 $restored_version" >&2
      exit 1
    fi
    codesign --verify --deep --strict "$restored"
    mv "$delta" "$DIST/"
    rm -rf "$restored"
  fi
  hdiutil detach -force -quiet "$WORK/old"
done
