import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.abspath(__file__))
COMMAND = "npx tauri dev"


def ensure_deps():
    if os.path.isdir(os.path.join(ROOT, "node_modules")):
        return
    print("[run] node_modules 不存在，先安装 npm 依赖")
    code = subprocess.run(
        ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", "npm install"],
        cwd=ROOT,
    ).returncode
    if code != 0:
        print(f"[run] npm install 失败，退出码 {code}")
        sys.exit(code)


def main():
    ensure_deps()
    print(f"[run] {COMMAND}")
    code = subprocess.run(
        ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", COMMAND],
        cwd=ROOT,
    ).returncode
    if code != 0:
        print(f"[run] 失败，退出码 {code}")
    sys.exit(code)


if __name__ == "__main__":
    main()
