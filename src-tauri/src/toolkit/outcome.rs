//! 统一回执：一切工具只回文本 + 产物文件，各助手自己再转成自家结构。

use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub text: String,
    pub artifacts: Vec<PathBuf>,
}

impl Outcome {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            artifacts: Vec::new(),
        }
    }

    pub fn with_artifact(mut self, path: PathBuf) -> Self {
        self.artifacts.push(path);
        self
    }
}
