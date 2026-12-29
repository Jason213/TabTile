"""汇总 Cargo 依赖和随产品分发的独立组件的许可文本。"""

from collections import defaultdict
import json
from pathlib import Path
from string import Template


def render(work, output, compiled, platform, bundled=()):
    """用 work 中的 cargo-about 报告为 compiled 包 ID 写出指定平台的清单。

    bundled 提供各独立组件的名称与版本、许可文件路径。清单写到 output，末尾保留 THIRD-PARTY-NOTICES.md 全文。
    需要分发的包缺少许可原文或声明文件缺失时退出。
    """
    notices_path = Path(__file__).resolve().parents[1] / "THIRD-PARTY-NOTICES.md"
    if not notices_path.is_file():
        raise SystemExit(f"缺少源码声明文件：{notices_path}")
    notices = notices_path.read_text(encoding="utf-8")
    sections = defaultdict(set)
    packages = {}
    for report in sorted(work.glob("*-licenses.json")):
        data = json.loads(report.read_text(encoding="utf-8"))
        for entry in data["crates"]:
            package = entry["package"]
            packages[package["id"]] = package
        for license in data["licenses"]:
            used_by = {
                entry["crate"]["id"] for entry in license["used_by"]
            } & compiled
            if used_by and license["text"].strip():
                sections[license["id"], license["text"]].update(used_by)

    covered = set().union(*sections.values())
    # cargo-about 0.9.3 会省略自定义 LicenseRef 原文，使用已解析 crate 随包提供的文本。
    slint_license = "LicenseRef-Slint-Royalty-free-2.0"
    for package_id in sorted(compiled - covered):
        package = packages.get(package_id)
        if package and slint_license in (package["license"] or "").split(" OR "):
            root = Path(package["manifest_path"]).parent
            text = (root / "LICENSES" / f"{slint_license}.md").read_text(encoding="utf-8")
            if text.strip():
                sections[slint_license, text].add(package_id)

    missing = compiled - set().union(*sections.values())
    if not compiled or missing:
        raise SystemExit(f"产品依赖缺少许可文本：{', '.join(sorted(missing))}")

    bundled_licenses = []
    for component, path in bundled:
        if not path.is_file() or not (source := path.read_text(encoding="utf-8")).strip():
            raise SystemExit(f"{component} 缺少许可原文：{path}")
        bundled_licenses.append(f"\n{'=' * 80}\n{component}\n\n{source}")

    template = Template(
        Path(__file__).with_name("third-party-license.txt.in").read_text(encoding="utf-8")
    )
    output.write_text(
        f"Third-party licenses ({platform})\n\n"
        + "\n".join(
            template.substitute(
                license=license_id,
                packages="\n".join(
                    sorted(f"{packages[p]['name']} {packages[p]['version']}" for p in users)
                ),
                text=text.rstrip(),
            )
            for (license_id, text), users in sorted(sections.items())
        )
        + "".join(bundled_licenses)
        + "\n" + "=" * 80 + "\nThird-party notices\n\n" + notices,
        encoding="utf-8",
    )
    by_license = defaultdict(set)
    for (license_id, _), users in sections.items():
        by_license[license_id].update(users)
    print(f"许可清单：{len(compiled)} 个第三方包")
    for license_id, users in sorted(by_license.items()):
        print(f"  {license_id}: {len(users)}")
