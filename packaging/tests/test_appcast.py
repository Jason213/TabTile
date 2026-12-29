"""使用临时 Ed25519 密钥和三个不同的安装包核对发布清单。"""

import base64
from email.utils import parsedate_to_datetime
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import appcast


SPARKLE = "{http://www.andymatuschak.org/xml-namespaces/sparkle}"
MAC = "TabTile-1.2.3-macos-universal.dmg"
X64 = "TabTile-1.2.3-windows-x64-setup.exe"
ARM64 = "TabTile-1.2.3-windows-arm64-setup.exe"


class AppcastTests(unittest.TestCase):
    """清单生成的成功和失败路径均与正式发布文件隔离。"""

    def setUp(self):
        """生成一次性密钥，保留独立导出的公钥供交叉验签。"""
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        for name in (MAC, X64, ARM64):
            (self.dist / name).write_bytes(b"\x00\xff" + name.encode())
        self.notes = self.root / "notes.html"
        self.notes.write_text("<p>Updates &amp; 更新</p>", encoding="utf-8")
        self.key = self.root / "key.pem"
        self.der = self.root / "public.der"
        self.public = self.root / "update-public-key.txt"
        subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", self.key], check=True)
        subprocess.run(
            ["openssl", "pkey", "-in", self.key, "-pubout", "-outform", "DER", "-out", self.der],
            check=True,
        )
        self.public.write_bytes(base64.b64encode(self.der.read_bytes()[-32:]) + b"\n")

    def generate(self, tag="v1.2.3-rc.2"):
        """以给定发布标签和不含候选后缀的工作区版本生成清单。"""
        appcast.generate(tag, "1.2.3", self.dist, self.notes, self.key, self.public)

    def test_feeds_have_one_item_with_expected_enclosures(self):
        """候选版的下载链接保留标签，安装包文件名和版本元素只使用三段版本。"""
        self.generate()
        for platform, packages in (
            ("macos", [(MAC, None)]),
            ("windows", [(X64, "windows-x64"), (ARM64, "windows-arm64")]),
        ):
            feed = self.dist / f"appcast-{platform}.xml"
            root = ET.parse(feed).getroot()
            self.assertEqual((root.tag, root.get("version")), ("rss", "2.0"))
            [item] = root.findall("channel/item")
            self.assertEqual(item.findtext("title"), "TabTile 1.2.3")
            self.assertIsNotNone(parsedate_to_datetime(item.findtext("pubDate")).tzinfo)
            for name in ("version", "shortVersionString"):
                self.assertEqual(item.findtext(SPARKLE + name), "1.2.3")
            self.assertEqual(item.findtext("description"), self.notes.read_text(encoding="utf-8"))
            self.assertEqual(
                item.findtext(SPARKLE + "minimumSystemVersion"),
                "14.0" if platform == "macos" else None,
            )
            enclosures = item.findall("enclosure")
            self.assertEqual(len(enclosures), len(packages))
            for enclosure, (filename, os_name) in zip(enclosures, packages):
                self.assertEqual(
                    enclosure.get("url"),
                    f"https://github.com/Jason213/TabTile/releases/download/v1.2.3-rc.2/{filename}",
                )
                self.assertEqual(enclosure.get("length"), str((self.dist / filename).stat().st_size))
                self.assertEqual(enclosure.get("type"), "application/octet-stream")
                self.assertEqual(enclosure.get(SPARKLE + "os"), os_name)
                self.assertEqual(
                    enclosure.get(SPARKLE + "installerArguments"),
                    "/SILENT /SP- /UPDATED" if os_name else None,
                )
                signature = base64.b64decode(enclosure.attrib[SPARKLE + "edSignature"], validate=True)
                self.assertEqual(len(signature), 64)

    def test_signature_verifies_with_public_key(self):
        """从正式版清单读回每个签名，按其网址选取安装包，用独立导出的公钥验证。"""
        self.generate("v1.2.3")
        signature = self.root / "check.sig"
        verified = []
        for platform in ("macos", "windows"):
            feed = ET.parse(self.dist / f"appcast-{platform}.xml")
            for enclosure in feed.findall("channel/item/enclosure"):
                url = enclosure.attrib["url"]
                self.assertIn("/download/v1.2.3/", url)
                filename = url.rsplit("/", 1)[1]
                signature.write_bytes(base64.b64decode(enclosure.attrib[SPARKLE + "edSignature"]))
                subprocess.run(
                    ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-keyform", "DER",
                     "-inkey", self.der, "-sigfile", signature, "-in", self.dist / filename],
                    check=True, stdout=subprocess.DEVNULL,
                )
                verified.append(filename)
        self.assertCountEqual(verified, [MAC, X64, ARM64])

    def test_wrong_key_fails_without_feeds(self):
        """私钥与指定公钥不匹配时不能沿用上次的清单或留下临时签名。"""
        before = set(self.root.iterdir())
        self.generate()
        subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", self.key], check=True)
        with self.assertRaises(subprocess.CalledProcessError):
            self.generate()
        self.assertCountEqual((p.name for p in self.dist.iterdir()), [MAC, X64, ARM64])
        self.assertEqual(set(self.root.iterdir()), before)

    def test_missing_package_fails_without_feeds(self):
        """即使只是缺最后一个 Windows 安装包，也不应发布 macOS 清单。"""
        (self.dist / ARM64).unlink()
        with self.assertRaises(FileNotFoundError):
            self.generate()
        self.assertCountEqual((p.name for p in self.dist.iterdir()), [MAC, X64])

    def test_notes_with_cdata_end_stay_intact(self):
        """多处 CDATA 结束标记在两端解析后都还原为原始 HTML。"""
        html = "<p>one ]]> two</p>\n<pre>]]> 三 &amp; 四</pre>"
        self.notes.write_text(html, encoding="utf-8")
        self.generate()
        for platform in ("macos", "windows"):
            xml = (self.dist / f"appcast-{platform}.xml").read_text(encoding="utf-8")
            self.assertIn("<![CDATA[", xml)
            self.assertEqual(ET.fromstring(xml).findtext("channel/item/description"), html)

    def test_empty_notes_fail_without_feeds(self):
        """空白的转换结果不能进入清单。"""
        self.notes.write_text(" \n", encoding="utf-8")
        with self.assertRaises(ValueError):
            self.generate()
        self.assertCountEqual((p.name for p in self.dist.iterdir()), [MAC, X64, ARM64])
