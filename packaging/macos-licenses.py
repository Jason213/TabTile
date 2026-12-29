"""按两个产品目标的 Cargo 产物筛选并呈现 cargo-about 的许可扫描结果。"""

import json
import os
from pathlib import Path
import sys

from third_party_licenses import render


def main(work, output, targets):
    """从暂存目录读 Cargo 与 cargo-about 的 JSON，附上随包框架的完整许可。

    work 为暂存目录，output 为清单路径，targets 为已构建的目标三元组。
    实际依赖缺少许可文本时退出，以免打出不完整的安装包。
    """
    compiled = set()
    for target in targets:
        product_output = (Path("target") / target / "release").resolve()
        with (work / f"{target}.jsonl").open(encoding="utf-8") as artifacts:
            for line in artifacts:
                artifact = json.loads(line)
                if artifact["reason"] != "compiler-artifact":
                    continue
                package = artifact["package_id"]
                if not package.startswith("path+") and any(
                    product_output in Path(file).parents and Path(file).suffix == ".rlib"
                    for file in artifact["filenames"]
                ):
                    compiled.add(package)

    bundled = [("Sparkle 2.11.1", Path(os.environ["SPARKLE_DIR"]) / "LICENSE")]
    render(work, output, compiled, "macOS", bundled)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3:])
