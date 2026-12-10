"""青签智能体的统一 Python 执行外壳。

Android 由 `:py` 起真实 CPython 子进程调用，桌面由 runner.py 调用，两端共用这一份文件，
保证 stdout、异常、图表收集的语义完全一致。

约定：
- 请求是 dict：code / entry / stdin / out_dir / max_output。
- 返回是 dict：ok / stdout / stderr / error / elapsed_ms / figures。
- entry 是本轮写到 out_dir 的真实 .py 文件；有它时按磁盘文件执行，
  traceback 里显示学生看到的文件名。
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
import time
import traceback

MAX_OUTPUT_DEFAULT = 256 * 1024
MAX_FIGURES = 6
MAX_FIGURE_BYTES = 4 * 1024 * 1024


class _FlatExtensionFinder:
    """让平铺在 nativeLibraryDir 的 C 扩展能按包路径导入。

    Android 只允许从 nativeLibraryDir 加载二进制，所以 numpy/pandas/matplotlib
    的 .so 不能留在 site-packages 里，而是全部平铺到 nativeLibraryDir。
    但 `import numpy._core._multiarray_umath` 默认只在 `numpy/_core/` 目录里
    找 `<name><EXT_SUFFIX>`，找不到。

    这里不自己造 loader（实测会被 CPython 判成「同一模块加载两次」），
    而是等标准 import 机制走到某个已知需要平铺的模块时，
    把 nativeLibraryDir 追加到它的父包 `__path__`，再返回 None 交给
    PathFinder 按常规方式加载：sys.modules、多阶段初始化都按标准流程处理。
    """

    def __init__(self, root: str, modules: set[str]) -> None:
        self.root = root
        self.modules = modules

    def find_spec(self, fullname, path=None, target=None):
        if fullname not in self.modules:
            return None
        parent_name, _, _ = fullname.rpartition(".")
        if not parent_name:
            return None  # 顶层模块：nativeLibraryDir 已在 sys.path 里
        parent = sys.modules.get(parent_name)
        parent_path = getattr(parent, "__path__", None) if parent is not None else None
        if parent_path is None:
            return None
        if self.root not in parent_path:
            try:
                parent_path.append(self.root)
            except AttributeError:
                # 命名空间包的 __path__ 不是 list，不接管
                return None
        return None


def _install_flat_extension_finder() -> None:
    root = os.environ.get("QINGQIAN_NATIVE_LIB_DIR", "")
    if not root or not os.path.isdir(root):
        return
    here = os.path.dirname(os.path.abspath(__file__))
    map_path = os.path.join(here, "extmap.json")
    if not os.path.isfile(map_path):
        return
    with open(map_path, encoding="utf-8") as handle:
        modules = set(json.load(handle))
    for finder in sys.meta_path:
        if isinstance(finder, _FlatExtensionFinder):
            return
    sys.meta_path.insert(0, _FlatExtensionFinder(root, modules))


class _Capped(io.TextIOBase):
    """有上限的文本缓冲：print 依赖 write 返回完整长度。"""

    def __init__(self, limit: int) -> None:
        self._limit = max(1024, int(limit))
        self._parts: list[str] = []
        self._kept = 0
        self.dropped = 0

    @property
    def encoding(self) -> str:  # 某些库会读这个属性
        return "utf-8"

    @property
    def errors(self) -> str:
        return "replace"

    def write(self, value: object) -> int:
        text = value if isinstance(value, str) else str(value)
        room = self._limit - self._kept
        if room <= 0:
            self.dropped += len(text)
            return len(text)
        chunk = text[:room]
        if len(chunk) < len(text):
            self.dropped += len(text) - len(chunk)
        self._kept += len(chunk)
        self._parts.append(chunk)
        return len(text)

    def flush(self) -> None:
        return None

    def isatty(self) -> bool:
        return False

    def getvalue(self) -> str:
        return "".join(self._parts)


def _setup_matplotlib(out_dir: str) -> None:
    """必须在 import pyplot 之前设置 Agg/配置目录。"""
    os.environ.setdefault("MPLCONFIGDIR", os.path.join(out_dir, ".mpl"))
    try:
        os.makedirs(os.environ["MPLCONFIGDIR"], exist_ok=True)
    except OSError:
        pass
    try:
        import matplotlib

        matplotlib.use("Agg", force=True)
    except Exception:
        # 没有 matplotlib 时不影响普通脚本；图表阶段会自然返回空列表
        return
    try:
        import matplotlib.font_manager as font_manager
        import matplotlib.pyplot as plt

        font_dir = os.environ.get("QINGQIAN_FONT_DIR", "")
        if font_dir and os.path.isdir(font_dir):
            for name in sorted(os.listdir(font_dir)):
                if name.lower().endswith((".ttf", ".otf", ".ttc")):
                    try:
                        font_manager.fontManager.addfont(os.path.join(font_dir, name))
                    except Exception:
                        pass
        plt.rcParams["font.sans-serif"] = [
            "Noto Sans CJK SC",
            "Noto Sans SC",
            "DejaVu Sans",
        ]
        plt.rcParams["axes.unicode_minus"] = False
    except Exception:
        pass


def _png_size(path: str) -> tuple[int, int]:
    """只读 PNG 的 IHDR，不引入 Pillow。"""
    try:
        with open(path, "rb") as file:
            head = file.read(24)
        if len(head) < 24 or head[:8] != b"\x89PNG\r\n\x1a\n":
            return (0, 0)
        return (
            int.from_bytes(head[16:20], "big"),
            int.from_bytes(head[20:24], "big"),
        )
    except OSError:
        return (0, 0)


def _figure_record(path: str) -> dict:
    size = 0
    try:
        size = os.path.getsize(path)
    except OSError:
        pass
    width, height = _png_size(path)
    return {
        "file": path,
        "bytes": size,
        "width": width,
        "height": height,
    }


def _save_open_figures(out_dir: str, saved_ids: set[int]) -> list[str]:
    """把代码里没显式保存的 figure 逐张落盘，返回新增文件。

    用户自己 savefig 过的 figure 不重复保存：数据分析代码经常 savefig 一张图，
    再让 harness 存一次会得到两张内容相同、尺寸略异的图，插进 Word 会重复。
    """
    plt = sys.modules.get("matplotlib.pyplot")
    if plt is None:
        return []
    saved: list[str] = []
    try:
        for number in list(plt.get_fignums()):
            figure = plt.figure(number)
            if id(figure) in saved_ids:
                plt.close(figure)
                continue
            path = os.path.join(out_dir, f"fig-{number}.png")
            figure.savefig(path, dpi=160, bbox_inches="tight")
            saved.append(path)
            plt.close(figure)
    except Exception:
        # 图表保存失败不应吞掉已经产生的 stdout/异常信息
        pass
    return saved


def _collect_figures(out_dir: str, extra: list[str], started_at: float) -> list[dict]:
    """收集本轮产生的图片。

    `out_dir` 是题目的工作目录，题目附件（含 .png/.jpg）就躺在里面，
    所以不能把目录下所有图片都当运行结果：只认本轮新写出的文件，
    否则附件图会被当成分析图插进 Word。
    """
    paths: list[str] = []
    seen = set()

    def add(path: str) -> None:
        normalized = os.path.normpath(path)
        if normalized in seen:
            return
        if not os.path.isfile(normalized):
            return
        try:
            if os.path.getmtime(normalized) < started_at - 1.0:
                return
        except OSError:
            return
        seen.add(normalized)
        paths.append(normalized)

    for path in extra:
        add(path)
    try:
        for name in sorted(os.listdir(out_dir)):
            if not name.lower().endswith(".png"):
                continue
            # `img-*.png` 是 code_shot / render_html_png 的成品截图，
            # 不属于脚本画出来的图表：混进 figures 会让模型把同一张截图再插一遍。
            if name.startswith("img-"):
                continue
            add(os.path.join(out_dir, name))
    except OSError:
        pass

    figures: list[dict] = []
    for path in paths[:MAX_FIGURES]:
        record = _figure_record(path)
        if record["bytes"] > MAX_FIGURE_BYTES:
            continue
        figures.append(record)
    return figures


class _SandboxViolation(RuntimeError):
    """用户代码触发了沙箱禁用的系统调用。"""


def _install_process_sandbox() -> None:
    """禁止用户代码启动子进程（D3 决策：桌面端对齐安卓沙箱）。

    audit hook 是 CPython 官方的运行时拦截点：subprocess.Popen、os.system、
    os.popen、os.exec*、os.spawn*、os.fork、os.startfile 在解释器实现里
    都会强制触发对应 audit 事件——importlib 动态导入、getattr 绕路、
    subprocess 内部改写都拦得住，AST 静态扫描做不到这一点。
    触发即抛异常，本题代码以错误收场，错误文案直接告诉模型该怎么换路子。

    hook 一旦安装不可卸载：harness 自身与 matplotlib/numpy 都不起子进程，
    桌面 runner.py 与安卓 :py 的外层调用发生在本进程之外，不受影响。
    """
    blocked = {
        "subprocess.Popen",
        "os.system",
        "os.popen",
        "os.exec",
        "os.spawn",
        "os.fork",
        "os.forkpty",
        "os.posix_spawn",
        "os.startfile",
    }

    def _deny(event: str, args) -> None:
        if event in blocked:
            raise _SandboxViolation(
                f"执行环境禁止启动子进程（触发 {event}）。"
                "请直接在脚本内完成计算，把结果 print 到标准输出或保存为文件。"
            )

    sys.addaudithook(_deny)


def run(request: dict) -> dict:
    """执行一次请求；异常也作为结果返回，不向调用方抛。"""
    started = time.monotonic()
    started_wall = time.time()
    code = str(request.get("code") or "")
    entry = str(request.get("entry") or "")
    stdin = str(request.get("stdin") or "")
    out_dir = str(request.get("out_dir") or ".")
    max_output = int(request.get("max_output") or MAX_OUTPUT_DEFAULT)
    max_output = max(1024, min(max_output, 4 * 1024 * 1024))

    try:
        os.makedirs(out_dir, exist_ok=True)
    except OSError as exc:
        return {
            "ok": False,
            "timed_out": False,
            "truncated": False,
            "stdout": "",
            "stderr": "",
            "error": f"创建输出目录失败: {exc}",
            "elapsed_ms": int((time.monotonic() - started) * 1000),
            "figures": [],
        }

    # 必须在任何第三方 import 之前：numpy/pandas 的扩展全靠这条规则找到
    _install_flat_extension_finder()
    _setup_matplotlib(out_dir)

    # 记录用户自己 savefig 过的 figure，避免 harness 再存一遍造成重复图
    plt = sys.modules.get("matplotlib.pyplot")
    saved_ids: set[int] = set()
    original_savefig = None
    if plt is not None:
        try:
            from matplotlib.figure import Figure

            original_savefig = Figure.savefig

            def _tracking_savefig(self, *args, **kwargs):
                saved_ids.add(id(self))
                return original_savefig(self, *args, **kwargs)

            Figure.savefig = _tracking_savefig
        except Exception:
            original_savefig = None

    old_cwd = os.getcwd()
    old_stdin = sys.stdin
    out = _Capped(max_output)
    err = _Capped(max_output)
    ok = True
    error = ""
    saved_figures: list[str] = []

    try:
        os.chdir(out_dir)
        # 与 `python 工作目录/main.py` 一致：exec 不会自动把 cwd 放进 sys.path，
        # 不补这一条，项目里的同目录 import 会 ModuleNotFoundError。
        if out_dir not in sys.path:
            sys.path.insert(0, out_dir)
        sys.stdin = io.StringIO(stdin)
        # 有 entry 就执行磁盘上的真实文件：traceback 里显示的是学生看到的文件名，
        # 而不是 `<qingqian>` 这种内部标记。没有 entry 才退回旧的字符串执行。
        filename = "<qingqian>"
        if entry:
            src_path = entry if os.path.isabs(entry) else os.path.join(out_dir, entry)
            with open(src_path, encoding="utf-8") as handle:
                code = handle.read()
            filename = os.path.basename(src_path)
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            # 沙箱在编译用户代码前就位：entry 文件里 import 的本地模块
            # 同样在 exec 期间运行，audit hook 按事件拦截，与代码来源无关。
            _install_process_sandbox()
            exec(compile(code, filename, "exec"), {"__name__": "__main__"})
    except BaseException:
        ok = False
        error = traceback.format_exc()
        if len(error) > max_output:
            error = error[-max_output:]
    finally:
        sys.stdin = old_stdin
        try:
            os.chdir(old_cwd)
        except OSError:
            pass
        if original_savefig is not None:
            try:
                from matplotlib.figure import Figure

                Figure.savefig = original_savefig
            except Exception:
                pass
        saved_figures = _save_open_figures(out_dir, saved_ids)

    figures = _collect_figures(out_dir, saved_figures, started_wall)
    return {
        "ok": ok,
        "timed_out": False,
        "truncated": bool(out.dropped or err.dropped),
        "stdout": out.getvalue(),
        "stderr": err.getvalue(),
        "error": error,
        "elapsed_ms": int((time.monotonic() - started) * 1000),
        "figures": figures,
    }


def run_json(request_json: str) -> str:
    """Worker 入口：收 JSON 字符串，回 JSON 字符串。"""
    try:
        request = json.loads(request_json)
    except Exception as exc:
        return json.dumps(
            {
                "ok": False,
                "timed_out": False,
                "truncated": False,
                "stdout": "",
                "stderr": "",
                "error": f"请求不是合法 JSON: {exc}",
                "elapsed_ms": 0,
                "figures": [],
            },
            ensure_ascii=False,
        )
    return json.dumps(run(request), ensure_ascii=False)


if __name__ == "__main__":
    # Android 的 :py 直接以子进程方式调用本文件：
    #   python harness.py <request.json>
    # 结果（含 stdout/stderr/figures）作为一个 JSON 打到标准输出，
    # Kotlin 侧解析后写回执。桌面端仍走 runner.py，两条路复用同一个 run()。
    import sys as _sys

    with open(_sys.argv[1], encoding="utf-8") as _handle:
        _request = json.load(_handle)
    _sys.stdout.write(json.dumps(run(_request), ensure_ascii=False))
