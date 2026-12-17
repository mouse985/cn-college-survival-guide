//! 科研助手配置：只保留学术平台开关；对话 / 嵌入 / 重排模型统一由模型库角色解析。

use crate::ai_store::{AiStore, ResolvedModel, Role};
use crate::error::{AppError, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

const CONFIG_FILE: &str = "research_config.json";

/// 非敏感配置
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ResearchConfig {
    /// 学术平台（检索源）启用清单：内置五源默认全启用；设置页可停用，不可删除
    #[serde(default = "d_sources")]
    pub sources: Vec<String>,
}

fn d_sources() -> Vec<String> {
    crate::research::sources::SOURCE_IDS
        .iter()
        .map(|s| s.to_string())
        .collect()
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self {
            sources: d_sources(),
        }
    }
}

/// 调用方使用的完整配置（模型已按角色解析）
#[derive(Clone, Debug)]
pub struct FullConfig {
    pub config: ResearchConfig,
    pub chat: ResolvedModel,
    pub embedding: ResolvedModel,
    pub rerank: ResolvedModel,
}

/// 前端脱敏视图
#[derive(Serialize)]
pub struct ConfigView {
    pub sources: Vec<String>,
}

pub struct ResearchStore {
    /// `None` = 跟随当前青签账号（正式运行）；`Some` = 固定目录（单测）
    fixed: Option<PathBuf>,
}

impl ResearchStore {
    pub fn new() -> Self {
        Self { fixed: None }
    }

    pub fn at(dir: &Path) -> Self {
        Self {
            fixed: Some(dir.to_path_buf()),
        }
    }

    pub fn data_dir(&self) -> Result<PathBuf> {
        match &self.fixed {
            Some(dir) => Ok(dir.clone()),
            None => crate::paths::current_account_dir(),
        }
    }

    fn model_dir(&self) -> Result<PathBuf> {
        match &self.fixed {
            Some(dir) => Ok(dir.clone()),
            None => crate::paths::models(
                crate::paths::current_account()?,
                crate::models::AgentKind::Research,
            ),
        }
    }

    fn config_path(&self) -> Result<PathBuf> {
        Ok(self.model_dir()?.join(CONFIG_FILE))
    }

    fn ai_store(&self) -> AiStore {
        AiStore::new()
    }

    /// 只解析嵌入角色：知识库模块读取嵌入模型 API 配置的唯一入口
    pub fn load_embedding(&self) -> Result<ResolvedModel> {
        self.ai_store().resolve_role(Role::ResearchEmbedding)
    }

    /// 解析三个科研角色，未接入时返回结构化 Config 错误
    pub fn load(&self) -> Result<FullConfig> {
        let config = self.load_config()?;
        let ai = self.ai_store();
        let chat = ai.resolve_role(Role::Research)?;
        let embedding = ai.resolve_role(Role::ResearchEmbedding)?;
        let rerank = ai.resolve_role(Role::ResearchRerank)?;
        Ok(FullConfig {
            config,
            chat,
            embedding,
            rerank,
        })
    }

    fn load_config(&self) -> Result<ResearchConfig> {
        let path = self.config_path()?;
        if !path.exists() {
            return Ok(ResearchConfig::default());
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", path.display())))?;
        serde_json::from_str(&text)
            .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display())))
    }

    pub fn save_sources(&self, sources: Vec<String>) -> Result<ConfigView> {
        let config = ResearchConfig {
            sources: sources
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
        };
        let dir = self.model_dir()?;
        fs::create_dir_all(&dir)
            .map_err(|e| AppError::Store(format!("创建科研配置目录失败: {e}")))?;
        let path = self.config_path()?;
        let text = serde_json::to_string_pretty(&config)
            .map_err(|e| AppError::Store(format!("序列化科研配置失败: {e}")))?;
        fs::write(&path, text)
            .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", path.display())))?;
        self.view()
    }

    pub fn view(&self) -> Result<ConfigView> {
        Ok(ConfigView {
            sources: self.load_config()?.sources,
        })
    }
}
