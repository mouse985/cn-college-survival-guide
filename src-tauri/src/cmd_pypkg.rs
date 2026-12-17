//! 包管理：桌面端共享 Python 依赖目录的可视化入口
//!
//! 目录由 `tools::python_runner` 在启动时注入（应用私有数据目录下的 `pyenv`）。
//!
//! - 看：扫 `*.dist-info` 元数据列出已装包，不启动 Python；
//!
//! 安卓是进程内嵌运行时、依赖随 APK 打包，没有这个目录，对应命令直接返回
//! 「不可用」，界面也不会出现入口。

use crate::error::Result;
use serde::Serialize;
#[cfg(not(target_os = "android"))]
use std::path::Path;
#[cfg(all(test, not(target_os = "android")))]
use std::path::PathBuf;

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
#[tauri::command(async)]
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
}
