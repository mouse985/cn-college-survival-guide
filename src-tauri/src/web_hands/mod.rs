//! 网页“手”：抓资源、点页面、等条件成立。
//!
//! 眼睛是 `site_generic` / `site_detect` / `platform::page_eval`；这里把
//! 「拿材料、动页面」收成四个原语，主控与未来的智能体共用同一套实现。
//! 桌面走 WebView2 注入；安卓没有注入能力，统一返回“不支持”，不做降级。

use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod grab;
pub mod probe;

/// 单个资源的大小上限
pub const SINGLE_LIMIT: u64 = 50 * 1024 * 1024;
/// 单题材料总量上限
pub const TOTAL_LIMIT: u64 = 200 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    Image,
    Document,
    Data,
    Video,
    Link,
}

impl ResourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "图片",
            Self::Document => "文档",
            Self::Data => "数据",
            Self::Video => "视频",
            Self::Link => "链接",
        }
    }

    /// 按扩展名判断资源类型；判断不了归为链接
    pub fn from_ext(ext: &str) -> Self {
        match ext.to_ascii_lowercase().as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" => Self::Image,
            "doc" | "docx" | "pdf" | "ppt" | "pptx" | "xls" | "xlsx" | "zip" | "txt" | "md" => {
                Self::Document
            }
            "csv" | "tsv" | "json" => Self::Data,
            "mp4" | "flv" | "m3u8" | "webm" | "avi" | "mov" => Self::Video,
            _ => Self::Link,
        }
    }

    pub fn from_url(url: &str) -> Self {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        let ext = path
            .rsplit_once('.')
            .map(|(_, ext)| ext)
            .unwrap_or_default();
        Self::from_ext(ext)
    }
}

#[derive(Clone, Debug)]
pub struct Resource {
    pub url: String,
    pub name: String,
    pub kind: ResourceKind,
}

#[derive(Clone, Debug, Default)]
pub struct ResourceDigest {
    pub title: String,
    pub resources: Vec<Resource>,
}

#[derive(Clone, Debug)]
pub struct Grabbed {
    pub path: PathBuf,
    pub name: String,
    pub kind: ResourceKind,
    pub bytes: u64,
}

/// 页面资源清单：图片、附件、视频、外链
#[cfg(not(target_os = "android"))]
pub fn probe(app: &tauri::AppHandle, label: &str) -> crate::error::Result<ResourceDigest> {
    let raw = crate::platform::page_eval(app, label, &probe::probe_js())?;
    probe::parse(&raw)
}

#[cfg(target_os = "android")]
pub fn probe(_app: &tauri::AppHandle, _label: &str) -> crate::error::Result<ResourceDigest> {
    Err(crate::error::AppError::Platform(
        "手机端没有页面注入能力，无法抓取网页资源".into(),
    ))
}

/// 执行一段页面动作脚本（点击 / 填写 / 滚动 / 翻页），返回页面回执
///
/// 只允许非提交类动作：交卷必须过人，任何模块都不许借这只手点提交按钮。
#[cfg(not(target_os = "android"))]
pub fn act(app: &tauri::AppHandle, label: &str, js: &str) -> crate::error::Result<String> {
    crate::platform::page_eval(app, label, js)
}

#[cfg(target_os = "android")]
pub fn act(_app: &tauri::AppHandle, _label: &str, _js: &str) -> crate::error::Result<String> {
    Err(crate::error::AppError::Platform(
        "手机端没有页面注入能力，无法执行页面动作".into(),
    ))
}

/// 条件等待：轮询页面直到条件成立或超时，替代固定 sleep
#[cfg(not(target_os = "android"))]
pub async fn wait_for(
    app: &tauri::AppHandle,
    label: &str,
    cond_js: &str,
    timeout: Duration,
) -> crate::error::Result<bool> {
    let started = std::time::Instant::now();
    let mut polls = 0u32;
    while started.elapsed() < timeout {
        polls += 1;
        let raw = crate::platform::page_eval(app, label, cond_js).unwrap_or_default();
        if raw.trim() == "true" {
            crate::diag::log(
                "hands",
                &format!("[hands] wait 就绪 轮询{polls}次 {}ms", started.elapsed().as_millis()),
            );
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    crate::diag::log(
        "hands",
        &format!("[hands] wait 超时 轮询{polls}次 {}ms", started.elapsed().as_millis()),
    );
    Ok(false)
}

#[cfg(target_os = "android")]
pub async fn wait_for(
    _app: &tauri::AppHandle,
    _label: &str,
    _cond_js: &str,
    _timeout: Duration,
) -> crate::error::Result<bool> {
    Err(crate::error::AppError::Platform(
        "手机端没有页面注入能力，无法等待页面条件".into(),
    ))
}

/// 文件名清洗：取 URL 末段，去掉查询串与非法字符
pub(crate) fn safe_file_name(url: &str, kind: ResourceKind) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let raw = path.rsplit('/').next().unwrap_or("resource");
    let cleaned: String = raw
        .chars()
        .map(|ch| match ch {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    if cleaned.is_empty() || !cleaned.contains('.') {
        let ext = match kind {
            ResourceKind::Image => "png",
            ResourceKind::Document => "bin",
            ResourceKind::Data => "csv",
            ResourceKind::Video => "mp4",
            ResourceKind::Link => "bin",
        };
        return format!("{}.{}", if cleaned.is_empty() { "resource" } else { &cleaned }, ext);
    }
    cleaned
}

/// 落盘并做大小上限校验；超限直接报错，不静默截断
pub(crate) fn write_limited(
    bytes: Vec<u8>,
    url: &str,
    kind: ResourceKind,
    dest_dir: &Path,
    total_used: &mut u64,
) -> crate::error::Result<Grabbed> {
    let len = bytes.len() as u64;
    if len > SINGLE_LIMIT {
        return Err(crate::error::AppError::Api(format!(
            "{} 超过单文件上限（{} 字节）：{url}",
            kind.label(),
            len
        )));
    }
    if *total_used + len > TOTAL_LIMIT {
        return Err(crate::error::AppError::Api(format!(
            "单题材料总量超过上限（{} 字节）：{url}",
            TOTAL_LIMIT
        )));
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| {
        crate::error::AppError::Io(format!("创建 {} 失败：{e}", dest_dir.display()))
    })?;
    let name = safe_file_name(url, kind);
    let path = dest_dir.join(&name);
    std::fs::write(&path, &bytes)
        .map_err(|e| crate::error::AppError::Io(format!("写入 {} 失败：{e}", path.display())))?;
    *total_used += len;
    crate::diag::log(
        "hands",
        &format!(
            "[hands] grab {}B {} {}",
            len,
            kind.label(),
            url.chars().take(100).collect::<String>()
        ),
    );
    Ok(Grabbed {
        path,
        name,
        kind,
        bytes: len,
    })
}
