//! 桌面端：随包 CPython 子进程
//!
//! 这里只做转发，真正的执行细节仍在 `tools::python_runner`：
//! 桌面端不需要嵌入 C API，子进程崩溃与超时都由父进程兜住。

use crate::error::Result;
use serde_json::Value;
use std::path::Path;

pub fn run(args: &Value, task_dir: &Path) -> Result<String> {
    crate::tools::python_runner::run(args, task_dir)
}

pub fn install(packages: &[String]) -> Result<String> {
    crate::tools::python_runner::install(packages)
}
