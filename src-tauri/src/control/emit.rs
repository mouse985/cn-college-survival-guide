//! 进度出口实现
//!
//! 设计见 `docs/主控智能体-设计.md` 第 7.5 节：
//! - 桌面端：`:core` 与主进程同进程，直接发 Tauri 事件；
//! - 安卓端：`:core` 是独立进程，不引入 IPC，由共享状态 + 主进程轮询转发
//!   （本阶段先落桌面事件，安卓侧保持无操作，接入共享状态时只替换实现）；
//! - 自检：内存收集器，便于断言推送节奏与内容。

use std::sync::Mutex;

use super::monitor::{ProgressEmitter, ProgressPayload};

/// 桌面端：Tauri 事件
#[cfg(desktop)]
pub struct TauriEmitter {
    app: tauri::AppHandle,
}

#[cfg(desktop)]
impl TauriEmitter {
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

#[cfg(desktop)]
impl ProgressEmitter for TauriEmitter {
    fn emit(&self, payload: ProgressPayload) {
        use tauri::Emitter;
        if let Err(error) = self.app.emit("control://progress", payload) {
            crate::diag::log("control", &format!("进度推送失败：{error}"));
        }
    }
}

/// 内存收集器：自检与回放用
#[derive(Default)]
pub struct MemoryEmitter {
    items: Mutex<Vec<ProgressPayload>>,
}

impl MemoryEmitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取出已收集的进度（清空）
    pub fn take(&self) -> Vec<ProgressPayload> {
        let mut guard = self.items.lock().unwrap_or_else(|err| err.into_inner());
        std::mem::take(&mut *guard)
    }
}

impl ProgressEmitter for MemoryEmitter {
    fn emit(&self, payload: ProgressPayload) {
        let mut guard = self.items.lock().unwrap_or_else(|err| err.into_inner());
        guard.push(payload);
    }
}
