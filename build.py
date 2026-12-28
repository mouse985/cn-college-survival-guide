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


def clear_locks():
    script = (
        "$p = Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like 'qingqian*' -and $_.Threads.Count -gt 0 };"
        "if ($p) { $p | ForEach-Object { try { $_.Kill() } catch {} }; Start-Sleep -Milliseconds 800 };"
        "$left = Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.ProcessName -like 'qingqian*' -and $_.Threads.Count -gt 0 };"
        "if ($left) { $left | ForEach-Object { '{0} {1}' -f $_.Id, $_.ProcessName }; exit 1 }"
    )
    r = subprocess.run(
        ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script],
        capture_output=True,
        text=True,
    )
    if r.returncode == 0:
        return
    lines = [line.strip() for line in r.stdout.splitlines() if line.strip()]
    if lines:
        print("[build] 以下 qingqian 进程占用文件且当前权限无法结束：")
        for line in lines:
            print(f"  {line}")
        pids = ",".join(line.split()[0] for line in lines)
        print(f"[build] 请用管理员 PowerShell 执行：Stop-Process -Id {pids} -Force，然后重新运行 build.py")
    else:
        print("[build] 清理 qingqian 进程失败")
    sys.exit(1)


def main():
    clear_locks()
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
