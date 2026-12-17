//! 面试者工具面：定义从公共工具箱取、执行走工具箱；默认全关。

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use crate::error::{AppError, Result};
use crate::toolkit::registry::{self, AgentKind, Caps};
use crate::toolkit::ToolHost;

/// 单次工具调用超时
const TOOL_TIMEOUT: Duration = Duration::from_secs(8);

/// 一次面试会话的工具配置：开关清单 + 会话工作区
pub struct ToolSetup {
    enabled: Option<Vec<String>>,
    workspace: PathBuf,
}

impl ToolSetup {
    /// 从配置读面试工具开关；默认 `None`（工具箱按面试默认全关）。
    pub fn load() -> Result<Self> {
        let toggles = crate::ai_store::AiStore::new().load_tool_toggles()?;
        let workspace = crate::paths::shared()?
            .join("interview-workspace")
            .join(format!("s{}", crate::diag::now_ms()));
        std::fs::create_dir_all(&workspace)
            .map_err(|e| AppError::Io(format!("创建面试工作区失败：{e}")))?;
        Ok(Self {
            enabled: toggles.interview,
            workspace,
        })
    }

    /// 面试者可见的工具定义：按能力与开关过滤
    pub fn definitions(&self) -> Vec<Value> {
        let caps = Caps {
            has_app: true,
            has_client: false,
            has_work: true,
            android: crate::host::is_android(),
        };
        registry::definitions(AgentKind::Interview, self.enabled.as_deref(), &caps)
    }

    /// 本次会话的工具运行环境
    pub fn host<'a>(&'a self, app: &'a tauri::AppHandle) -> ToolHost<'a> {
        ToolHost {
            app: Some(app),
            client: None,
            task_dir: Some(self.workspace.clone()),
        }
    }
}

/// 执行一次工具调用，返回回填给模型的字符串；失败与超时都作为可读反馈返回。
pub async fn execute(host: &ToolHost<'_>, name: &str, arguments: &str) -> String {
    let args: Value = if arguments.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str::<Value>(arguments) {
            Ok(v) if v.is_object() => v,
            Ok(_) => {
                return json!({ "ok": false, "error": "参数必须是 JSON 对象" }).to_string();
            }
            Err(e) => {
                return json!({
                    "ok": false,
                    "error": format!("参数不是合法 JSON：{e}"),
                })
                .to_string();
            }
        }
    };
    match tokio::time::timeout(TOOL_TIMEOUT, registry::run_async(host, name, &args)).await {
        Ok(Ok(outcome)) => outcome.text,
        Ok(Err(err)) => json!({ "ok": false, "error": err.to_string() }).to_string(),
        Err(_) => json!({
            "ok": false,
            "error": format!("工具执行超时（{} 秒），请按已有信息处理", TOOL_TIMEOUT.as_secs()),
        })
        .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interview_definitions_default_off() {
        let caps = Caps {
            has_app: true,
            has_client: false,
            has_work: true,
            android: false,
        };
        let defs = registry::definitions(AgentKind::Interview, None, &caps);
        assert!(defs.is_empty(), "面试默认不应下发任何工具：{defs:?}");
        let enabled = vec!["read_file".to_string(), "shell".to_string()];
        let defs = registry::definitions(AgentKind::Interview, Some(&enabled), &caps);
        let names: Vec<String> = defs
            .iter()
            .filter_map(|d| d.pointer("/function/name").and_then(|v| v.as_str()))
            .map(str::to_string)
            .collect();
        assert_eq!(names, vec!["read_file", "shell"]);
    }
}
