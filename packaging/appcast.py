"""用 OpenSSL 3 签署安装包和差分包，按随应用分发的公钥验签并生成两份更新清单。"""

import argparse
import base64
from email.utils import formatdate
from pathlib import Path
import subprocess
import tempfile
from xml.sax.saxutils import escape, quoteattr


PUBLIC_KEY = Path(__file__).with_name("update-public-key.txt")
REPOSITORY = "https://github.com/Jason213/TabTile"
# RFC 8410 的 Ed25519 SubjectPublicKeyInfo 头，后接 32 字节原始公钥。
ED25519_HEADER = bytes.fromhex("302a300506032b6570032100")


def enclosure(package, tag, os_name, key, public_der, signature, delta_from=None):
    """用 key 签署 package 并以 public_der 验证，失败抛出异常。signature 为临时文件。

    返回实际发布标签 tag 下的下载项。Windows 包携带架构 os_name 与安装参数，
    macOS 差分包用 delta_from 指定旧应用的 CFBundleVersion。
    """
    length = package.stat().st_size
    command = ["openssl", "pkeyutl", "-rawin", "-in", package]
    subprocess.run(
        command + ["-sign", "-inkey", key, "-out", signature],
        check=True,
        stdin=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    subprocess.run(
        command + ["-verify", "-pubin", "-keyform", "DER", "-inkey", public_der, "-sigfile", signature],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    attributes = {
        "url": f"{REPOSITORY}/releases/download/{tag}/{package.name}",
        "length": str(length),
        "type": "application/octet-stream",
        "sparkle:edSignature": base64.b64encode(signature.read_bytes()).decode("ascii"),
    }
    if os_name:
        attributes["sparkle:os"] = os_name
        attributes["sparkle:installerArguments"] = "/SILENT /SP- /UPDATED"
    if delta_from:
        attributes["sparkle:deltaFrom"] = delta_from
    fields = " ".join(f"{name}={quoteattr(value)}" for name, value in attributes.items())
    return f"<enclosure {fields} />"


def generate(tag, version, dist, notes_html, key, public_key=PUBLIC_KEY):
    """用标签 tag、工作区版本 version、HTML 说明和私钥 key 为 dist 生成更新清单。

    public_key 是随应用分发的 Base64 公钥文件。读取、签名、验签或写入失败时清除两份清单并抛出原异常。
    """
    packages = {
        "macos": [(f"TabTile-{version}-macos-universal.dmg", None)],
        "windows": [
            (f"TabTile-{version}-windows-{arch}-setup.exe", f"windows-{arch}")
            for arch in ("x64", "arm64")
        ],
    }
    feeds = {platform: dist / f"appcast-{platform}.xml" for platform in packages}
    try:
        html = notes_html.read_text(encoding="utf-8")
        if not html.strip():
            raise ValueError("发布说明转换结果为空")
        # 拆成相邻的 CDATA 段，让读取端还原 HTML 中的结束标记。
        description = html.replace("]]>", "]]]]><![CDATA[>")
        raw = base64.b64decode(public_key.read_bytes().strip(), validate=True)
        if len(raw) != 32:
            raise ValueError("Ed25519 公钥必须为 32 字节")
        published = formatdate(usegmt=True)
        number = escape(version)
        # 临时签名和清单放在发布目录之外，全部通过后再移动到上传目录。
        with tempfile.TemporaryDirectory(dir=dist.parent) as directory:
            work = Path(directory)
            public_der = work / "public.der"
            public_der.write_bytes(ED25519_HEADER + raw)
            signature = work / "package.sig"
            for platform, files in packages.items():
                downloads = "\n      ".join(
                    enclosure(dist / name, tag, os_name, key, public_der, signature)
                    for name, os_name in files
                )
                minimum = ""
                if platform == "macos":
                    minimum = "\n      <sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>"
                    prefix = f"TabTile-{version}-macos-from-"
                    deltas = [
                        enclosure(package, tag, None, key, public_der, signature,
                                  delta_from=package.stem[len(prefix):])
                        for package in sorted(dist.glob(f"{prefix}?*.delta"))
                    ]
                    if deltas:
                        downloads += "\n      <sparkle:deltas>\n        "
                        downloads += "\n        ".join(deltas)
                        downloads += "\n      </sparkle:deltas>"
                xml = f"""<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <title>TabTile</title>
    <link>{REPOSITORY}/releases</link>
    <description>TabTile updates</description>
    <item>
      <title>TabTile {number}</title>
      <pubDate>{published}</pubDate>
      <sparkle:version>{number}</sparkle:version>
      <sparkle:shortVersionString>{number}</sparkle:shortVersionString>{minimum}
      <description><![CDATA[{description}]]></description>
      {downloads}
    </item>
  </channel>
</rss>
"""
                (work / feeds[platform].name).write_text(xml, encoding="utf-8")
            for feed in feeds.values():
                (work / feed.name).replace(feed)
    except BaseException:
        # 重跑失败时也不能把上一次或只写完一半的清单留给发布步骤。
        for feed in feeds.values():
            feed.unlink(missing_ok=True)
        raise


def main():
    """从命令行读取发布参数，只接受私钥文件路径，失败时以非零状态退出。"""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--dist", type=Path, required=True)
    parser.add_argument("--notes-html", type=Path, required=True)
    parser.add_argument("--key", type=Path, required=True)
    try:
        generate(**vars(parser.parse_args()))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"生成更新清单失败：{error}\n")


if __name__ == "__main__":
    main()
