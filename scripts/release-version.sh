#!/bin/bash
# 校验发布标签与工作区版本，并确认对应的说明文件存在，成功时输出版本号。用法：release-version.sh <标签>
# 标签须为 v<版本> 或 v<版本>-rc.<n>（n 为数字），版本取自工作区 Cargo.toml；不一致时向 stderr 写出原因并返回 1。
set -euo pipefail
[ $# -eq 1 ] || { echo "usage: release-version.sh <tag>" >&2; exit 2; }
source "$(dirname "$0")/app.env"
VERSION="$(app_version)"
TAG="$1"
RC="${TAG#"v$VERSION-rc."}"
if [ "$TAG" != "v$VERSION" ] && { [ "$RC" = "$TAG" ] || [[ ! "$RC" =~ ^[0-9]+$ ]]; }; then
  echo "error: 标签与工作区版本不一致：${TAG}（工作区版本 ${VERSION}）" >&2
  exit 1
fi
NOTES="docs/releases/$VERSION.md"
if [ ! -f "$(dirname "$0")/../$NOTES" ]; then
  echo "error: 缺少发布说明文件 $NOTES" >&2
  exit 1
fi
echo "$VERSION"
