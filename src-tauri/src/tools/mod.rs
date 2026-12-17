//! 智能体工具集
//!
//! 这里的模块都是「无平台依赖」的纯能力：输入内容、产出文件或结果，
//! 不碰学习通接口，也不依赖答题队列。后续的取题/提交流水线直接调用它们。
//!
//! 当前包含：
//! - [`document`]：Markdown → Word（宋体小四纯黑，硬性约束）
//! - [`code_shot`]：代码 + 运行输出 → 编辑器风格截图（固定版式，模型不写 HTML）
//! - [`image`]：前端 canvas 导出的 PNG 落盘（提交环节按路径取文件）
//! - `python_runner`：桌面端 CPython 子进程（Android 走 `:py` 的 Termux 运行时）

pub mod code_shot;
pub mod document;
pub mod image;
/// 桌面端 CPython 子进程执行器（Android 也改为真实 CPython，见 `:py`）
#[cfg(not(target_os = "android"))]
pub mod python_runner;

use crate::error::{AppError, Result};
use std::path::{Path, PathBuf};

/// 每道题一个工作区根目录：`<base>/q-<qid>`
///
/// 题目之间必须彻底隔离：附件、源码、产物都落在这里。旧实现让同一门课的
/// 所有题共用一个 `tools/agent`，上一题的 csv 会被下一题当成题目数据
/// （日志里那句「附件已存在，跳过下载」就是跨题命中的证据）。
///
/// 目录保留到下次重做该题；重做走 [`reset_question_dir`]，不会继承上一轮的痕迹。
pub fn question_dir(base: &Path, qid: &str) -> Result<PathBuf> {
    let dir = base.join(format!("q-{}", sanitize_component(qid)));
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Store(format!("创建题目工作区失败: {e}")))?;
    Ok(dir)
}

/// 重做一题：先清空它自己的工程目录，再重新建出来
///
/// 重做意味着「从零再答一遍」：上一轮生成的源码、图表、下载的附件如果留着，
/// 模型会把旧文件当成这一题的输入（典型症状是直接复用上一版的 `data.csv`），
/// 排查时也分不清哪些文件属于哪一轮。清理只针对这一题的 `q-<qid>`，
/// 同门课的其它题目不受影响。
pub fn reset_question_dir(base: &Path, qid: &str) -> Result<PathBuf> {
    let dir = question_dir(base, qid)?;
    // `question_dir` 会先建目录，这里按「目录里有没有东西」判断是不是重做
    let reused = std::fs::read_dir(&dir)
        .map(|mut entries| entries.next().is_some())
        .unwrap_or(false);
    if reused {
        crate::diag::log("agent", &format!("重做题目，清空旧工程：{}", dir.display()));
    }
    std::fs::remove_dir_all(&dir)
        .map_err(|e| AppError::Store(format!("清空题目工作区失败: {}: {e}", dir.display())))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Store(format!("创建题目工作区失败: {e}")))?;
    Ok(dir)
}

/// 只保留目录名安全字符：题目 ID 来自页面，不能让它拼出 `../`
fn sanitize_component(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim_matches('_').is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

/// 前端导出产物目录：`<cache>/exports/<kind>/`
///
/// 放缓存目录而不是 app_data：这些文件（导出的 docx/图片）都是「导出→用户取走」
/// 的中间物，放进缓存，系统管家的「清理缓存」能扫到并删掉。
///
/// 与账号无关：导出可以在任何账号下发生，甚至未登录时也会用到。
pub fn output_dir(_app: &tauri::AppHandle, kind: &str) -> Result<PathBuf> {
    crate::paths::exports_dir(kind)
}

/// 校验文件名只允许单独的目录内文件名，防止 `../` 或绝对路径逃出产物目录
pub fn safe_file_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AppError::Io("文件名不能为空".into()));
    }
    if trimmed.contains(['/', '\\', ':']) || trimmed.contains("..") || trimmed.starts_with('.') {
        return Err(AppError::Io(format!("非法文件名: {trimmed}")));
    }
    Ok(trimmed.to_string())
}

/// 校验产物目录内的相对路径，允许子目录（如 `data/poem.txt`）
///
/// 项目类作业的附件会按目录组织数据文件，只允许单层文件名会让模型
/// 无处安放 `data/poem.txt`（2026-11-30 真机：旧写文件工具直接报非法文件名，
/// 白烧一轮且把老师要求的目录结构压平）。
/// 每一段仍走 [`safe_file_name`]，因此 `..`、绝对路径、盘符、隐藏文件全部拒绝。
pub fn safe_relative_path(name: &str) -> Result<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(AppError::Io("文件名不能为空".into()));
    }
    let mut out = PathBuf::new();
    for part in trimmed.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            return Err(AppError::Io(format!("非法路径: {trimmed}")));
        }
        out.push(safe_file_name(part)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 重做同一题：旧的源码/产物必须被清掉，新目录仍然可用
    #[test]
    fn reset_question_dir_clears_previous_run() {
        let base = std::env::temp_dir().join("qingqian-question-reset");
        let _ = std::fs::remove_dir_all(&base);

        let dir = reset_question_dir(&base, "work-1").unwrap();
        std::fs::write(dir.join("analysis.py"), "print(1)").unwrap();
        std::fs::write(dir.join("fig-1.png"), b"png").unwrap();

        let again = reset_question_dir(&base, "work-1").unwrap();
        assert_eq!(dir, again);
        assert!(!again.join("analysis.py").exists());
        assert!(!again.join("fig-1.png").exists());
        assert!(again.is_dir());
    }

    /// 重做一题不能波及同门课的其它题目
    #[test]
    fn reset_question_dir_keeps_siblings() {
        let base = std::env::temp_dir().join("qingqian-question-siblings");
        let _ = std::fs::remove_dir_all(&base);

        let one = reset_question_dir(&base, "q-a").unwrap();
        let other = reset_question_dir(&base, "q-b").unwrap();
        std::fs::write(other.join("keep.csv"), "1,2").unwrap();

        reset_question_dir(&base, "q-a").unwrap();
        assert!(one.is_dir());
        assert!(other.join("keep.csv").exists());
    }
}
