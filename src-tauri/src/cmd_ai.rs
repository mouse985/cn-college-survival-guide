use crate::ai_presets;
use crate::ai_probe;
use crate::ai_store;
use crate::api;
use crate::error::{AppError, Result};
use crate::models::{AiConfigView, StudentProfile};
use crate::state::AppState;
use serde::Serialize;

/// 读取 AI 配置（Key 只回脱敏串）
#[tauri::command]
pub(crate) fn get_ai_config(state: tauri::State<'_, AppState>) -> Result<AiConfigView> {
    state.ai_store.view()
}

/// 服务商预设：前端「添加模型」与默认模型展示共用这一份数据
#[tauri::command]
pub(crate) fn model_presets() -> Vec<ai_presets::PresetProvider> {
    ai_presets::providers()
}

/// 能力自检：发真实的最小请求，返回各项能力结果与一次性凭证
#[tauri::command]
pub(crate) async fn probe_model_caps(
    kind: ai_store::ModelKind,
    provider: String,
    model_id: String,
    api_key: String,
) -> Result<ai_probe::ProbeOutcome> {
    let preset = ai_presets::provider(&provider)
        .ok_or_else(|| AppError::Api(format!("未知的服务商预设：{provider}")))?;
    if let Some(preset_model) = preset.models.iter().find(|m| m.id == model_id.trim()) {
        if preset_model.kind != kind {
            return Err(AppError::Api(format!(
                "模型 {} 在预设中是{}模型，不支持按{}模型探测",
                preset_model.label,
                preset_model.kind.label(),
                kind.label()
            )));
        }
    }
    let declared_video = preset
        .models
        .iter()
        .any(|m| m.id == model_id.trim() && m.video);
    ai_probe::probe(
        kind,
        &provider,
        &preset.base_url,
        &model_id,
        &api_key,
        declared_video,
    )
    .await
}

#[derive(Serialize, Clone, Debug)]
pub(crate) struct AddAiModelResult {
    pub view: AiConfigView,
    pub id: String,
}

/// 自检通过后加入统一模型库并写入 Key
#[tauri::command]
pub(crate) fn add_ai_model(
    state: tauri::State<'_, AppState>,
    kind: ai_store::ModelKind,
    provider: String,
    model_id: String,
    display_name: String,
    api_key: String,
    probe_id: String,
) -> Result<AddAiModelResult> {
    let preset = ai_presets::provider(&provider)
        .ok_or_else(|| AppError::Api(format!("未知的服务商预设：{provider}")))?;
    if model_id.trim().is_empty() {
        return Err(AppError::Api("模型 ID 不能为空".into()));
    }
    if api_key.trim().is_empty() {
        return Err(AppError::Api("API Key 不能为空".into()));
    }
    let caps = ai_probe::verify_token(
        &probe_id,
        kind,
        &preset.base_url,
        &model_id,
        &api_key,
    )?;
    if !caps.text {
        return Err(AppError::Api("能力自检未通过，不能加入模型库".into()));
    }
    let id = state.ai_store.add_model(
        kind,
        &provider,
        &preset.base_url,
        &model_id,
        &display_name,
        caps,
        &api_key,
    )?;
    let view = state.ai_store.view()?;
    Ok(AddAiModelResult { view, id })
}

/// 给模型库中已有模型填入 / 替换 API Key（默认模型快速启用走这里）
#[tauri::command]
pub(crate) fn set_ai_model_key(
    state: tauri::State<'_, AppState>,
    id: String,
    api_key: String,
    probe_id: String,
) -> Result<AiConfigView> {
    let entry = state.ai_store.model_entry(&id)?;
    if api_key.trim().is_empty() {
        return Err(AppError::Api("API Key 不能为空".into()));
    }
    let caps = ai_probe::verify_token(
        &probe_id,
        entry.kind,
        &entry.base_url,
        &entry.model_id,
        &api_key,
    )?;
    if !caps.text {
        return Err(AppError::Api("能力自检未通过，不能启用该模型".into()));
    }
    state.ai_store.set_model_key(&id, &api_key, caps)?;
    state.ai_store.view()
}

#[derive(Serialize, Clone, Debug)]
pub(crate) struct RecheckResult {
    pub view: AiConfigView,
    pub result: ai_probe::ProbeOutcome,
}

/// 重新探测已有模型，更新能力表与自检时间
#[tauri::command]
pub(crate) async fn recheck_ai_model(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<RecheckResult> {
    let (entry, key) = state.ai_store.model_for_probe(&id)?;
    let declared_video = ai_presets::declares_video(&entry.provider, &entry.model_id);
    let result = ai_probe::probe(
        entry.kind,
        &entry.provider,
        &entry.base_url,
        &entry.model_id,
        &key,
        declared_video,
    )
    .await?;
    state.ai_store.update_model_probe(&id, result.caps)?;
    let view = state.ai_store.view()?;
    Ok(RecheckResult { view, result })
}

/// 移除模型：默认模型不可移除；移除后引用它的角色进入未配置
#[tauri::command]
pub(crate) fn remove_ai_model(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<AiConfigView> {
    state.ai_store.remove_model(&id)
}

/// 给角色绑定模型（类型 + 能力门槛由后端校验）
#[tauri::command]
pub(crate) fn assign_ai_model(
    state: tauri::State<'_, AppState>,
    role: ai_store::Role,
    model_id: Option<String>,
) -> Result<AiConfigView> {
    state.ai_store.assign_role(role, model_id)
}

/// 开启 / 关闭多智能体共用 LLM，或切换共用来源
#[tauri::command]
pub(crate) fn save_shared_llm(
    state: tauri::State<'_, AppState>,
    pair: ai_store::AgentPair,
    enabled: bool,
    source: Option<ai_store::Role>,
) -> Result<AiConfigView> {
    state.ai_store.save_shared_llm(pair, enabled, source)
}

/// 保存六个作用域的深度思考档位
#[tauri::command]
pub(crate) fn save_ai_thinking_scopes(
    state: tauri::State<'_, AppState>,
    scopes: ai_store::ThinkingScopes,
) -> Result<AiConfigView> {
    state.ai_store.save_thinking_scopes(scopes)?;
    state.ai_store.view()
}

/// 保存三个助手的工具开关
#[tauri::command]
pub(crate) fn save_ai_tool_toggles(
    state: tauri::State<'_, AppState>,
    toggles: ai_store::ToolToggles,
) -> Result<AiConfigView> {
    state.ai_store.save_tool_toggles(toggles)?;
    state.ai_store.view()
}

/// 工具目录：前端设置页据此渲染分组与默认开关
#[tauri::command]
pub(crate) fn toolkit_catalog() -> Vec<serde_json::Value> {
    use crate::toolkit::registry::{default_enabled, AgentKind, REGISTRY};
    REGISTRY
        .iter()
        .map(|desc| {
            let definition = (desc.definition)();
            let description = definition
                .pointer("/function/description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            serde_json::json!({
                "name": desc.name,
                "group": desc.group,
                "description": description,
                "default_on": {
                    "solver": default_enabled(AgentKind::Solver, desc.name),
                    "research": default_enabled(AgentKind::Research, desc.name),
                    "interview": default_enabled(AgentKind::Interview, desc.name),
                },
            })
        })
        .collect()
}

/// 保存学生基本信息
#[tauri::command]
pub(crate) fn save_student_profile(
    state: tauri::State<'_, AppState>,
    name: String,
    student_id: String,
    class_name: String,
) -> Result<AiConfigView> {
    let student = StudentProfile {
        name: name.trim().to_string(),
        student_id: student_id.trim().to_string(),
        class_name: class_name.trim().to_string(),
    };
    state.ai_store.save_student(&student)?;
    state.ai_store.view()
}

/// 查询当前引用模型的余额（DeepSeek 余额接口）
#[tauri::command]
pub(crate) async fn check_ai_balance(state: tauri::State<'_, AppState>) -> Result<String> {
    let cfg = state.ai_store.load()?;
    let solver = api::deepseek::DeepSeekSolver::new(&cfg.solver_worker, cfg.thinking_scopes)?;
    solver.balance().await
}
