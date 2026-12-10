//! 端内 Python 运行时
//!
//! 两端形态不同，对外契约一致：
//! - 桌面：随包 CPython 子进程（`tools::python_runner`）
//! - 安卓：Chaquopy 的 CPython 3.13 在 `:agent` 进程内执行，经 JNI 调 Kotlin
//!
//! 业务侧只调 `run`，不判断平台。

use crate::error::Result;
use serde_json::Value;
use std::path::Path;

#[cfg(target_os = "android")]
pub(crate) mod android;
#[cfg(not(target_os = "android"))]
mod desktop;

/// 安装第三方库。只有桌面端支持：安卓是进程内嵌运行时，预置库之外的包装不了。
///
/// 桌面端装进应用私有目录下的共享依赖目录，所有题目复用；已装过的直接跳过。
#[cfg(not(target_os = "android"))]
pub fn install(packages: &[String]) -> Result<String> {
    desktop::install(packages)
}

/// 当前进程所在平台。不读环境变量，只认编译目标。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Android,
    Desktop,
}

pub fn current() -> Platform {
    if cfg!(target_os = "android") {
        Platform::Android
    } else {
        Platform::Desktop
    }
}

pub fn is_android() -> bool {
    cfg!(target_os = "android")
}

/// 执行一段 Python；返回运行时的 JSON 回执文本，交给 `to_outcome` 解析
pub fn run(args: &Value, task_dir: &Path) -> Result<String> {
    // 题目目录护栏：只允许落在 `<...>/q-<id>`，模型无法把脚本写到别处
    if !crate::tools::is_question_dir(task_dir) {
        return Err(crate::error::AppError::Api(format!(
            "run_python 的题目目录非法: {}",
            task_dir.display()
        )));
    }
    persist_source(args, task_dir)?;
    #[cfg(target_os = "android")]
    {
        android::run(args, task_dir)
    }
    #[cfg(not(target_os = "android"))]
    {
        desktop::run(args, task_dir)
    }
}

/// 按 `file_name` 把源码落到题目目录
///
/// 工具声明里承诺了「源码落盘的文件名」，两个运行时之前都只执行不保存：
/// 模型于是以为 `greedy.py` 存在，`code_shot`/正文引用它时全是 No such file。
/// 文件名走 `safe_file_name`，挡住 `../` 越界。
fn persist_source(args: &Value, task_dir: &Path) -> Result<()> {
    let Some(raw) = args
        .get("file_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    else {
        return Ok(());
    };
    let name = crate::tools::safe_file_name(raw)?;
    let code = args.get("code").and_then(Value::as_str).unwrap_or("");
    std::fs::write(task_dir.join(&name), code)
        .map_err(|e| crate::error::AppError::Io(format!("写入源码 {name} 失败: {e}")))?;
    Ok(())
}
