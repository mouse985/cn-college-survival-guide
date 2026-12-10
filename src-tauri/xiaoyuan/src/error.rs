//! 模块统一错误：所有失败都带上下文，不做静默兜底。

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("json {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("图片 {path}: {source}")]
    Image {
        path: PathBuf,
        #[source]
        source: image::ImageError,
    },
    #[error("PDF 引擎: {0}")]
    Pdf(String),
    #[error("解析失败: {0}")]
    Parse(String),
    #[error("转换失败: {0}")]
    Convert(String),
    #[error("Word 自动化失败: {0}")]
    Word(String),
    #[error("缺少骨架数据: {0}")]
    MissingSkeleton(char),
    #[error("没有可匹配的笔画实例: {0}")]
    NoStrokeMatch(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn io(path: &std::path::Path, source: std::io::Error) -> Error {
    Error::Io { path: path.to_path_buf(), source }
}

pub fn json(path: &std::path::Path, source: serde_json::Error) -> Error {
    Error::Json { path: path.to_path_buf(), source }
}

pub fn image(path: &std::path::Path, source: image::ImageError) -> Error {
    Error::Image { path: path.to_path_buf(), source }
}
