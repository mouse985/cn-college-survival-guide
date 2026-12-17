//! 科研助手智能体（第三大智能体，与答题/面试助手完全隔离）
//!
//! 隔离约束：本模块树内禁止 `use crate::agent` / `crate::agent_next` /
//! `crate::control` / `crate::interview_agent`；配置、命令、状态全部独立。
//! 平台能力只经 [`crate::secret`]（本地凭证加密）与 [`crate::toolkit`]（公共工具）。
//!
//! 能力来源：xueshu 实验目录（阶段 0~5）的 Rust 重写——多源检索、融合去重、
//! 引文生成、筛选留痕、知识库检索（knowledge）、LLM 工具循环。

pub mod agent;
pub mod protocol;
pub mod cite;
pub mod fsops;
pub mod config;
pub mod merge;
pub mod mod_store;
pub mod open_api;
pub mod paper;
pub mod screen;
pub mod session;
pub mod sources;
pub mod uploads;
pub mod webview;

/// Tauri 命令与前端事件
pub mod cmd;

/// 项目沙箱：审批模式（对齐工作台权限选择器的三级）
/// 0 手动审批（联网/写文件逐次询问） / 1 自动审批（仅高风险动作询问） / 2 完全访问
pub const PERM_MANUAL: u8 = 0;
pub const PERM_AUTO: u8 = 1;
pub const PERM_FULL: u8 = 2;

/// 工具审批中心：agent 循环发起审批 → 前端弹卡 → `research_approve` 命令回填。
/// 会话停止时按拒绝清理全部待审批，避免循环挂在无人应答的通道上。
pub struct ApprovalHub {
    inner: std::sync::Mutex<std::collections::HashMap<String, (String, tokio::sync::oneshot::Sender<bool>)>>,
}

impl ApprovalHub {
    pub fn new() -> Self {
        Self { inner: std::sync::Mutex::new(std::collections::HashMap::new()) }
    }

    /// 登记一次待审批；同 id 覆盖旧通道（旧通道 drop 后 agent 端收到取消）
    pub fn register(&self, id: &str, session: &str, tx: tokio::sync::oneshot::Sender<bool>) {
        self.inner.lock().unwrap().insert(id.to_string(), (session.to_string(), tx));
    }

    /// 用户/系统回填；返回 false = 该 id 已不存在（超时或会话已结束）
    pub fn resolve(&self, id: &str, allow: bool) -> bool {
        if let Some((_, tx)) = self.inner.lock().unwrap().remove(id) {
            tx.send(allow).is_ok()
        } else {
            false
        }
    }

    /// 会话停止/结束：清掉该会话全部待审批（按拒绝处理）
    pub fn cancel_session(&self, session: &str) {
        let mut guard = self.inner.lock().unwrap();
        let dead: Vec<String> = guard
            .iter()
            .filter(|(_, (sid, _))| sid == session)
            .map(|(id, _)| id.clone())
            .collect();
        for id in dead {
            if let Some((_, tx)) = guard.remove(&id) {
                let _ = tx.send(false);
            }
        }
    }
}

#[derive(Clone)]
pub struct AttachSnapshot {
    pub round: u32,
    pub streaming: String,
    pub pending_approvals: Vec<(String, String, String)>,
}

#[derive(Default)]
struct LiveSession {
    round: u32,
    streaming: String,
    pending_approvals: Vec<(String, String, String)>,
    subscribers: Vec<tauri::ipc::Channel<crate::research::agent::ResearchEvent>>,
}

#[derive(Default)]
pub struct SessionHub {
    inner: std::sync::Mutex<std::collections::HashMap<String, LiveSession>>,
}

impl SessionHub {
    pub fn new() -> Self {
        Self { inner: std::sync::Mutex::new(std::collections::HashMap::new()) }
    }

    pub fn open(&self, session_id: &str, channel: tauri::ipc::Channel<crate::research::agent::ResearchEvent>) {
        let mut guard = self.inner.lock().unwrap();
        guard.insert(
            session_id.to_string(),
            LiveSession {
                round: 0,
                streaming: String::new(),
                pending_approvals: Vec::new(),
                subscribers: vec![channel],
            },
        );
    }

    pub fn subscribe(
        &self,
        session_id: &str,
        channel: tauri::ipc::Channel<crate::research::agent::ResearchEvent>,
    ) -> Option<AttachSnapshot> {
        let mut guard = self.inner.lock().unwrap();
        let live = guard.get_mut(session_id)?;
        let snapshot = AttachSnapshot {
            round: live.round,
            streaming: live.streaming.clone(),
            pending_approvals: live.pending_approvals.clone(),
        };
        live.subscribers.push(channel);
        Some(snapshot)
    }

    pub fn publish(&self, session_id: &str, event: crate::research::agent::ResearchEvent) {
        use crate::research::agent::ResearchEvent;
        let mut guard = self.inner.lock().unwrap();
        let Some(live) = guard.get_mut(session_id) else {
            return;
        };
        match &event {
            ResearchEvent::Round { round } => {
                live.round = *round;
                live.streaming.clear();
            }
            ResearchEvent::Token { text } => live.streaming.push_str(text),
            ResearchEvent::Note { .. } => live.streaming.clear(),
            ResearchEvent::Approval { id, name, brief } => {
                live.pending_approvals.push((id.clone(), name.clone(), brief.clone()));
            }
            ResearchEvent::Done { .. } | ResearchEvent::Error { .. } => {
                live.streaming.clear();
                live.pending_approvals.clear();
            }
            _ => {}
        }
        live.subscribers.retain(|channel| channel.send(event.clone()).is_ok());
    }

    pub fn clear_approval(&self, id: &str) {
        let mut guard = self.inner.lock().unwrap();
        for live in guard.values_mut() {
            live.pending_approvals.retain(|(approval_id, _, _)| approval_id != id);
        }
    }

    pub fn clear_session_approvals(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap();
        if let Some(live) = guard.get_mut(session_id) {
            live.pending_approvals.clear();
        }
    }

    pub fn close(&self, session_id: &str) {
        self.inner.lock().unwrap().remove(session_id);
    }
}

#[derive(Clone)]
pub struct ResearchChannel {
    hub: std::sync::Arc<SessionHub>,
    session_id: String,
}

impl ResearchChannel {
    pub fn new(hub: std::sync::Arc<SessionHub>, session_id: String) -> Self {
        Self { hub, session_id }
    }

    pub fn send(&self, event: crate::research::agent::ResearchEvent) -> tauri::Result<()> {
        self.hub.publish(&self.session_id, event);
        Ok(())
    }

    pub fn clear_approval(&self, id: &str) {
        self.hub.clear_approval(id);
    }
}

/// 进程内运行态：会话停止标记 + 项目沙箱（审批模式 / 待审批通道）
pub struct Runtime {
    /// session_id → 停止标记。`research_stop` 置位，循环每轮检查
    pub stops: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// 沙箱审批模式（全局偏好，跨会话保持）
    pub mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// 待审批的工具调用通道
    pub approvals: std::sync::Arc<ApprovalHub>,
    pub hub: std::sync::Arc<SessionHub>,
}

impl Runtime {
    pub fn new() -> Self {
        Self {
            stops: std::sync::Mutex::new(std::collections::HashMap::new()),
            mode: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(PERM_FULL)),
            approvals: std::sync::Arc::new(ApprovalHub::new()),
            hub: std::sync::Arc::new(SessionHub::new()),
        }
    }

    pub fn set_mode(&self, m: u8) {
        self.mode.store(m, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn mode(&self) -> u8 {
        self.mode.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 注册一个可停止的会话；已存在（正在跑）时返回 None，由调用方拒绝并发
    pub fn try_register(
        &self,
        id: &str,
    ) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        let mut guard = self.stops.lock().unwrap();
        if guard.contains_key(id) {
            return None;
        }
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        guard.insert(id.to_string(), flag.clone());
        Some(flag)
    }

    pub fn stop(&self, id: &str) {
        if let Some(flag) = self.stops.lock().unwrap().get(id) {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.stops.lock().unwrap().contains_key(id)
    }

    pub fn unregister(&self, id: &str) {
        self.stops.lock().unwrap().remove(id);
    }
}
