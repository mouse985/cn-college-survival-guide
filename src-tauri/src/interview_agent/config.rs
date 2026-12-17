//! 面试双角色模型解析：统一从模型库按角色读取，不再维护独立配置文件。

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::ai_store::{AiStore, ResolvedModel, Role};
use crate::error::Result;

pub type AgentModelConfig = ResolvedModel;

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfigView {
    pub base_url: String,
    pub model: String,
    pub configured: bool,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IaConfigView {
    pub coordinator: AgentConfigView,
    pub answerer: AgentConfigView,
}

/// 哪个智能体：主控（意图分析/端点判断）/ 面试者（作答）
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AgentKind {
    Coordinator,
    Answerer,
}

impl AgentKind {
    fn role(self) -> Role {
        match self {
            Self::Coordinator => Role::InterviewCoordinator,
            Self::Answerer => Role::InterviewAnswerer,
        }
    }
}

/// 读某个智能体的完整模型配置；未接入时返回结构化 Config 错误
pub fn load_agent_config(_app: &AppHandle, kind: AgentKind) -> Result<AgentModelConfig> {
    AiStore::new().resolve_role(kind.role())
}

#[tauri::command]
pub fn ia_config_view(_app: AppHandle) -> Result<IaConfigView> {
    let view = AiStore::new().view()?;
    let one = |role: Role| {
        let status = view.role_status.get(&role);
        let effective = status.and_then(|s| s.effective.clone());
        let model = effective
            .as_ref()
            .and_then(|id| view.models.iter().find(|m| &m.id == id));
        AgentConfigView {
            base_url: model.map(|m| m.base_url.clone()).unwrap_or_default(),
            model: model.map(|m| m.model_id.clone()).unwrap_or_default(),
            configured: status.map(|s| s.ready).unwrap_or(false),
        }
    };
    Ok(IaConfigView {
        coordinator: one(Role::InterviewCoordinator),
        answerer: one(Role::InterviewAnswerer),
    })
}
