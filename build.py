import glob
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.abspath(__file__))
BUNDLE_DIR = os.path.join(ROOT, "src-tauri", "target", "release", "bundle", "nsis")
COMMAND = "npx tauri build"


def find_installer():
    exes = glob.glob(os.path.join(BUNDLE_DIR, "*.exe"))
    if not exes:
        return None
    return max(exes, key=os.path.getmtime)


def ensure_deps():
    if os.path.isdir(os.path.join(ROOT, "node_modules")):
        return
    print("[build] node_modules 不存在，先安装 npm 依赖")
    code = subprocess.run(
        ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", "npm install"],
        cwd=ROOT,
    ).returncode
    if code != 0:
        print(f"[build] npm install 失败，退出码 {code}")
        sys.exit(code)


def main():
    ensure_deps()
    print(f"[build] {COMMAND}")
    code = subprocess.run(
        ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", COMMAND],
        cwd=ROOT,
    ).returncode
    if code != 0:
        print(f"[build] 失败，退出码 {code}")
        sys.exit(code)

    installer = find_installer()
    if installer is None:
        print("[build] 未找到安装包")
        sys.exit(1)
    print(f"[build] 安装包: {installer}")
    print(f"[build] 大小: {os.path.getsize(installer) / 1024 / 1024:.1f} MB")


if __name__ == "__main__":
    main()
