# Releasing TabTile

[中文](#发布流程)

Pushing a version tag runs `.github/workflows/release.yml`, which builds every release file and creates a **draft** release. Nothing becomes public until the draft is published on GitHub.

## One-time setup

### macOS signing identity

The macOS app is signed with the project's own certificate. Create it once on a Mac and export it:

```sh
scripts/mac-selfsign-setup.sh --export ~/TabTile-signing
```

Add the two exported files as repository secrets. Pipe them in so their contents never appear in the terminal:

```sh
base64 -i ~/TabTile-signing/TabTile-Signing.p12 | tr -d '\n' | gh secret set MACOS_SIGNING_P12_BASE64
gh secret set MACOS_SIGNING_P12_PASSWORD < ~/TabTile-signing/TabTile-Signing.p12.password
```

Keep using the same certificate for every release. macOS ties the Accessibility permission to the signing certificate, so a new certificate makes users grant the permission again after they upgrade.

### Update signing key

Sparkle and WinSparkle use one Ed25519 key pair for the DMG, macOS deltas and both Windows installers. **Keep the existing key for an established release channel.** Only when setting up a new channel, use Bash and OpenSSL 3 to create a private PEM outside the repository and export the 32-byte public key in Base64.

```bash
(
  set -euo pipefail
  umask 077
  mkdir -p "$HOME/TabTile-signing"
  key="$HOME/TabTile-signing/TabTile-update-ed25519.pem"
  if [[ -e "$key" || -L "$key" ]]; then
    echo "$key already exists" >&2
    exit 1
  fi
  (set -C && openssl genpkey -algorithm ED25519 > "$key")
  public="$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | openssl base64)"
  printf '%s\n' "$public" > packaging/update-public-key.txt
)
```

Commit only `packaging/update-public-key.txt`. Back up the private PEM and the macOS signing identity offline. Store the entire PEM, including its header and footer, as a repository secret.

```sh
gh secret set UPDATE_ED25519_PRIVATE_KEY < "$HOME/TabTile-signing/TabTile-update-ed25519.pem"
```

If the update key is lost, installed Windows copies need a manual upgrade. On macOS, ship a build containing the new public key, sign its DMG with the matching new private key, and keep the same app signing identity. The certificate alone cannot rescue an invalid update signature.

## Cutting a release

1. Set `version` in the root `Cargo.toml` and run `cargo update --workspace` to refresh `Cargo.lock`. Write `docs/releases/<version>.md` in English followed by Chinese before tagging. Both `v1.2.0` and `v1.2.0-rc.1` require `docs/releases/1.2.0.md`. A missing file stops all three builds. Commit the changes and push to `main`.
2. Wait for CI on `main` to pass. CI does not run on tags. The release workflow runs the appcast tests only.
3. Tag that commit and push the tag. Use `v<version>` for a release, or `v<version>-rc.<n>` for a release candidate, which becomes a draft prerelease. `scripts/release-version.sh` rejects a tag that does not match the version in `Cargo.toml`.

   ```sh
   git tag v1.2.0 <commit>
   git push origin v1.2.0
   ```

4. The workflow uses the Markdown file as the draft body and renders it as HTML for both feeds. An empty result stops the release. It signs the DMG, each delta and both installers with OpenSSL 3, verifies each against the public key in the tagged commit, then generates the checksums. The draft contains eight files plus up to three deltas (8–11 files in total).
   - `TabTile-<version>-macos-universal.dmg` uses ULMO compression and contains the universal app signed with the project certificate, without notarization.
   - `TabTile-<version>-macos-from-<old-version>.delta` updates the signed app from an earlier DMG to the signed app in the new DMG. Both versions come from the apps' `CFBundleVersion` values.
   - `TabTile-<version>-windows-<x64|arm64>-setup.exe` and `TabTile-<version>-windows-<x64|arm64>.zip` have no Windows code signature. Only the installers include WinSparkle.
   - `appcast-macos.xml` and `appcast-windows.xml` carry the package signatures.
   - `SHA256SUMS.txt` covers the DMG, every delta, both installers, both zips and both feeds (7–10 files).

The macOS job downloads the universal DMGs from the three most recent published releases, excluding drafts and prereleases. A failed download stops the job. `scripts/mac-deltas.sh` skips apps without `Sparkle.framework` (1.1.6 and earlier). It applies each delta to the old app and checks the restored version and code signature before keeping the delta. The full DMG is always available.

The copy of Sparkle in the **old app** applies the delta. When upgrading Sparkle, check that each supported source version can still read the delta format produced by the new tool.

## Before publishing

1. Download all files from the draft, including any deltas, and run `shasum -a 256 -c SHA256SUMS.txt` in that directory.
2. Check both XML files for one item each, the bilingual notes, and the workspace version without a tag prefix or RC suffix. Check every download URL against the actual tag, including any RC suffix, and each length and Ed25519 signature against its package.
   - The macOS feed requires macOS 14.0. The only direct `enclosure` under `item` must point to the full DMG. Check that `sparkle:deltas` has one `enclosure` per draft delta and is absent when there are none. Match each `sparkle:deltaFrom` exactly to the old app's `CFBundleVersion` and check the tagged `.delta` URL, byte length and Ed25519 signature against the draft asset.
   - The Windows feed targets the x64 and ARM64 installers with `/SILENT /SP- /UPDATED` and contains no deltas. Neither zip belongs in a feed.
3. On macOS, install over the previous version and confirm the layout shortcuts still work without granting Accessibility again. On Windows, run the installer while TabTile is running, reopen the app and check that settings are preserved. Confirm the portable zip has no `WinSparkle.dll`.
4. Publish the stable draft as the latest release on GitHub, or run `gh release edit v<version> --draft=false --latest`. The app reads both platform feeds through `releases/latest/download/`. Keep candidates marked as prereleases.

If the release job stops while uploading files, it can leave an incomplete draft. While the release is still a draft, delete it but keep the tag with `gh release delete <tag>`, then re-run the failed job. Do not mix files from different runs.

A release candidate carries the same version number as the final release, so a computer running `v1.2.0-rc.1` is not offered `v1.2.0`. Install the final release over it manually.

When a release candidate is no longer needed, delete it together with its tag: `gh release delete v<version>-rc.<n> --cleanup-tag`.

---

# 发布流程

推送版本标签时，`.github/workflows/release.yml` 会构建全部发布文件，并生成一个**草稿** Release。在 GitHub 上发布草稿之前，不会公开任何内容。

## 一次性准备

### macOS 签名身份

macOS 应用用项目自己的证书签名。在 Mac 上生成一次并导出：

```sh
scripts/mac-selfsign-setup.sh --export ~/TabTile-signing
```

把导出的两个文件添加为仓库密钥。用管道传入，内容不会出现在终端里：

```sh
base64 -i ~/TabTile-signing/TabTile-Signing.p12 | tr -d '\n' | gh secret set MACOS_SIGNING_P12_BASE64
gh secret set MACOS_SIGNING_P12_PASSWORD < ~/TabTile-signing/TabTile-Signing.p12.password
```

每个版本都要用同一张证书。macOS 的辅助功能授权和签名证书绑定，换了证书，用户升级后就要重新授权。

### 更新签名密钥

Sparkle 和 WinSparkle 共用一对 Ed25519 密钥，为 DMG、macOS 差分包和两个 Windows 安装程序签名。**已有发布渠道须沿用原密钥。** 仅在首次建立发布渠道时，用 Bash 和 OpenSSL 3 在仓库外生成私钥 PEM，并将 32 字节原始公钥导出为 Base64。

```bash
(
  set -euo pipefail
  umask 077
  mkdir -p "$HOME/TabTile-signing"
  key="$HOME/TabTile-signing/TabTile-update-ed25519.pem"
  if [[ -e "$key" || -L "$key" ]]; then
    echo "$key 已存在，不覆盖" >&2
    exit 1
  fi
  (set -C && openssl genpkey -algorithm ED25519 > "$key")
  public="$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | openssl base64)"
  printf '%s\n' "$public" > packaging/update-public-key.txt
)
```

只提交 `packaging/update-public-key.txt`。离线备份私钥 PEM 和 macOS 签名身份。把包含首尾标记的完整 PEM 保存为仓库密钥。

```sh
gh secret set UPDATE_ED25519_PRIVATE_KEY < "$HOME/TabTile-signing/TabTile-update-ed25519.pem"
```

如果丢失更新私钥，已安装的 Windows 版本需要手动升级。macOS 可以在新版中嵌入新公钥，用配套的新私钥签署 DMG，并继续使用原应用签名身份。仅凭证书无法让签名错误的更新包通过校验。

## 发布新版本

1. 修改根目录 `Cargo.toml` 里的 `version`，运行 `cargo update --workspace` 更新 `Cargo.lock`。打标签前写好 `docs/releases/<版本>.md`，先英文后中文。`v1.2.0` 和 `v1.2.0-rc.1` 都使用 `docs/releases/1.2.0.md`。文件缺失时三个构建任务都会停止。将改动提交并推送到 `main`。
2. 等 `main` 上的 CI 通过。推送标签不会触发 CI，发布工作流只运行更新清单测试。
3. 给这个提交打标签并推送。正式版用 `v<版本>`，候选版用 `v<版本>-rc.<n>`，候选版会生成草稿预发布。标签与 `Cargo.toml` 里的版本不一致时，`scripts/release-version.sh` 会拒绝构建。

   ```sh
   git tag v1.2.0 <提交>
   git push origin v1.2.0
   ```

4. 工作流直接用 Markdown 文件作为草稿正文，转成 HTML 后写入两份更新清单。转换结果为空时停止发布。工作流用 OpenSSL 3 对 DMG、每个差分包和两个安装程序签名，用标签对应提交里的公钥逐包验签，最后计算校验和。草稿包含八个固定文件和最多三个差分包，共 8 至 11 个文件。
   - `TabTile-<版本>-macos-universal.dmg` 使用 ULMO 压缩，包含用项目证书签名的通用版应用，未经公证。
   - `TabTile-<版本>-macos-from-<旧版本>.delta` 将旧版 DMG 中已签名的应用更新为新版 DMG 中已签名的应用。新旧版本号均取自各自应用的 `CFBundleVersion`。
   - `TabTile-<版本>-windows-<x64|arm64>-setup.exe` 与 `TabTile-<版本>-windows-<x64|arm64>.zip` 均没有 Windows 代码签名。只有安装程序包含 WinSparkle。
   - `appcast-macos.xml` 和 `appcast-windows.xml` 包含对应更新包的签名。
   - `SHA256SUMS.txt` 覆盖 DMG、全部差分包、两个安装程序、两个 zip 和两份更新清单，共 7 至 10 个文件。

macOS 任务下载最近三个已公开正式版的通用 DMG，排除草稿和预发布版。下载失败时任务停止。`scripts/mac-deltas.sh` 跳过没有 `Sparkle.framework` 的旧应用（1.1.6 及更早版本）。每生成一个差分包，脚本都会用旧应用还原一次，核对还原后的版本号和代码签名，通过后才保留差分包。完整 DMG 始终提供。

差分由**旧版应用自带的 Sparkle** 还原。升级 Sparkle 时，须确认每个提供差分的旧版本仍能读取新工具生成的差分格式。

## 发布前检查

1. 下载草稿的全部文件（含所有差分包），在同一目录中运行 `shasum -a 256 -c SHA256SUMS.txt` 核对。
2. 确认两份 XML 各有一条记录，含双语说明，版本号与工作区一致，不带标签前缀和候选后缀。逐包核对下载地址使用实际标签（保留候选后缀），长度和 Ed25519 签名与包匹配。
   - macOS 清单最低系统为 14.0，`item` 直属的 `enclosure` 只有完整 DMG。确认 `sparkle:deltas` 下的 `enclosure` 与草稿里的差分包一一对应，没有差分包时应省略 `sparkle:deltas`。逐条确认 `sparkle:deltaFrom` 与旧应用的 `CFBundleVersion` 逐字一致，并核对带实际标签的 `.delta` 网址、字节长度和 Ed25519 签名。
   - Windows 清单指向 x64 与 ARM64 安装程序，参数均为 `/SILENT /SP- /UPDATED`，不含差分。两份清单都不应指向 zip。
3. 在 macOS 上覆盖安装旧版本，确认布局快捷键仍然可用，不需要重新授权辅助功能。在 Windows 上，趁 TabTile 正在运行时运行安装程序，重开应用后确认配置保留。检查免安装 zip 中没有 `WinSparkle.dll`。
4. 在 GitHub 上把正式版草稿发布为最新版，或运行 `gh release edit v<版本> --draft=false --latest`。应用通过 `releases/latest/download/` 读取各平台清单。候选版仍须标记为预发布。

发布任务如果在上传文件时中断，可能留下不完整的草稿。趁它还是草稿，用 `gh release delete <标签>` 删除草稿并保留标签，再重跑失败的任务。不要混用不同批次的文件。

候选版和正式版的版本号相同，装了 `v1.2.0-rc.1` 的电脑不会收到 `v1.2.0` 的更新提示，需要手动覆盖安装正式版。

不再需要候选版时，连同标签一起删除：`gh release delete v<版本>-rc.<n> --cleanup-tag`。
