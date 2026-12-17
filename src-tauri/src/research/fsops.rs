//! 会话工程文件夹的文件操作：文件树 / 编辑器 / 资源管理器定位的后端。
//!
//! 全部命令的路径都限定在 `project_data/<会话 id>/` 内：
//! - 会话 id 走 `session::validate_id`（字母数字与 `_` `-`）；
//! - rel 路径拒绝 `..` 组件与绝对路径，杜绝越界读写；
//! - 目录树按 is_dir 懒加载，本场景无符号链接，不做跟进。

use crate::error::{AppError, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// rel 路径 → 工程文件夹内的绝对路径；空 rel 表示工程根
pub fn resolve(root: &Path, session_id: &str, rel: &str) -> Result<PathBuf> {
    crate::research::session::validate_id(session_id)?;
    let rel = rel.trim().replace('\\', "/");
    let base = root.join(session_id);
    if rel.is_empty() {
        return Ok(base);
    }
    if rel.starts_with('/') {
        return Err(AppError::Api("路径必须是工程文件夹内的相对路径".into()));
    }
    for part in rel.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(AppError::Api("路径不允许包含 ..（越出工程文件夹）".into()));
        }
        if part.contains(':') {
            return Err(AppError::Api("路径不允许包含盘符".into()));
        }
    }
    let path = base.join(&rel);
    // 最终保险：解析出的路径必须仍在工程文件夹内
    if !path.starts_with(&base) {
        return Err(AppError::Api("路径越出工程文件夹".into()));
    }
    Ok(path)
}

fn mtime_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 文件树节点（前端懒加载渲染）
#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub bytes: u64,
    pub modified: u64,
}

/// 列目录；rel 为空列工程根。目录在前，按名排序。
pub fn list_dir(root: &Path, session_id: &str, rel: &str) -> Result<Vec<Entry>> {
    let dir = resolve(root, session_id, rel)?;
    if !dir.exists() {
        return Err(AppError::Store(format!("目录不存在：{rel}")));
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", dir.display())))?
        .flatten()
    {
        let path = entry.path();
        let is_dir = path.is_dir();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if rel.is_empty() && name == ".knowledge" {
            continue;
        }
        let meta = entry.metadata().ok();
        out.push(Entry {
            name,
            is_dir,
            bytes: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            modified: meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0),
        });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// 读文本文件；超过 1MB 拒绝（大文件不是编辑场景）
pub fn read_file(root: &Path, session_id: &str, rel: &str) -> Result<Value> {
    let path = resolve(root, session_id, rel)?;
    let meta = std::fs::metadata(&path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
    if meta.is_dir() {
        return Err(AppError::Api("目标不是文件".into()));
    }
    if meta.len() > 1024 * 1024 {
        return Err(AppError::Api(format!("文件超过 1MB（{} 字节），不支持在编辑器打开", meta.len())));
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
    Ok(json!({
        "content": content,
        "bytes": meta.len(),
        "modified": mtime_secs(&path),
    }))
}

/// 写文本文件（编辑器保存）；父目录不存在时自动创建
pub fn write_file(root: &Path, session_id: &str, rel: &str, content: &str) -> Result<Value> {
    let path = resolve(root, session_id, rel)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", parent.display())))?;
    }
    std::fs::write(&path, content)
        .map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", path.display())))?;
    Ok(json!({ "ok": true, "bytes": content.len(), "modified": mtime_secs(&path) }))
}

/// 重命名（new_name 只能是纯文件名，不能带路径）
pub fn rename_file(root: &Path, session_id: &str, rel: &str, new_name: &str) -> Result<()> {
    let name = new_name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return Err(AppError::Api("新名称只能是纯文件名".into()));
    }
    let path = resolve(root, session_id, rel)?;
    if !path.exists() {
        return Err(AppError::Store(format!("目标不存在：{rel}")));
    }
    let to = path.parent().unwrap().join(name);
    std::fs::rename(&path, &to).map_err(|e| AppError::Io(format!("重命名失败: {e}")))
}

/// 删除文件或目录（目录整棵树；前端调用前已向用户确认）
pub fn delete_file(root: &Path, session_id: &str, rel: &str) -> Result<()> {
    let path = resolve(root, session_id, rel)?;
    let base = root.join(session_id);
    if path == base {
        return Err(AppError::Api("不能删除工程根目录".into()));
    }
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        std::fs::remove_dir_all(&path).map_err(|e| AppError::Io(format!("删除目录失败: {e}")))
    } else {
        std::fs::remove_file(&path).map_err(|e| AppError::Io(format!("删除文件失败: {e}")))
    }
}

/// 在系统资源管理器中定位该文件/目录（Windows：explorer /select）
pub fn reveal(root: &Path, session_id: &str, rel: &str) -> Result<()> {
    let path = resolve(root, session_id, rel)?;
    if !path.exists() {
        return Err(AppError::Store(format!("目标不存在：{rel}")));
    }
    std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .map_err(|e| AppError::Io(format!("打开资源管理器失败: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qq_fsops_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn resolve_rejects_escape() {
        let root = tmp("r");
        std::fs::create_dir_all(root.join("s1")).unwrap();
        assert!(resolve(&root, "s1", "../other/x").is_err());
        assert!(resolve(&root, "s1", "a/../../b").is_err());
        assert!(resolve(&root, "s1", "/etc/passwd").is_err());
        assert!(resolve(&root, "s1", "C:/windows").is_err());
        assert!(resolve(&root, "../s1", "x").is_err());
        assert_eq!(resolve(&root, "s1", ".key/design.md").unwrap(), root.join("s1").join(".key/design.md"));
        assert_eq!(resolve(&root, "s1", "").unwrap(), root.join("s1"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn list_read_write_roundtrip() {
        let root = tmp("w");
        std::fs::create_dir_all(root.join("s1/.key")).unwrap();
        write_file(&root, "s1", ".key/design.md", "# v1").unwrap();
        let v = read_file(&root, "s1", ".key/design.md").unwrap();
        assert_eq!(v["content"], "# v1");
        let entries = list_dir(&root, "s1", "").unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].name, ".key");
        rename_file(&root, "s1", ".key/design.md", "design2.md").unwrap();
        assert!(read_file(&root, "s1", ".key/design.md").is_err());
        delete_file(&root, "s1", ".key").unwrap();
        assert!(list_dir(&root, "s1", ".key").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
