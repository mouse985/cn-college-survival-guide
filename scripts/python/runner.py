"""桌面 CPython runner：被 Rust 以子进程方式调用。

用法：
    python.exe runner.py request.json

请求 JSON 至少包含 code / stdin / out_dir / result_path。结果写到 result_path，
Rust 侧读取后按统一回执解析。异常也写入结果文件，避免父进程只能看到退出码。
"""

from __future__ import annotations

import json
import os
import sys
import traceback


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: runner.py <request.json>", file=sys.stderr)
        return 2

    request_path = sys.argv[1]
    # utf-8-sig 兼容带 BOM 的请求文件（Windows 工具链很容易写出 BOM）
    with open(request_path, "r", encoding="utf-8-sig") as file:
        request = json.load(file)

    # runner 与 harness 同目录；把目录和 site-packages 放进搜索路径，
    # 不依赖 embeddable Python 的 ._pth 细节。
    root = os.path.dirname(os.path.abspath(__file__))
    site_packages = os.path.join(root, "Lib", "site-packages")
    for path in (site_packages, root):
        if path not in sys.path:
            sys.path.insert(0, path)

    # 本题用 install_packages 装的库：优先级高于全局 site-packages，
    # 不同题目的依赖因此互不干扰。
    pylibs = os.path.join(request.get("out_dir", "."), ".pylibs")
    if os.path.isdir(pylibs) and pylibs not in sys.path:
        sys.path.insert(0, pylibs)

    result_path = request.get("result_path") or os.path.join(
        request.get("out_dir", "."), "py-result.json"
    )
    try:
        from harness import run

        result = run(request)
    except BaseException:
        result = {
            "ok": False,
            "timed_out": False,
            "truncated": False,
            "stdout": "",
            "stderr": "",
            "error": traceback.format_exc(),
            "elapsed_ms": 0,
            "figures": [],
        }

    with open(result_path, "w", encoding="utf-8") as file:
        json.dump(result, file, ensure_ascii=False)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
