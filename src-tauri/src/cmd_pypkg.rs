//! 包管理：桌面端共享 Python 依赖目录的可视化入口
//!
//! 目录由 `tools::python_runner` 在启动时注入（应用私有数据目录下的 `pyenv`），
//! 和智能体 `run_python` 用的是同一份，因此界面上装/卸的包，做题时立刻生效。
//!
//! 这里只做「看 / 装 / 卸」：
//! - 看：扫 `*.dist-info` 元数据，不启动 Python；
//! - 装：转给 `runtime::install`，复用「已装就跳过」的规则；
//! - 卸：按 wheel 的 `RECORD` 删文件，不靠猜模块目录名。
//!
//! 安卓是进程内嵌运行时、依赖随 APK 打包，没有这个目录，对应命令直接返回
//! 「不可用」，界面也不会出现入口。

use crate::error::{AppError, Result};
use serde::Serialize;
#[cfg(not(target_os = "android"))]
use std::io::Read;
#[cfg(not(target_os = "android"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "android"))]
use std::process::{Command, Stdio};
#[cfg(not(target_os = "android"))]
use std::time::{Duration, Instant};

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Serialize)]
pub(crate) struct PyPackage {
    name: String,
    version: String,
}

#[cfg_attr(target_os = "android", allow(dead_code))]
#[derive(Serialize)]
pub(crate) struct PyEnvView {
    /// 依赖目录绝对路径（界面上给用户看，方便自己排查）
    path: String,
    /// 占用字节数，不含 pip 缓存
    total_bytes: u64,
    packages: Vec<PyPackage>,
}

/// 列出共享依赖目录里的包；安卓返回 `null`（界面据此不显示入口）
#[tauri::command]
pub(crate) fn python_env() -> Result<Option<PyEnvView>> {
    #[cfg(target_os = "android")]
    {
        Ok(None)
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(Some(scan(crate::tools::python_runner::env_dir()?)))
    }
}

/// 安装包：和智能体调用的是同一个入口，已装过的直接复用
#[tauri::command]
pub(crate) fn install_python_packages(packages: Vec<String>) -> Result<String> {
    #[cfg(target_os = "android")]
    {
        let _ = packages;
        Err(AppError::Platform("包管理仅桌面端可用".into()))
    }
    #[cfg(not(target_os = "android"))]
    {
        let packages: Vec<String> = packages
            .into_iter()
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect();
        if packages.is_empty() {
            return Err(AppError::Api("请填写要安装的包名".into()));
        }
        crate::runtime::install(&packages)
    }
}

/// 卸载一个包：按 `RECORD` 逐个删文件，再把 `dist-info` 目录删掉
///
/// 不按「包名同名目录」删：scikit-learn 的模块目录叫 `sklearn`，
/// 猜名字会把别的包连坐。
#[tauri::command]
pub(crate) fn uninstall_python_package(name: String) -> Result<()> {
    #[cfg(target_os = "android")]
    {
        let _ = name;
        Err(AppError::Platform("包管理仅桌面端可用".into()))
    }
    #[cfg(not(target_os = "android"))]
    {
        let dir = crate::tools::python_runner::env_dir()?;
        let wanted = crate::tools::python_runner::normalize(name.trim());
        let dist = find_dist_info(dir, &wanted)
            .ok_or_else(|| AppError::Api(format!("共享依赖目录里没有 {name}")))?;
        remove_by_record(dir, &dist)?;
        std::fs::remove_dir_all(&dist)
            .map_err(|e| AppError::Io(format!("删除 {} 失败: {e}", dist.display())))?;
        Ok(())
    }
}

/// 一次终端命令的结果
#[derive(Serialize)]
pub(crate) struct ShellOutput {
    stdout: String,
    stderr: String,
    code: i32,
}

/// 单条命令的上限：pip 装大包会跑到分钟级，但卡死必须能回来
#[cfg(not(target_os = "android"))]
const SHELL_TIMEOUT: Duration = Duration::from_secs(600);

/// 回给界面的单段输出上限，防止 pip 的详细日志把 IPC 撑爆
#[cfg(not(target_os = "android"))]
const SHELL_OUTPUT_LIMIT: usize = 60_000;

/// 在共享依赖环境里执行一条命令
///
/// 等价于「激活虚拟环境后开一个终端」：`python` 指向随包解释器，
/// `PYTHONPATH` 指向共享依赖目录，`VIRTUAL_ENV` 也设上。
/// `pip` 单独改写：随包运行时里只有 pip 包，没有 `Scripts\pip.exe`，
/// 不经过 `python -m pip` 的话在 PATH 里根本找不到。
#[tauri::command]
pub(crate) async fn run_python_env_command(command: String) -> Result<ShellOutput> {
    #[cfg(target_os = "android")]
    {
        let _ = command;
        Err(AppError::Platform("终端仅桌面端可用".into()))
    }
    #[cfg(not(target_os = "android"))]
    {
        let command = command.trim().to_string();
        if command.is_empty() {
            return Err(AppError::Api("命令为空".into()));
        }
        tauri::async_runtime::spawn_blocking(move || run_shell(&command))
            .await
            .map_err(|e| AppError::Platform(format!("终端任务失败: {e}")))?
    }
}

/// 按空白切参数，支持单双引号包裹（`pip install "pkg==1.0"`）
#[cfg(not(target_os = "android"))]
fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in input.chars() {
        match quote {
            Some(mark) if ch == mark => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

#[cfg(not(target_os = "android"))]
fn clip(text: String) -> String {
    if text.len() <= SHELL_OUTPUT_LIMIT {
        return text;
    }
    let mut end = SHELL_OUTPUT_LIMIT;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…（输出过长，已截断）", &text[..end])
}

#[cfg(not(target_os = "android"))]
fn run_shell(command: &str) -> Result<ShellOutput> {
    let python = crate::tools::python_runner::python_exe()?;
    let env = crate::tools::python_runner::env_dir()?;
    std::fs::create_dir_all(env)
        .map_err(|e| AppError::Io(format!("创建共享依赖目录失败: {e}")))?;
    let root = python
        .parent()
        .ok_or_else(|| AppError::Io("Python 路径没有父目录".into()))?
        .to_path_buf();

    let mut parts = command.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();

    let mut cmd = match head {
        "pip" | "pip3" => {
            let mut cmd = Command::new(&python);
            cmd.arg("-m").arg("pip").args(split_args(rest));
            cmd
        }
        "python" | "python3" => {
            let mut cmd = Command::new(&python);
            cmd.args(split_args(rest));
            cmd
        }
        // 其余交给 cmd.exe：`dir`、`pip list | findstr` 这类管道也能用
        _ => {
            let mut cmd = Command::new("cmd");
            cmd.arg("/C").arg(command);
            cmd
        }
    };

    let mut paths = vec![root];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(paths)
        .map_err(|e| AppError::Platform(format!("拼接 PATH 失败: {e}")))?;

    let mut child = cmd
        .env("PATH", path)
        // embeddable 发行版忽略 PYTHONPATH：真正的挂载点是启动时写进
        // site-packages 的 qingqian-env.pth；这里再把变量给出去，
        // 方便用户脚本/子进程自己判断当前环境
        .env("QINGQIAN_PYENV", env)
        .env("VIRTUAL_ENV", env)
        // 用户直接 `pip install` 时默认落点就是共享目录，不会写进随包运行时
        .env("PIP_TARGET", env)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PIP_CACHE_DIR", env.join(".pip-cache"))
        .current_dir(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::Io(format!("启动命令失败: {e}")))?;

    // 管道必须边跑边读：pip 的进度输出超过管道缓冲后，子进程会卡在写端
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = out_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = err_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + SHELL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(AppError::Api("命令超过 10 分钟，已终止".into()));
                }
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::Io(format!("等待命令失败: {e}")));
            }
        }
    };

    let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).to_string();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).to_string();
    Ok(ShellOutput {
        stdout: clip(stdout),
        stderr: clip(stderr),
        code: status.code().unwrap_or(-1),
    })
}

/// 扫目录：每个 `*.dist-info` 是一个已安装发行版
#[cfg(not(target_os = "android"))]
fn scan(dir: &Path) -> PyEnvView {
    let mut packages = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().to_string();
            let Some(stem) = file_name.strip_suffix(".dist-info") else {
                continue;
            };
            let Some((fallback_name, fallback_version)) = stem.rsplit_once('-') else {
                continue;
            };
            let metadata = read_metadata(&entry.path());
            packages.push(PyPackage {
                name: metadata.0.unwrap_or_else(|| fallback_name.to_string()),
                version: metadata.1.unwrap_or_else(|| fallback_version.to_string()),
            });
        }
    }
    packages.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    PyEnvView {
        path: dir.display().to_string(),
        total_bytes: dir_size(dir),
        packages,
    }
}

/// 读 `METADATA` 里的 `Name:` / `Version:`，缺失时由调用方回落到目录名
#[cfg(not(target_os = "android"))]
fn read_metadata(dist_info: &Path) -> (Option<String>, Option<String>) {
    let Ok(text) = std::fs::read_to_string(dist_info.join("METADATA")) else {
        return (None, None);
    };
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        if name.is_none() {
            if let Some(value) = line.strip_prefix("Name: ") {
                name = Some(value.trim().to_string());
            }
        }
        if version.is_none() {
            if let Some(value) = line.strip_prefix("Version: ") {
                version = Some(value.trim().to_string());
            }
        }
        if name.is_some() && version.is_some() {
            break;
        }
    }
    (name, version)
}

/// 目录占用：只统计依赖本身，pip 缓存单独放 `.pip-cache`，不重复计入
#[cfg(not(target_os = "android"))]
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()) == Some(".pip-cache") {
            continue;
        }
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => total += dir_size(&path),
            Ok(meta) => total += meta.len(),
            Err(_) => {}
        }
    }
    total
}

/// 找到名字匹配的 `dist-info` 目录
#[cfg(not(target_os = "android"))]
fn find_dist_info(dir: &Path, wanted: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().to_string();
        let Some(stem) = file_name.strip_suffix(".dist-info") else {
            continue;
        };
        let Some((name, _)) = stem.rsplit_once('-') else {
            continue;
        };
        if crate::tools::python_runner::normalize(name) == wanted {
            return Some(entry.path());
        }
    }
    None
}

/// RECORD 第一列是相对依赖目录的路径；第二列是哈希，含逗号时会被引号包住
#[cfg(not(target_os = "android"))]
fn record_path(line: &str) -> Option<String> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return None;
    }
    if let Some(rest) = line.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }
    line.split(',').next().map(str::to_string)
}

/// 按 `RECORD` 删除这个包写过的所有文件
///
/// 越界防护：`RECORD` 来自安装产物，但不能假设它一定干净；
/// 出现 `..` 或盘符的条目直接跳过，绝不删依赖目录之外的东西。
#[cfg(not(target_os = "android"))]
fn remove_by_record(dir: &Path, dist_info: &Path) -> Result<()> {
    let record = dist_info.join("RECORD");
    let text = std::fs::read_to_string(&record)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", record.display())))?;
    for line in text.lines() {
        let Some(relative) = record_path(line) else {
            continue;
        };
        if relative.contains("..") || relative.contains(':') || relative.starts_with(['/', '\\']) {
            continue;
        }
        let target = dir.join(&relative);
        match std::fs::remove_file(&target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(AppError::Io(format!(
                    "删除 {} 失败: {e}",
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "qingqian-pypkg-{tag}-{}-{}",
            crate::store::now_unix(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        dir
    }

    #[test]
    fn scans_dist_info_metadata() {
        let dir = temp_dir("scan");
        let info = dir.join("scikit_learn-1.5.0.dist-info");
        std::fs::create_dir_all(&info).expect("建 dist-info");
        std::fs::write(info.join("METADATA"), "Metadata-Version: 2.1\nName: scikit-learn\nVersion: 1.5.0\n")
            .expect("写 METADATA");

        let view = scan(&dir);
        assert_eq!(view.packages.len(), 1);
        assert_eq!(view.packages[0].name, "scikit-learn");
        assert_eq!(view.packages[0].version, "1.5.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_path_takes_first_field_and_respects_quotes() {
        assert_eq!(record_path("scipy/__init__.py,sha256=abc,12"), Some("scipy/__init__.py".into()));
        assert_eq!(record_path("\"pkg/a,b.py\",sha256=abc,1"), Some("pkg/a,b.py".into()));
        assert_eq!(record_path(""), None);
    }

    /// 卸载只删 RECORD 里登记的文件，且拒绝越界路径
    #[test]
    fn uninstall_removes_recorded_files_only() {
        let dir = temp_dir("uninstall");
        let info = dir.join("demo-1.0.dist-info");
        std::fs::create_dir_all(&info).expect("建 dist-info");
        std::fs::create_dir_all(dir.join("demo")).expect("建包目录");
        std::fs::write(dir.join("demo").join("__init__.py"), "x").expect("写包文件");
        std::fs::write(dir.join("keep.txt"), "keep").expect("写保留文件");
        std::fs::write(
            info.join("RECORD"),
            "demo/__init__.py,sha256=abc,1\n../escape.txt,sha256=abc,1\n",
        )
        .expect("写 RECORD");

        remove_by_record(&dir, &info).expect("按 RECORD 删除");
        assert!(!dir.join("demo").join("__init__.py").exists(), "登记的文件应被删除");
        assert!(dir.join("keep.txt").exists(), "未登记的文件不能动");
        // 越界条目（../escape.txt）必须被跳过：父目录里没有凭空出现的文件
        assert!(!dir.parent().unwrap().join("escape.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
