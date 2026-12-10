"""一键编译并安装到模拟器/真机。

用法（在仓库根目录执行）：
    python scripts/android-build.py            # debug 包，装完自动启动
    python scripts/android-build.py --release  # release 包
    python scripts/android-build.py --build-only

设计原则：每一步失败都直接退出并打印真实错误，不做「装不上就换个方式」的降级。
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
APK_DEBUG = (
    ROOT
    / "src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk"
)
APK_RELEASE = (
    ROOT
    / "src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk"
)
PACKAGE = "com.qingqian.app"
ACTIVITY = f"{PACKAGE}/.MainActivity"


def adb_path() -> Path:
    """定位 adb：先看 ADB 环境变量，再查常见的 SDK 安装位置。"""
    env = os.environ.get("ADB")
    if env:
        path = Path(env)
        if not path.is_file():
            raise SystemExit(f"ADB 环境变量指向的文件不存在: {path}")
        return path

    candidates = [
        Path(r"D:\Android\Sdk\platform-tools\adb.exe"),
        Path(os.environ.get("LOCALAPPDATA", "")) / "Android/Sdk/platform-tools/adb.exe",
        Path(os.environ.get("ANDROID_HOME", "")) / "platform-tools/adb.exe",
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise SystemExit("找不到 adb：请设置 ADB 环境变量指向 adb.exe")


def run(args: list[str], *, cwd: Path | None = None, check: bool = True) -> subprocess.CompletedProcess:
    """跑一条命令并把输出实时透传到终端。

    Windows 上 `npx` 实际是 `npx.cmd`，subprocess 不会自己按 PATHEXT 补扩展名，
    所以先解析成绝对路径；找不到就直接报错。
    """
    exe = shutil.which(args[0])
    if exe is None:
        raise SystemExit(f"找不到命令: {args[0]}")
    print(f"$ {' '.join(args)}", flush=True)
    return subprocess.run([exe, *args[1:]], cwd=str(cwd) if cwd else None, check=check)


def capture(args: list[str]) -> str:
    result = subprocess.run(args, capture_output=True, text=True, encoding="utf-8", errors="replace")
    return (result.stdout or "") + (result.stderr or "")


def main() -> int:
    parser = argparse.ArgumentParser(description="编译青签 APK 并安装到设备")
    parser.add_argument("--release", action="store_true", help="打 release 包")
    parser.add_argument("--build-only", action="store_true", help="只编译，不安装")
    args = parser.parse_args()

    profile = "release" if args.release else "debug"
    build_cmd = [
        "npx",
        "tauri",
        "android",
        "build",
        "--apk",
        "--target",
        "aarch64",
    ]
    if not args.release:
        build_cmd.append("--debug")

    started = time.time()
    run(build_cmd, cwd=ROOT)

    apk = APK_RELEASE if args.release else APK_DEBUG
    if not apk.is_file():
        raise SystemExit(f"编译完成但找不到 APK: {apk}")
    size_mb = apk.stat().st_size / (1024 * 1024)
    print(f"\nAPK: {apk}\n体积: {size_mb:.1f} MB\n编译耗时: {time.time() - started:.1f}s")

    if args.build_only:
        return 0

    adb = adb_path()
    devices = capture([str(adb), "devices"]).strip().splitlines()[1:]
    online = [line.split("\t")[0] for line in devices if line.endswith("device")]
    if not online:
        raise SystemExit("没有已连接的设备：先启动模拟器或插上手机（adb devices 里要是 device）")
    print(f"设备: {', '.join(online)}")

    # 先停应用再覆盖安装：运行中的进程会占住 .so，部分机型上安装后会闪退
    run([str(adb), "shell", "am", "force-stop", PACKAGE])
    run([str(adb), "install", "-r", str(apk)])
    run([str(adb), "logcat", "-c"])
    run([str(adb), "shell", "am", "start", "-n", ACTIVITY])

    # 冷启动要等 Tauri 把 WebView 拉起来，太短会读到「进程还没起来」的假阴性
    time.sleep(6)
    pid = capture([str(adb), "shell", "pidof", PACKAGE]).strip()
    if not pid:
        print("\n启动失败：进程不存在，最近的崩溃如下", flush=True)
        print(capture([str(adb), "logcat", "-d", "-v", "brief"])[-4000:])
        return 1

    print(f"\n已启动: {PACKAGE} pid={pid}")
    fatal = capture(
        [str(adb), "logcat", "-d", "-v", "brief"]
    )
    hits = [
        line
        for line in fatal.splitlines()
        if "FATAL EXCEPTION" in line or "Fatal signal" in line or "AndroidRuntime" in line
    ]
    if hits:
        print("启动日志里有崩溃迹象：")
        print("\n".join(hits[:20]))
        return 1

    print("启动无崩溃。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
