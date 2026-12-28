import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.abspath(__file__))
COMMAND = "npx tauri dev"


def clear_locks():
    """结束上一次运行留下的青签进程，避免 WebView2 与调试端口被旧实例占用。"""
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
        print("[run] 以下 qingqian 进程占用文件且当前权限无法结束：")
        for line in lines:
            print(f"  {line}")
        pids = ",".join(line.split()[0] for line in lines)
        print(f"[run] 请用管理员 PowerShell 执行：Stop-Process -Id {pids} -Force，然后重新运行 run.py")
    else:
        print("[run] 清理 qingqian 进程失败")
    sys.exit(1)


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
    clear_locks()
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
