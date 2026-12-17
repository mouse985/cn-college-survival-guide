//! 工具箱的运行环境：谁在调用，能用什么。

use std::path::PathBuf;

pub struct ToolHost<'a> {
    pub app: Option<&'a tauri::AppHandle>,
    pub client: Option<&'a crate::api::client::ChaoxingClient>,
    pub task_dir: Option<PathBuf>,
}

impl<'a> ToolHost<'a> {
    pub fn bare() -> Self {
        Self {
            app: None,
            client: None,
            task_dir: None,
        }
    }

    pub fn work_dir(&self) -> crate::error::Result<&PathBuf> {
        self.task_dir.as_ref().ok_or_else(|| {
            crate::error::AppError::Platform("当前调用方没有提供工作区".into())
        })
    }
}
