//! 双智能体模型配置：每个智能体独立一套 base_url / model / key，
//! OpenAI 兼容协议，可指向任意厂商。
//!
//! 存储：
//! - `interview_models.json`：两个智能体的 base_url / model，明文便于排查；
//! - `interview_key.bin`：两个 key 一起经 `secret::seal` 加密落盘，密钥不回前端。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::error::{AppError, Result};

#[derive(Clone, Debug)]
pub struct AgentModelConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct ModelsFile {
    coordinator: Option<ModelsEntry>,
    answerer: Option<ModelsEntry>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct ModelsEntry {
    base_url: String,
    model: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct KeysFile {
    coordinator: String,
    answerer: String,
}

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

const MODELS_FILE: &str = "interview_models.json";
const KEYS_FILE: &str = "interview_key.bin";

fn data_dir(app: &AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Platform(format!("读取数据目录失败: {e}")))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Platform(format!("创建数据目录失败: {e}")))?;
    Ok(dir)
}

fn load_models(app: &AppHandle) -> ModelsFile {
    let path = match data_dir(app) {
        Ok(dir) => dir.join(MODELS_FILE),
        Err(_) => return ModelsFile::default(),
    };
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn load_keys(app: &AppHandle) -> KeysFile {
    let path = match data_dir(app) {
        Ok(dir) => dir.join(KEYS_FILE),
        Err(_) => return KeysFile::default(),
    };
    match crate::secret::open(&path) {
        Ok(Some(bytes)) => serde_json::from_slice(&bytes).unwrap_or_default(),
        _ => KeysFile::default(),
    }
}

/// 读某个智能体的完整模型配置。没配置全就直接报错（不降级、不用全局配置兜底）。
pub fn load_agent_config(app: &AppHandle, kind: AgentKind) -> Result<AgentModelConfig> {
    let models = load_models(app);
    let keys = load_keys(app);
    let entry = match kind {
        AgentKind::Coordinator => models.coordinator,
        AgentKind::Answerer => models.answerer,
    };
    let key = match kind {
        AgentKind::Coordinator => keys.coordinator,
        AgentKind::Answerer => keys.answerer,
    };
    let Some(entry) = entry else {
        return Err(AppError::Platform(format!(
            "还没有配置{}的模型：请到「智能体 → 面试助手」填写 base_url / 模型 / API Key",
            match kind {
                AgentKind::Coordinator => "主控模型",
                AgentKind::Answerer => "面试者模型",
            }
        )));
    };
    if entry.base_url.trim().is_empty()
        || entry.model.trim().is_empty()
        || key.trim().is_empty()
    {
        return Err(AppError::Platform(format!(
            "{}模型配置不完整：base_url / 模型 / API Key 都必须填写",
            match kind {
                AgentKind::Coordinator => "主控",
                AgentKind::Answerer => "面试者",
            }
        )));
    }
    Ok(AgentModelConfig {
        base_url: entry.base_url.trim().to_string(),
        model: entry.model.trim().to_string(),
        api_key: key.trim().to_string(),
    })
}

#[tauri::command]
pub fn ia_config_view(app: AppHandle) -> Result<IaConfigView> {
    let models = load_models(&app);
    let keys = load_keys(&app);
    let view = |entry: Option<&ModelsEntry>, key: &str| AgentConfigView {
        base_url: entry.map(|e| e.base_url.clone()).unwrap_or_default(),
        model: entry.map(|e| e.model.clone()).unwrap_or_default(),
        configured: entry
            .map(|e| !e.base_url.trim().is_empty() && !e.model.trim().is_empty())
            .unwrap_or(false)
            && !key.trim().is_empty(),
    };
    Ok(IaConfigView {
        coordinator: view(models.coordinator.as_ref(), &keys.coordinator),
        answerer: view(models.answerer.as_ref(), &keys.answerer),
    })
}

/// 保存某个智能体的模型配置。key 传空串表示保留旧值。
#[tauri::command]
pub fn ia_config_save(
    app: AppHandle,
    kind: AgentKind,
    base_url: String,
    model: String,
    api_key: String,
) -> Result<IaConfigView> {
    let base_url = base_url.trim().to_string();
    let model = model.trim().to_string();
    if base_url.is_empty() || model.is_empty() {
        return Err(AppError::Platform("base_url 和模型名不能为空".into()));
    }
    if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
        return Err(AppError::Platform(
            "base_url 必须以 http:// 或 https:// 开头".into(),
        ));
    }

    let mut models = load_models(&app);
    let entry = ModelsEntry { base_url, model };
    match kind {
        AgentKind::Coordinator => models.coordinator = Some(entry),
        AgentKind::Answerer => models.answerer = Some(entry),
    }
    let dir = data_dir(&app)?;
    let models_path = dir.join(MODELS_FILE);
    let bytes = serde_json::to_vec_pretty(&models)
        .map_err(|e| AppError::Platform(format!("序列化模型配置失败: {e}")))?;
    std::fs::write(&models_path, bytes)
        .map_err(|e| AppError::Platform(format!("写入模型配置失败: {e}")))?;

    let api_key = api_key.trim().to_string();
    if !api_key.is_empty() {
        let mut keys = load_keys(&app);
        match kind {
            AgentKind::Coordinator => keys.coordinator = api_key,
            AgentKind::Answerer => keys.answerer = api_key,
        }
        let keys_path = dir.join(KEYS_FILE);
        let payload = serde_json::to_vec(&keys)
            .map_err(|e| AppError::Platform(format!("序列化密钥失败: {e}")))?;
        crate::secret::seal(&keys_path, &payload)?;
    }
    ia_config_view(app)
}

/// 连通测试：发一条极短的文本消息，返回模型回复与耗时（毫秒）。
#[tauri::command]
pub async fn ia_test_model(app: AppHandle, kind: AgentKind) -> Result<String> {
    let cfg = load_agent_config(&app, kind)?;
    let started = std::time::Instant::now();
    let reply = super::openai_client::chat(
        &cfg,
        vec![super::openai_client::ChatMessage::text(
            "user",
            "回复「连通」两个字",
        )],
        16,
        0.0,
    )
    .await?;
    Ok(format!(
        "{}模型连通正常（{}ms）：{}",
        match kind {
            AgentKind::Coordinator => "主控",
            AgentKind::Answerer => "面试者",
        },
        started.elapsed().as_millis(),
        reply.trim().chars().take(50).collect::<String>()
    ))
}
