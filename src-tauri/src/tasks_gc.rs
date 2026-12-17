//! 题目工程清理器
//!
//! 题目目录在 `<cache>/tools/<平台>/<账号>/<kind>/q-<qid>/`，只能按题目整棵删除：
//! 按文件类型扫会漏掉 `.tmp` / `.mpl` / `__pycache__`，删完还是一堆残渣。
//!
//! **只在用户点「清理题目工程」时调用**：作答期间目录里正躺着未提交的产物，
//! 自动扫描会删到正在写的题。这里不做阈值裁剪，也不在任务生命周期里挂钩子。

use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone, Copy)]
pub struct Report {
    pub removed: usize,
    pub freed_bytes: u64,
}

impl Report {
    pub fn summary(&self) -> String {
        format!(
            "清理 {} 个题目工程，释放 {:.1}MB",
            self.removed,
            self.freed_bytes as f64 / 1024.0 / 1024.0,
        )
    }
}

/// 当前占用的题目工程数量与字节数（设置页展示用）
pub fn measure(tools_root: &Path) -> (usize, u64) {
    let dirs = question_dirs(tools_root);
    let bytes = dirs.iter().map(|(_, bytes)| *bytes).sum();
    (dirs.len(), bytes)
}

/// 删除全部题目工程（用户点「清理题目工程」）
///
/// 所有智能体写过的工程根目录都在这里，按题目为单位整棵删除，
/// 不与业务产物（docx/png 单文件）混淆。
pub fn clear(tools_root: &Path) -> Report {
    let mut report = Report::default();
    for (path, bytes) in question_dirs(tools_root) {
        report.freed_bytes += remove_dir(&path, bytes);
        report.removed += 1;
    }
    // 工具邮箱在题目目录之外（`<kind>/.mailbox`），不算「题目工程」，
    // 但同样是可丢弃的中间文件：超时那次留下的 req 会一直堆在这里。
    for path in mailbox_dirs(tools_root) {
        let bytes = dir_size(&path);
        report.freed_bytes += remove_dir(&path, bytes);
    }
    report
}

/// 收集 `<tools_root>/<平台>/<账号>/<kind>/.mailbox`（`:core` 投递给 `:agent` 的请求/回执）
fn mailbox_dirs(tools_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for platform in subdirs(tools_root) {
        for account in subdirs(&platform) {
            for kind in subdirs(&account) {
                let path = kind.join(".mailbox");
                if path.is_dir() {
                    out.push(path);
                }
            }
        }
    }
    out
}

/// 收集 `<tools_root>/<平台>/<账号>/<kind>/q-<qid>`
///
/// 目录是「平台 → 账号 → 用途 → 题目」四层：账号再多也不会把别人的题目算进来，
/// 清理时按题目整棵删，不动账号目录本身。
fn question_dirs(tools_root: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    for platform in subdirs(tools_root) {
        for account in subdirs(&platform) {
            for kind in subdirs(&account) {
                for path in subdirs(&kind) {
                    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if !name.starts_with("q-") {
                        continue;
                    }
                    let bytes = dir_size(&path);
                    out.push((path, bytes));
                }
            }
        }
    }
    out
}

/// 列出目录下的一级子目录（读不到就当空）
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

/// 整棵删除；失败只统计，不中断调用方
fn remove_dir(path: &Path, bytes: u64) -> u64 {
    match std::fs::remove_dir_all(path) {
        Ok(()) => bytes,
        Err(_) => 0,
    }
}

/// 递归求和；读不到的子项按 0 计
fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total += dir_size(&entry.path());
        } else {
            total += meta.len();
        }
    }
    total
}
