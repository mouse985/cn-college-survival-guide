//! 诊断日志的事件码层。
//!
//! 日志文件位于应用外部目录，因此只输出「事件码 + 错误大类」，
//! 具体文案与含义由内部文档维护，不随包分发。

use crate::diag;
use crate::error::{AppError, TransientKind};

#[derive(Clone, Copy)]
pub enum Event {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    IdentityRotated,
    IdentityCorrupted,
    SecretUnavailable,
    IdentityUnavailable,
    AccessRejected,
    AccessCheckFailed,
    SessionKeyUnavailable,
    EntitlementCacheWriteFailed,
    EntitlementSyncFailed,
    RefreshTokenInvalid,
    RefreshFailed,
    EntitlementDenied,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    ParamsUnavailable,
}

impl Event {
    fn hint(self) -> &'static str {
        match self {
            Event::IdentityRotated => "profile: index rebuilt, restart if features look stale",
            Event::IdentityCorrupted => "profile: index mismatch, delete identity.json to regenerate",
            Event::SecretUnavailable => "keystore: warmup skipped, reset credentials if this repeats",
            Event::IdentityUnavailable => "profile: init deferred, restart to retry",
            Event::AccessRejected => "sync: credentials rejected upstream, clear auth.json and sign in again",
            Event::AccessCheckFailed => "sync: credentials probe deferred, retry later",
            Event::SessionKeyUnavailable => "sync: component bundle stale, drop the session cache and retry",
            Event::EntitlementCacheWriteFailed => "catalog: cache write deferred, retry later",
            Event::EntitlementSyncFailed => "catalog: bundle outdated, refresh from /downloads/components/catalog.pkg",
            Event::RefreshTokenInvalid => "sync: token rotation postponed, clear auth.json and sign in again",
            Event::RefreshFailed => "sync: token rotation retry scheduled",
            Event::EntitlementDenied => "catalog: item unavailable",
            Event::ParamsUnavailable => "content pack: refresh postponed",
        }
    }

    fn code(self) -> &'static str {
        match self {
            Event::SessionKeyUnavailable => "C-1024",
            Event::IdentityRotated => "C-1025",
            Event::IdentityCorrupted => "C-1026",
            Event::AccessRejected => "C-1027",
            Event::RefreshTokenInvalid => "C-1028",
            Event::EntitlementSyncFailed => "C-1030",
            Event::AccessCheckFailed => "C-1031",
            Event::SecretUnavailable => "C-1032",
            Event::IdentityUnavailable => "C-1033",
            Event::EntitlementCacheWriteFailed => "C-1034",
            Event::RefreshFailed => "C-1035",
            Event::EntitlementDenied => "C-1036",
            Event::ParamsUnavailable => "C-1037",
        }
    }
}

fn class_of(error: &AppError) -> &'static str {
    match error {
        AppError::Login(_) => "11",
        AppError::Auth(_) => "12",
        AppError::Store(_) => "13",
        AppError::Http(_) => "14",
        AppError::Transient(TransientKind::Connect, _) => "15",
        AppError::Transient(TransientKind::Timeout, _) => "16",
        AppError::Transient(TransientKind::Broken, _) => "17",
        AppError::Api(_) => "18",
        AppError::RateLimited { .. } => "19",
        AppError::Captcha(_) => "20",
        AppError::Session(_) => "21",
        AppError::LocationSync(_) => "22",
        AppError::Platform(_) => "23",
        // 本地终端（PTY）链路：独立大类，避免与网页登录（23）混在一张报表里
        AppError::LocalShell(_) => "30",
        AppError::Page(_) => "28",
        AppError::Overlay(_) => "24",
        AppError::Permission(_) => "25",
        AppError::Update(_) => "26",
        AppError::Io(_) => "27",
        // AppError::NetBlock(_) => "29", // 禁网工具停用，保留编号
        // 配置缺失（主动提示类）：归入接口类 18 的大类，调试日志保留原文
        AppError::Config { .. } => "18",
    }
}

pub fn emit(event: Event, error: Option<&AppError>) {
    let class = error.map(class_of).unwrap_or("00");
    let mut line = format!("{} ({}, k={})", event.hint(), event.code(), class);
    // 仅调试构建保留错误原文；release 包只输出事件码与大类
    #[cfg(debug_assertions)]
    if let Some(detail) = error {
        line.push_str(&format!(" | {detail}"));
    }
    diag::log("sync", &line);
}
