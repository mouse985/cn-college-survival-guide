//! 智能体配置：统一模型库 + 角色绑定 + 多智能体共用 LLM + 学生信息 / 思考档位 / 工具开关。
//!
//! 存储拆成两个文件：
//! - `ai_config.json`：模型条目（不含 Key）、角色绑定、共用设置、学生信息、思考档位、工具开关；
//! - `ai_keys.bin`：`模型 id → API Key` 的 JSON 映射，经 `secret::seal` 加密落盘。
//!
//! 首次读取旧版配置时会自动迁移：旧的单一 `base_url/model/key`、科研旧配置、面试旧配置
//! 会被收进统一模型库并绑定到对应角色，不丢用户已有 Key。

use crate::error::{AppError, Result};
use crate::models::{AgentKind, AiConfigView, StudentProfile};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const CONFIG_FILE: &str = "ai_config.json";
const KEYS_FILE: &str = "ai_keys.bin";
const LEGACY_KEY_FILE: &str = "ai_key.bin";

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
pub(crate) const DEFAULT_MODEL: &str = "deepseek-flash";
pub(crate) const DEFAULT_SILICON_BASE: &str = "https://api.siliconflow.cn/v1";
pub(crate) const DEFAULT_DASHSCOPE_BASE: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
pub(crate) const DEFAULT_EMBED_MODEL: &str = "BAAI/bge-m3";
pub(crate) const DEFAULT_RERANK_MODEL: &str = "BAAI/bge-reranker-v2-m3";
pub(crate) const DEFAULT_QWEN_OMNI: &str = "qwen3.8-omni-flash";

pub(crate) const ID_DEEPSEEK: &str = "m-deepseek-flash";
pub(crate) const ID_QWEN_OMNI: &str = "m-qwen-omni";
pub(crate) const ID_BGE_M3: &str = "m-bge-m3";
pub(crate) const ID_BGE_RERANK: &str = "m-bge-rerank";

/// 深度思考档位
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl ThinkingLevel {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            other => Err(AppError::Api(format!(
                "无法识别的深度思考档位: {other:?}，只接受 off/low/medium/high"
            ))),
        }
    }

    pub fn api_fields(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Off => ("disabled", None),
            Self::Low => ("enabled", Some("low")),
            Self::Medium => ("enabled", Some("medium")),
            Self::High => ("enabled", Some("high")),
        }
    }
}

/// 六个作答作用域各自的深度思考档位
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThinkingScopes {
    pub batch: ThinkingLevel,
    pub objective: ThinkingLevel,
    pub subjective: ThinkingLevel,
    pub classify: ThinkingLevel,
    pub recheck: ThinkingLevel,
    pub review: ThinkingLevel,
}

impl ThinkingScopes {
    pub fn from_legacy(level: ThinkingLevel) -> Self {
        Self {
            batch: level,
            objective: level,
            subjective: level,
            classify: level,
            recheck: level,
            review: level,
        }
    }
}

impl Default for ThinkingScopes {
    fn default() -> Self {
        Self::from_legacy(ThinkingLevel::default())
    }
}

/// 三个助手的工具开关：`None` = 按默认（做题/科研全开、面试全关）
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolToggles {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solver: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interview: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelKind {
    #[default]
    Llm,
    Embedding,
    Rerank,
}

impl ModelKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Llm => "对话",
            Self::Embedding => "嵌入",
            Self::Rerank => "重排",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ModelCaps {
    #[serde(default)]
    pub text: bool,
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub video: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AiModelEntry {
    pub id: String,
    #[serde(default)]
    pub kind: ModelKind,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub caps: ModelCaps,
    #[serde(default)]
    pub context_window: usize,
    #[serde(default)]
    pub tested_at: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct AiModelView {
    pub id: String,
    pub kind: ModelKind,
    pub builtin: bool,
    pub provider: String,
    pub provider_name: String,
    pub base_url: String,
    pub key_url: String,
    pub model_id: String,
    pub display_name: String,
    pub key_masked: String,
    pub has_key: bool,
    pub caps: ModelCaps,
    pub context_window: usize,
    pub tested_at: String,
    pub created_at: String,
    pub used_by: Vec<Role>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    #[serde(rename = "solver-control")]
    SolverControl,
    #[serde(rename = "solver-worker")]
    SolverWorker,
    #[serde(rename = "research")]
    Research,
    #[serde(rename = "research-embedding")]
    ResearchEmbedding,
    #[serde(rename = "research-rerank")]
    ResearchRerank,
    #[serde(rename = "interview-coordinator")]
    InterviewCoordinator,
    #[serde(rename = "interview-answerer")]
    InterviewAnswerer,
}

impl Role {
    pub const ALL: [Role; 7] = [
        Self::SolverControl,
        Self::SolverWorker,
        Self::Research,
        Self::ResearchEmbedding,
        Self::ResearchRerank,
        Self::InterviewCoordinator,
        Self::InterviewAnswerer,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::SolverControl => "答题主控",
            Self::SolverWorker => "做题助手",
            Self::Research => "科研助手",
            Self::ResearchEmbedding => "科研嵌入",
            Self::ResearchRerank => "科研重排",
            Self::InterviewCoordinator => "面试主控",
            Self::InterviewAnswerer => "面试者",
        }
    }

    pub fn kind(self) -> ModelKind {
        match self {
            Self::ResearchEmbedding => ModelKind::Embedding,
            Self::ResearchRerank => ModelKind::Rerank,
            _ => ModelKind::Llm,
        }
    }

    pub fn agent(self) -> &'static str {
        match self {
            Self::SolverControl | Self::SolverWorker => crate::error::AGENT_ANSWER,
            Self::Research | Self::ResearchEmbedding | Self::ResearchRerank => {
                crate::error::AGENT_RESEARCH
            }
            Self::InterviewCoordinator | Self::InterviewAnswerer => crate::error::AGENT_INTERVIEW,
        }
    }

    pub fn pair(self) -> Option<AgentPair> {
        match self {
            Self::SolverControl | Self::SolverWorker => Some(AgentPair::Solver),
            Self::InterviewCoordinator | Self::InterviewAnswerer => Some(AgentPair::Interview),
            _ => None,
        }
    }

    pub fn missing_caps(self, caps: &ModelCaps) -> Vec<&'static str> {
        let required: &[&'static str] = match self {
            Self::SolverControl
            | Self::SolverWorker
            | Self::Research
            | Self::InterviewAnswerer => &["text", "image"],
            Self::ResearchEmbedding | Self::ResearchRerank => &["text"],
            Self::InterviewCoordinator => &["text", "audio"],
        };
        required
            .iter()
            .copied()
            .filter(|cap| match *cap {
                "text" => !caps.text,
                "image" => !caps.image,
                "audio" => !caps.audio,
                "video" => !caps.video,
                _ => false,
            })
            .collect()
    }

}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AgentPair {
    Solver,
    Interview,
}

impl AgentPair {
    pub fn roles(self) -> [Role; 2] {
        match self {
            Self::Solver => [Role::SolverControl, Role::SolverWorker],
            Self::Interview => [Role::InterviewCoordinator, Role::InterviewAnswerer],
        }
    }

    pub fn default_source(self) -> Role {
        match self {
            Self::Solver => Role::SolverControl,
            Self::Interview => Role::InterviewCoordinator,
        }
    }

    pub fn contains(self, role: Role) -> bool {
        self.roles().contains(&role)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedLlm {
    pub enabled: bool,
    pub source: Role,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SharedLlmSet {
    pub solver: SharedLlm,
    pub interview: SharedLlm,
}

impl Default for SharedLlmSet {
    fn default() -> Self {
        Self {
            solver: SharedLlm {
                enabled: true,
                source: Role::SolverControl,
            },
            interview: SharedLlm {
                enabled: true,
                source: Role::InterviewCoordinator,
            },
        }
    }
}

impl SharedLlmSet {
    fn normalized(mut self) -> Self {
        if !AgentPair::Solver.contains(self.solver.source) {
            self.solver.source = Role::SolverControl;
        }
        if !AgentPair::Interview.contains(self.interview.source) {
            self.interview.source = Role::InterviewCoordinator;
        }
        self
    }

    fn get(&self, pair: AgentPair) -> &SharedLlm {
        match pair {
            AgentPair::Solver => &self.solver,
            AgentPair::Interview => &self.interview,
        }
    }
}

/// 调用方看到的完整运行配置（角色已解析）
#[derive(Clone, Debug)]
pub struct AiConfig {
    pub solver_control: ResolvedModel,
    pub solver_worker: ResolvedModel,
    pub thinking_scopes: ThinkingScopes,
    pub student: StudentProfile,
    pub tool_toggles: ToolToggles,
}

/// 运行期解析后的模型（Key 已还原）
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedModel {
    pub provider: String,
    pub base_url: String,
    pub model_id: String,
    pub api_key: String,
    pub caps: ModelCaps,
    pub context_window: usize,
}

fn default_context_window(kind: ModelKind, provider: &str, model_id: &str) -> usize {
    if kind != ModelKind::Llm {
        return 0;
    }
    crate::ai_presets::context_window(provider, model_id).unwrap_or(128_000)
}

#[derive(Serialize, Clone, Debug)]
pub struct RoleStatusView {
    pub assigned: Option<String>,
    pub effective: Option<String>,
    pub ready: bool,
    pub missing_caps: Vec<String>,
    pub reason: String,
}

#[derive(Serialize, Deserialize, Default)]
struct StoredConfig {
    #[serde(default)]
    models: Vec<AiModelEntry>,
    #[serde(default)]
    role_models: BTreeMap<Role, Option<String>>,
    #[serde(default)]
    shared_llm: Option<SharedLlmSet>,
    #[serde(default)]
    thinking: ThinkingLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_scopes: Option<ThinkingScopes>,
    #[serde(default)]
    student: StudentProfile,
    #[serde(default)]
    tool_toggles: ToolToggles,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thinking_supported: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    thinking_gateway: String,
    // 旧版单一配置字段：仅用于首次迁移
    #[serde(default, skip_serializing_if = "String::is_empty")]
    base_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
}

impl StoredConfig {
    fn scopes(&self) -> ThinkingScopes {
        self.thinking_scopes
            .unwrap_or_else(|| ThinkingScopes::from_legacy(self.thinking))
    }

    fn shared(&self) -> SharedLlmSet {
        self.shared_llm.clone().unwrap_or_default().normalized()
    }
}

type KeysMap = BTreeMap<String, String>;

enum Root {
    Account,
    Fixed(PathBuf),
}

pub struct AiStore {
    root: Root,
}

impl AiStore {
    pub fn new() -> Self {
        Self {
            root: Root::Account,
        }
    }

    pub fn at(dir: &Path) -> Self {
        Self {
            root: Root::Fixed(dir.to_path_buf()),
        }
    }

    fn dir(&self) -> Result<PathBuf> {
        match &self.root {
            Root::Fixed(dir) => Ok(dir.clone()),
            Root::Account => crate::paths::models(
                crate::paths::current_account()?,
                crate::models::AgentKind::Answer,
            ),
        }
    }

    fn config_path(&self) -> Result<PathBuf> {
        Ok(self.dir()?.join(CONFIG_FILE))
    }

    fn keys_path(&self) -> Result<PathBuf> {
        Ok(self.dir()?.join(KEYS_FILE))
    }

    fn legacy_key_path(&self) -> Result<PathBuf> {
        Ok(self.dir()?.join(LEGACY_KEY_FILE))
    }

    /// 读配置并解析做题两个角色
    pub fn load(&self) -> Result<AiConfig> {
        let (stored, keys) = self.load_state()?;
        let solver_control = resolve_role_in(&stored, &keys, Role::SolverControl)?;
        let solver_worker = resolve_role_in(&stored, &keys, Role::SolverWorker)?;
        Ok(AiConfig {
            solver_control,
            solver_worker,
            thinking_scopes: stored.scopes(),
            student: stored.student.clone(),
            tool_toggles: stored.tool_toggles.clone(),
        })
    }

    pub fn resolve_role(&self, role: Role) -> Result<ResolvedModel> {
        let (stored, keys) = self.load_state()?;
        resolve_role_in(&stored, &keys, role)
    }

    pub fn save_student(&self, student: &StudentProfile) -> Result<()> {
        let (mut stored, _) = self.load_state()?;
        stored.student = student.clone();
        self.save_stored(&stored)
    }

    pub fn save_thinking_scopes(&self, scopes: ThinkingScopes) -> Result<()> {
        let (mut stored, _) = self.load_state()?;
        stored.thinking_scopes = Some(scopes);
        stored.thinking = scopes.subjective;
        stored.thinking_supported = None;
        stored.thinking_gateway.clear();
        self.save_stored(&stored)
    }

    pub fn save_tool_toggles(&self, toggles: ToolToggles) -> Result<()> {
        let (mut stored, _) = self.load_state()?;
        stored.tool_toggles = toggles;
        self.save_stored(&stored)
    }

    pub fn load_tool_toggles(&self) -> Result<ToolToggles> {
        let (stored, _) = self.load_state()?;
        Ok(stored.tool_toggles)
    }

    pub fn save_thinking_support(&self, base_url: &str, supported: bool) -> Result<()> {
        let (mut stored, _) = self.load_state()?;
        stored.thinking_supported = Some(supported);
        stored.thinking_gateway = normalize_base(base_url);
        self.save_stored(&stored)
    }

    /// 脱敏视图：模型库 / 角色绑定 / 共用设置 / 就绪状态 + 旧展示字段
    pub fn view(&self) -> Result<AiConfigView> {
        let (stored, keys) = self.load_state()?;
        let shared = stored.shared();
        let model_views: Vec<AiModelView> = stored
            .models
            .iter()
            .map(|m| model_view(m, &keys, &stored, &shared))
            .collect();
        let mut role_models = BTreeMap::new();
        for role in Role::ALL {
            role_models.insert(role, stored.role_models.get(&role).cloned().flatten());
        }
        let mut role_status = BTreeMap::new();
        for role in Role::ALL {
            let assigned = stored.role_models.get(&role).cloned().flatten();
            let effective = effective_id(&stored, &shared, role);
            match check_role(&stored, &keys, role) {
                Ok(_) => {
                    role_status.insert(
                        role,
                        RoleStatusView {
                            assigned,
                            effective,
                            ready: true,
                            missing_caps: Vec::new(),
                            reason: String::new(),
                        },
                    );
                }
                Err(problem) => {
                    let missing = problem
                        .missing_caps()
                        .into_iter()
                        .map(str::to_string)
                        .collect();
                    role_status.insert(
                        role,
                        RoleStatusView {
                            assigned,
                            effective,
                            ready: false,
                            missing_caps: missing,
                            reason: problem.describe(role),
                        },
                    );
                }
            };
        }
        let worker_ready = role_status
            .get(&Role::SolverWorker)
            .map(|s| s.ready)
            .unwrap_or(false);
        let worker_effective = effective_id(&stored, &shared, Role::SolverWorker);
        let worker_model = worker_effective
            .as_ref()
            .and_then(|id| stored.models.iter().find(|m| &m.id == id));
        let worker_key = worker_effective
            .as_ref()
            .and_then(|id| keys.get(id))
            .cloned()
            .unwrap_or_default();
        Ok(AiConfigView {
            configured: worker_ready,
            api_key_masked: mask_key(&worker_key),
            base_url: worker_model.map(|m| m.base_url.clone()).unwrap_or_default(),
            model: worker_model.map(|m| m.model_id.clone()).unwrap_or_default(),
            thinking_scopes: stored.scopes(),
            student: stored.student.clone(),
            tool_toggles: stored.tool_toggles.clone(),
            models: model_views,
            role_models,
            shared_llm: shared,
            role_status,
        })
    }

    /// 给角色绑定模型（`None` 清空）。门槛只看类型 + 能力位，Key 未填时角色显示未接入
    pub fn assign_role(&self, role: Role, model_id: Option<String>) -> Result<AiConfigView> {
        let (mut stored, _) = self.load_state()?;
        let shared = stored.shared();
        if let Some(pair) = role.pair() {
            let sh = shared.get(pair);
            if sh.enabled && role != sh.source {
                return Err(AppError::Api(format!(
                    "当前跟随共用「{}」的 LLM，请先关闭共用或切换来源",
                    sh.source.label()
                )));
            }
        }
        if let Some(id) = model_id.as_deref() {
            let model = stored
                .models
                .iter()
                .find(|m| m.id == id)
                .ok_or_else(|| AppError::Api("所选模型不存在，可能已被移除".into()))?;
            if model.kind != role.kind() {
                return Err(AppError::Api(format!(
                    "{}需要{}模型，当前选择的是{}模型",
                    role.label(),
                    role.kind().label(),
                    model.kind.label()
                )));
            }
            let missing = role.missing_caps(&model.caps);
            if !missing.is_empty() {
                return Err(AppError::Api(format!(
                    "「{}」缺少{}能力，不能用于{}",
                    model.display_name,
                    caps_labels(&missing),
                    role.label()
                )));
            }
            if let Some(pair) = role.pair() {
                let sh = shared.get(pair);
                if sh.enabled && role == sh.source {
                    let bad: Vec<&'static str> = pair
                        .roles()
                        .into_iter()
                        .filter(|r| *r != role)
                        .flat_map(|r| r.missing_caps(&model.caps))
                        .collect();
                    if !bad.is_empty() {
                        return Err(AppError::Api(format!(
                            "共用 LLM 的来源模型「{}」缺少{}，需同时满足两个角色的门槛",
                            model.display_name,
                            caps_labels(&bad)
                        )));
                    }
                }
            }
        }
        stored.role_models.insert(role, model_id);
        self.save_stored(&stored)?;
        self.view()
    }

    /// 开启/关闭多智能体共用 LLM，或切换共用来源
    pub fn save_shared_llm(
        &self,
        pair: AgentPair,
        enabled: bool,
        source: Option<Role>,
    ) -> Result<AiConfigView> {
        let (mut stored, _) = self.load_state()?;
        let mut shared = stored.shared();
        let current = *shared.get(pair);
        if enabled {
            let source = source.unwrap_or_else(|| {
                if pair.contains(current.source) {
                    current.source
                } else {
                    pair.default_source()
                }
            });
            if !pair.contains(source) {
                return Err(AppError::Api("共用 LLM 的来源角色不属于该助手".into()));
            }
            let source_id = stored.role_models.get(&source).cloned().flatten();
            let Some(source_id) = source_id else {
                return Err(AppError::Api(format!(
                    "请先为{}选择模型，再开启共用 LLM",
                    source.label()
                )));
            };
            let Some(model) = stored.models.iter().find(|m| m.id == source_id) else {
                return Err(AppError::Api(format!(
                    "{}引用的模型不存在，请先重新选择模型",
                    source.label()
                )));
            };
            let mut missing: Vec<&'static str> = Vec::new();
            for role in pair.roles() {
                if model.kind != role.kind() {
                    return Err(AppError::Api(format!(
                        "共用 LLM 的来源模型类型不适用于{}",
                        role.label()
                    )));
                }
                for cap in role.missing_caps(&model.caps) {
                    if !missing.contains(&cap) {
                        missing.push(cap);
                    }
                }
            }
            if !missing.is_empty() {
                return Err(AppError::Api(format!(
                    "共用「{}」的模型「{}」缺少{}，无法同时满足两个角色的门槛",
                    source.label(),
                    model.display_name,
                    caps_labels(&missing)
                )));
            }
            let next = SharedLlm { enabled: true, source };
            match pair {
                AgentPair::Solver => shared.solver = next,
                AgentPair::Interview => shared.interview = next,
            }
        } else {
            if current.enabled {
                let src_id = stored.role_models.get(&current.source).cloned().flatten();
                for role in pair.roles() {
                    if role != current.source {
                        stored.role_models.insert(role, src_id.clone());
                    }
                }
            }
            match pair {
                AgentPair::Solver => shared.solver.enabled = false,
                AgentPair::Interview => shared.interview.enabled = false,
            }
        }
        stored.shared_llm = Some(shared);
        self.save_stored(&stored)?;
        self.view()
    }

    /// 添加模型到模型库并写入 Key；调用前必须已通过能力自检
    pub fn add_model(
        &self,
        kind: ModelKind,
        provider: &str,
        base_url: &str,
        model_id: &str,
        display_name: &str,
        caps: ModelCaps,
        api_key: &str,
    ) -> Result<String> {
        let (mut stored, mut keys) = self.load_state()?;
        if stored
            .models
            .iter()
            .any(|m| m.kind == kind && m.base_url == base_url && m.model_id == model_id)
        {
            return Err(AppError::Api(format!(
                "模型库中已存在相同模型（{model_id}），无需重复添加"
            )));
        }
        let id = next_model_id(&stored);
        let name = {
            let t = display_name.trim();
            if t.is_empty() {
                model_id.trim().to_string()
            } else {
                t.to_string()
            }
        };
        stored.models.push(AiModelEntry {
            id: id.clone(),
            kind,
            builtin: false,
            provider: provider.to_string(),
            base_url: base_url.trim_end_matches('/').to_string(),
            model_id: model_id.trim().to_string(),
            display_name: name,
            caps,
            context_window: default_context_window(kind, provider, model_id),
            tested_at: now_stamp(),
            created_at: now_stamp(),
        });
        keys.insert(id.clone(), api_key.trim().to_string());
        self.save_stored(&stored)?;
        self.save_keys(&keys)?;
        Ok(id)
    }

    /// 给已有模型填入 / 替换 API Key，并写入自检后的能力结果
    pub fn set_model_key(&self, id: &str, api_key: &str, caps: ModelCaps) -> Result<()> {
        let (mut stored, mut keys) = self.load_state()?;
        let entry = stored
            .models
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or_else(|| AppError::Api("模型不存在，可能已被移除".into()))?;
        entry.caps = caps;
        entry.tested_at = now_stamp();
        keys.insert(id.to_string(), api_key.trim().to_string());
        self.save_stored(&stored)?;
        self.save_keys(&keys)?;
        Ok(())
    }

    pub fn model_entry(&self, id: &str) -> Result<AiModelEntry> {
        let (stored, _) = self.load_state()?;
        stored
            .models
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| AppError::Api("模型不存在，可能已被移除".into()))
    }

    pub fn model_for_probe(&self, id: &str) -> Result<(AiModelEntry, String)> {
        let (stored, keys) = self.load_state()?;
        let entry = stored
            .models
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| AppError::Api("模型不存在，可能已被移除".into()))?;
        let key = keys.get(id).cloned().unwrap_or_default();
        if key.trim().is_empty() {
            return Err(AppError::Api("该模型尚未填入 API Key，请先填入再自检".into()));
        }
        Ok((entry, key))
    }

    pub fn update_model_probe(&self, id: &str, caps: ModelCaps) -> Result<()> {
        let (mut stored, _) = self.load_state()?;
        let entry = stored
            .models
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or_else(|| AppError::Api("模型不存在，可能已被移除".into()))?;
        entry.caps = caps;
        entry.tested_at = now_stamp();
        self.save_stored(&stored)
    }

    /// 移除模型：默认模型不可移除；被角色引用的绑定会被清空，角色随即进入未配置
    pub fn remove_model(&self, id: &str) -> Result<AiConfigView> {
        let (mut stored, mut keys) = self.load_state()?;
        let Some(index) = stored.models.iter().position(|m| m.id == id) else {
            return Err(AppError::Api("模型不存在，可能已被移除".into()));
        };
        if stored.models[index].builtin {
            return Err(AppError::Api("默认模型不可移除，只能重新自检或填入 API Key".into()));
        }
        stored.models.remove(index);
        keys.remove(id);
        for (_, bound) in stored.role_models.iter_mut() {
            if bound.as_deref() == Some(id) {
                *bound = None;
            }
        }
        self.save_stored(&stored)?;
        self.save_keys(&keys)?;
        self.view()
    }

    fn load_state(&self) -> Result<(StoredConfig, KeysMap)> {
        let path = self.config_path()?;
        let exists = path.exists();
        let mut stored = if exists {
            let text = fs::read_to_string(&path)
                .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", path.display())))?;
            serde_json::from_str::<StoredConfig>(&text)
                .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display())))?
        } else {
            StoredConfig::default()
        };
        let mut keys = self.load_keys()?;
        let mut changed = false;

        let legacy_inline = stored
            .api_key
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if legacy_inline.is_some() || stored.api_key.is_some() {
            changed = true;
        }
        let legacy_key = self.load_legacy_key()?;

        if stored.models.is_empty() {
            let (models, roles) = seed_defaults();
            stored.models = models;
            stored.role_models = roles;
            if stored.shared_llm.is_none() {
                stored.shared_llm = Some(SharedLlmSet::default());
            }
            changed = true;
            let mut research_migrated = false;
            let mut interview_migrated = false;
            migrate_siblings(&self.dir().ok(), &mut stored, &mut keys, &mut research_migrated, &mut interview_migrated);

            let answer_key = legacy_inline.or(legacy_key);
            if let Some(key) = answer_key {
                let gateway = if stored.base_url.trim().is_empty() {
                    DEFAULT_BASE_URL.to_string()
                } else {
                    stored.base_url.trim().to_string()
                };
                let model_id = normalize_model(&stored.model);
                if same_gateway(&gateway, DEFAULT_BASE_URL) && model_id == DEFAULT_MODEL {
                    keys.insert(ID_DEEPSEEK.to_string(), key);
                } else {
                    let id = "m-migrated-answer".to_string();
                    let migrated_window =
                        default_context_window(ModelKind::Llm, "custom", &model_id);
                    stored.models.push(AiModelEntry {
                        id: id.clone(),
                        kind: ModelKind::Llm,
                        builtin: false,
                        provider: "custom".into(),
                        base_url: gateway,
                        model_id: model_id.clone(),
                        display_name: model_id,
                        caps: ModelCaps {
                            text: true,
                            image: true,
                            audio: true,
                            video: false,
                        },
                        context_window: migrated_window,
                        tested_at: String::new(),
                        created_at: now_stamp(),
                    });
                    keys.insert(id.clone(), key);
                    for role in [
                        Role::SolverControl,
                        Role::SolverWorker,
                        Role::InterviewAnswerer,
                    ] {
                        stored.role_models.insert(role, Some(id.clone()));
                    }
                    if !research_migrated {
                        stored.role_models.insert(Role::Research, Some(id.clone()));
                    }
                    if !interview_migrated {
                        stored.role_models
                            .insert(Role::InterviewAnswerer, Some(id));
                    }
                }
            }
            stored.base_url.clear();
            stored.model.clear();
        } else {
            let normalized = stored.shared();
            if stored.shared_llm.as_ref() != Some(&normalized) {
                stored.shared_llm = Some(normalized);
                changed = true;
            }
        }

        if changed {
            self.save_stored(&stored)?;
            self.save_keys(&keys)?;
        }
        Ok((stored, keys))
    }

    fn load_keys(&self) -> Result<KeysMap> {
        let path = self.keys_path()?;
        let Some(bytes) = crate::secret::open(&path)? else {
            return Ok(KeysMap::default());
        };
        serde_json::from_slice::<KeysMap>(&bytes)
            .map_err(|e| AppError::Store(format!("AI 密钥文件损坏，请重新填写 API Key：{e}")))
    }

    fn save_keys(&self, keys: &KeysMap) -> Result<()> {
        let dir = self.dir()?;
        fs::create_dir_all(&dir)
            .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", dir.display())))?;
        let payload = serde_json::to_vec(keys)
            .map_err(|e| AppError::Store(format!("序列化 AI 密钥失败: {e}")))?;
        crate::secret::seal(&self.keys_path()?, &payload)
    }

    fn load_legacy_key(&self) -> Result<Option<String>> {
        let path = self.legacy_key_path()?;
        let Some(bytes) = crate::secret::open(&path)? else {
            return Ok(None);
        };
        let raw = unshuffled(&bytes)?;
        let key = String::from_utf8(raw)
            .map_err(|_| AppError::Store("旧版 AI Key 内容不是合法文本".into()))?;
        let key = key.trim().to_string();
        if key.is_empty() {
            return Ok(None);
        }
        Ok(Some(key))
    }

    fn save_stored(&self, stored: &StoredConfig) -> Result<()> {
        let text = serde_json::to_string_pretty(stored)
            .map_err(|e| AppError::Store(format!("序列化 AI 配置失败: {e}")))?;
        let path = self.config_path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", parent.display())))?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, text)
            .map_err(|e| AppError::Store(format!("写入 {} 失败: {e}", tmp.display())))?;
        fs::rename(&tmp, &path)
            .map_err(|e| AppError::Store(format!("替换 {} 失败: {e}", path.display())))?;
        Ok(())
    }
}

fn now_stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M").to_string()
}

fn seed_defaults() -> (Vec<AiModelEntry>, BTreeMap<Role, Option<String>>) {
    let models = vec![
        AiModelEntry {
            id: ID_DEEPSEEK.into(),
            kind: ModelKind::Llm,
            builtin: true,
            provider: "deepseek".into(),
            base_url: DEFAULT_BASE_URL.into(),
            model_id: DEFAULT_MODEL.into(),
            display_name: "DeepSeek-V4.1-Flash".into(),
            caps: ModelCaps {
                text: true,
                image: true,
                ..Default::default()
            },
            context_window: 1_000_000,
            tested_at: String::new(),
            created_at: String::new(),
        },
        AiModelEntry {
            id: ID_QWEN_OMNI.into(),
            kind: ModelKind::Llm,
            builtin: true,
            provider: "dashscope".into(),
            base_url: DEFAULT_DASHSCOPE_BASE.into(),
            model_id: DEFAULT_QWEN_OMNI.into(),
            display_name: "Qwen3.8-Omni-Flash".into(),
            caps: ModelCaps {
                text: true,
                image: true,
                audio: true,
                video: true,
            },
            context_window: 128_000,
            tested_at: String::new(),
            created_at: String::new(),
        },
        AiModelEntry {
            id: ID_BGE_M3.into(),
            kind: ModelKind::Embedding,
            builtin: true,
            provider: "siliconflow".into(),
            base_url: DEFAULT_SILICON_BASE.into(),
            model_id: DEFAULT_EMBED_MODEL.into(),
            display_name: "bge-m3".into(),
            caps: ModelCaps {
                text: true,
                ..Default::default()
            },
            context_window: 0,
            tested_at: String::new(),
            created_at: String::new(),
        },
        AiModelEntry {
            id: ID_BGE_RERANK.into(),
            kind: ModelKind::Rerank,
            builtin: true,
            provider: "siliconflow".into(),
            base_url: DEFAULT_SILICON_BASE.into(),
            model_id: DEFAULT_RERANK_MODEL.into(),
            display_name: "bge-reranker-v2-m3".into(),
            caps: ModelCaps {
                text: true,
                ..Default::default()
            },
            context_window: 0,
            tested_at: String::new(),
            created_at: String::new(),
        },
    ];
    let mut roles: BTreeMap<Role, Option<String>> = BTreeMap::new();
    roles.insert(Role::SolverControl, Some(ID_DEEPSEEK.into()));
    roles.insert(Role::SolverWorker, Some(ID_DEEPSEEK.into()));
    roles.insert(Role::Research, Some(ID_DEEPSEEK.into()));
    roles.insert(Role::ResearchEmbedding, Some(ID_BGE_M3.into()));
    roles.insert(Role::ResearchRerank, Some(ID_BGE_RERANK.into()));
    roles.insert(Role::InterviewCoordinator, Some(ID_QWEN_OMNI.into()));
    roles.insert(Role::InterviewAnswerer, Some(ID_DEEPSEEK.into()));
    (models, roles)
}

fn push_custom(
    stored: &mut StoredConfig,
    keys: &mut KeysMap,
    id: &str,
    kind: ModelKind,
    provider: &str,
    base_url: &str,
    model_id: &str,
    caps: ModelCaps,
    key: &str,
) -> String {
    if !stored.models.iter().any(|m| m.id == id) {
        stored.models.push(AiModelEntry {
            id: id.to_string(),
            kind,
            builtin: false,
            provider: provider.to_string(),
            base_url: base_url.trim_end_matches('/').to_string(),
            model_id: model_id.trim().to_string(),
            display_name: model_id.trim().to_string(),
            caps,
            context_window: default_context_window(kind, provider, model_id),
            tested_at: String::new(),
            created_at: now_stamp(),
        });
    }
    keys.insert(id.to_string(), key.to_string());
    id.to_string()
}

/// 迁移旧版科研 / 面试配置（同账号目录下 `models/research` 与 `models/interview`）
fn migrate_siblings(
    answer_dir: &Option<PathBuf>,
    stored: &mut StoredConfig,
    keys: &mut KeysMap,
    research_migrated: &mut bool,
    interview_migrated: &mut bool,
) {
    let Some(models_root) = answer_dir.as_ref().and_then(|d| d.parent()).map(|p| p.to_path_buf())
    else {
        return;
    };
    migrate_research(models_root.join("research"), stored, keys, research_migrated);
    migrate_interview(models_root.join("interview"), stored, keys, interview_migrated);
}

fn migrate_research(
    dir: PathBuf,
    stored: &mut StoredConfig,
    keys: &mut KeysMap,
    migrated: &mut bool,
) {
    let text = match fs::read_to_string(dir.join("research_config.json")) {
        Ok(t) => t,
        Err(_) => return,
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(bytes) = crate::secret::open(&dir.join("research_key.bin")).ok().flatten() else {
        return;
    };
    let Ok(keys_v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let chat_base = v["chat_base_url"].as_str().unwrap_or("").trim().to_string();
    let chat_model = normalize_model(v["chat_model"].as_str().unwrap_or(""));
    let embed_base = v["embed_base_url"].as_str().unwrap_or("").trim().to_string();
    let embed_model = v["embed_model"].as_str().unwrap_or("").trim().to_string();
    let rerank_model = v["rerank_model"].as_str().unwrap_or("").trim().to_string();
    let chat_key = keys_v["chat_key"].as_str().unwrap_or("").trim().to_string();
    let embed_key = keys_v["embed_key"].as_str().unwrap_or("").trim().to_string();

    if !chat_key.is_empty() {
        *migrated = true;
        if same_gateway(&chat_base, DEFAULT_BASE_URL) && chat_model == DEFAULT_MODEL {
            keys.insert(ID_DEEPSEEK.to_string(), chat_key);
        } else if !chat_base.is_empty() && !chat_model.is_empty() {
            let id = push_custom(
                stored,
                keys,
                "m-migrated-research",
                ModelKind::Llm,
                "custom",
                &chat_base,
                &chat_model,
                ModelCaps {
                    text: true,
                    image: true,
                    ..Default::default()
                },
                &chat_key,
            );
            stored.role_models.insert(Role::Research, Some(id));
        }
    }
    if !embed_key.is_empty() {
        if !embed_base.is_empty() && !embed_model.is_empty() {
            if same_gateway(&embed_base, DEFAULT_SILICON_BASE) && embed_model == DEFAULT_EMBED_MODEL {
                keys.insert(ID_BGE_M3.to_string(), embed_key.clone());
            } else {
                let id = push_custom(
                    stored,
                    keys,
                    "m-migrated-embed",
                    ModelKind::Embedding,
                    "custom",
                    &embed_base,
                    &embed_model,
                    ModelCaps {
                        text: true,
                        ..Default::default()
                    },
                    &embed_key,
                );
                stored.role_models.insert(Role::ResearchEmbedding, Some(id));
            }
        }
        if !rerank_model.is_empty() {
            if same_gateway(&embed_base, DEFAULT_SILICON_BASE)
                && rerank_model == DEFAULT_RERANK_MODEL
            {
                keys.insert(ID_BGE_RERANK.to_string(), embed_key.clone());
            } else {
                let id = push_custom(
                    stored,
                    keys,
                    "m-migrated-rerank",
                    ModelKind::Rerank,
                    "custom",
                    &embed_base,
                    &rerank_model,
                    ModelCaps {
                        text: true,
                        ..Default::default()
                    },
                    &embed_key,
                );
                stored.role_models.insert(Role::ResearchRerank, Some(id));
            }
        }
    }
}

fn migrate_interview(
    dir: PathBuf,
    stored: &mut StoredConfig,
    keys: &mut KeysMap,
    migrated: &mut bool,
) {
    let text = match fs::read_to_string(dir.join("interview_models.json")) {
        Ok(t) => t,
        Err(_) => return,
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return;
    };
    let Some(bytes) = crate::secret::open(&dir.join("interview_key.bin")).ok().flatten() else {
        return;
    };
    let Ok(keys_v) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let targets = [
        (
            Role::InterviewCoordinator,
            "coordinator",
            ID_QWEN_OMNI,
            DEFAULT_DASHSCOPE_BASE,
            DEFAULT_QWEN_OMNI,
            "m-migrated-interview-coordinator",
            ModelCaps {
                text: true,
                image: true,
                audio: true,
                ..Default::default()
            },
        ),
        (
            Role::InterviewAnswerer,
            "answerer",
            ID_DEEPSEEK,
            DEFAULT_BASE_URL,
            DEFAULT_MODEL,
            "m-migrated-interview-answerer",
            ModelCaps {
                text: true,
                image: true,
                ..Default::default()
            },
        ),
    ];
    for (role, field, default_id, default_base, default_model, custom_id, caps) in targets {
        let Some(entry) = v.get(field) else { continue };
        let base = entry
            .get("baseUrl")
            .or_else(|| entry.get("base_url"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let model = entry
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let key = keys_v
            .get(field)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        if base.is_empty() || model.is_empty() || key.is_empty() {
            continue;
        }
        *migrated = true;
        if same_gateway(base, default_base) && model == default_model {
            keys.insert(default_id.to_string(), key.to_string());
        } else {
            let id = push_custom(
                stored,
                keys,
                custom_id,
                ModelKind::Llm,
                "custom",
                base,
                model,
                caps,
                key,
            );
            stored.role_models.insert(role, Some(id));
        }
    }
}

fn next_model_id(stored: &StoredConfig) -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let base = format!("m-{ms:x}");
    if !stored.models.iter().any(|m| m.id == base) {
        return base;
    }
    let mut n = 1;
    loop {
        let id = format!("{base}-{n}");
        if !stored.models.iter().any(|m| m.id == id) {
            return id;
        }
        n += 1;
    }
}

fn caps_labels(caps: &[&'static str]) -> String {
    caps.iter()
        .map(|c| match *c {
            "text" => "文字",
            "image" => "图片",
            "audio" => "语音",
            "video" => "视频",
            other => other,
        })
        .collect::<Vec<_>>()
        .join("、")
}

enum RoleProblem {
    NotAssigned,
    ModelMissing,
    WrongKind(ModelKind),
    MissingKey,
    MissingCaps(Vec<&'static str>),
}

impl RoleProblem {
    fn missing_caps(&self) -> Vec<&'static str> {
        match self {
            RoleProblem::MissingCaps(v) => v.clone(),
            _ => Vec::new(),
        }
    }

    fn describe(&self, role: Role) -> String {
        match self {
            RoleProblem::NotAssigned => format!("未为{}选择模型", role.label()),
            RoleProblem::ModelMissing => {
                format!("{}引用的模型不存在（可能已移除），请重新选择", role.label())
            }
            RoleProblem::WrongKind(k) => format!(
                "{}需要{}模型，当前选择的是{}模型",
                role.label(),
                role.kind().label(),
                k.label()
            ),
            RoleProblem::MissingKey => {
                format!("{}引用的模型尚未填入 API Key", role.label())
            }
            RoleProblem::MissingCaps(caps) => {
                format!("{}的模型缺少{}能力", role.label(), caps_labels(caps))
            }
        }
    }
}

fn effective_id(stored: &StoredConfig, shared: &SharedLlmSet, role: Role) -> Option<String> {
    if let Some(pair) = role.pair() {
        let sh = shared.get(pair);
        if sh.enabled && role != sh.source {
            return stored.role_models.get(&sh.source).cloned().flatten();
        }
    }
    stored.role_models.get(&role).cloned().flatten()
}

fn check_role(
    stored: &StoredConfig,
    keys: &KeysMap,
    role: Role,
) -> std::result::Result<ResolvedModel, RoleProblem> {
    let shared = stored.shared();
    let Some(id) = effective_id(stored, &shared, role) else {
        return Err(RoleProblem::NotAssigned);
    };
    let Some(model) = stored.models.iter().find(|m| m.id == id) else {
        return Err(RoleProblem::ModelMissing);
    };
    if model.kind != role.kind() {
        return Err(RoleProblem::WrongKind(model.kind));
    }
    let missing = role.missing_caps(&model.caps);
    if !missing.is_empty() {
        return Err(RoleProblem::MissingCaps(missing));
    }
    let key = keys.get(&id).cloned().unwrap_or_default();
    if key.trim().is_empty() {
        return Err(RoleProblem::MissingKey);
    }
    let context_window = if model.context_window > 0 {
        model.context_window
    } else {
        default_context_window(model.kind, &model.provider, &model.model_id)
    };
    Ok(ResolvedModel {
        provider: model.provider.clone(),
        base_url: model.base_url.clone(),
        model_id: model.model_id.clone(),
        api_key: key.trim().to_string(),
        caps: model.caps,
        context_window,
    })
}

fn resolve_role_in(stored: &StoredConfig, keys: &KeysMap, role: Role) -> Result<ResolvedModel> {
    check_role(stored, keys, role).map_err(|problem| AppError::Config {
        agent: role.agent(),
        message: format!("{}：{}", role.label(), problem.describe(role)),
    })
}

fn model_view(
    model: &AiModelEntry,
    keys: &KeysMap,
    stored: &StoredConfig,
    shared: &SharedLlmSet,
) -> AiModelView {
    let key = keys.get(&model.id).cloned().unwrap_or_default();
    let mut used_by = Vec::new();
    for role in Role::ALL {
        if effective_id(stored, shared, role).as_deref() == Some(model.id.as_str()) {
            used_by.push(role);
        }
    }
    AiModelView {
        id: model.id.clone(),
        kind: model.kind,
        builtin: model.builtin,
        provider: model.provider.clone(),
        provider_name: crate::ai_presets::provider_name(&model.provider),
        base_url: model.base_url.clone(),
        key_url: crate::ai_presets::key_url(&model.provider),
        model_id: model.model_id.clone(),
        display_name: model.display_name.clone(),
        key_masked: mask_key(&key),
        has_key: !key.trim().is_empty(),
        caps: model.caps,
        context_window: if model.context_window > 0 {
            model.context_window
        } else {
            default_context_window(model.kind, &model.provider, &model.model_id)
        },
        tested_at: model.tested_at.clone(),
        created_at: model.created_at.clone(),
        used_by,
    }
}

/// 网关是否接受思考字段：读盘上记录的结论（按网关区分）
pub(crate) fn stored_thinking_support(base_url: &str) -> Option<bool> {
    let store = AiStore::new();
    let (stored, _) = store.load_state().ok()?;
    let gateway = if stored.thinking_gateway.trim().is_empty() {
        stored.base_url.clone()
    } else {
        stored.thinking_gateway.clone()
    };
    if !same_gateway(&gateway, base_url) {
        return None;
    }
    stored.thinking_supported
}

pub(crate) fn record_thinking_support(base_url: &str, supported: bool) {
    let store = AiStore::new();
    if let Err(e) = store.save_thinking_support(base_url, supported) {
        crate::diag::log("ai", &format!("thinking.support 落盘失败: {e}"));
    }
}

pub fn newest_account_models(data: &Path, kind: AgentKind) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(data.join("accounts")).ok()?.flatten() {
        let dir = entry.path().join("models").join(kind.dir_name());
        let Ok(modified) = std::fs::metadata(&dir).and_then(|m| m.modified()) else {
            continue;
        };
        if best.as_ref().map(|(t, _)| modified > *t).unwrap_or(true) {
            best = Some((modified, dir));
        }
    }
    best.map(|(_, dir)| dir)
}

fn same_gateway(a: &str, b: &str) -> bool {
    normalize_base(a) == normalize_base(b)
}

pub(crate) fn normalize_base(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    while s.ends_with('/') {
        s.pop();
    }
    s
}

fn normalize_model(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "deepseek-chat" {
        return DEFAULT_MODEL.to_string();
    }
    trimmed.to_string()
}

fn unshuffled(buffered: &[u8]) -> Result<Vec<u8>> {
    let perm = permutation(buffered.len())?;
    let mut out = vec![0u8; buffered.len()];
    for (i, &dst) in perm.iter().enumerate() {
        out[dst] = buffered[i];
    }
    Ok(out)
}

fn permutation(n: usize) -> Result<Vec<usize>> {
    let seed_key = seed_key()?;
    let mut hasher = Sha256::new();
    hasher.update(seed_key);
    hasher.update(b"qq.ak.v1");
    hasher.update((n as u64).to_be_bytes());
    let digest = hasher.finalize();
    let mut seed = u64::from_be_bytes(
        digest[..8]
            .try_into()
            .map_err(|_| AppError::Store("派生 AK 置换种子失败".into()))?,
    );
    if seed == 0 {
        seed = 0x9E37_79B9_7F4A_7C15;
    }
    let mut perm: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed % (i as u64 + 1)) as usize;
        perm.swap(i, j);
    }
    Ok(perm)
}

#[cfg(target_os = "android")]
fn seed_key() -> Result<[u8; 32]> {
    crate::secret::dek()
}

#[cfg(not(target_os = "android"))]
fn seed_key() -> Result<[u8; 32]> {
    Ok([0u8; 32])
}

fn mask_key(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return String::new();
    }
    if key.chars().count() <= 10 {
        return "****".to_string();
    }
    let head: String = key.chars().take(6).collect();
    let tail: String = key
        .chars()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}****{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qq-ai-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn thinking_level_roundtrip() {
        assert_eq!(ThinkingLevel::parse("off").unwrap(), ThinkingLevel::Off);
        assert_eq!(ThinkingLevel::parse("low").unwrap(), ThinkingLevel::Low);
        assert_eq!(ThinkingLevel::parse("MEDIUM").unwrap(), ThinkingLevel::Medium);
        assert_eq!(ThinkingLevel::parse("high").unwrap(), ThinkingLevel::High);
        assert!(ThinkingLevel::parse("on").is_err());
        assert_eq!(ThinkingLevel::default(), ThinkingLevel::Medium);
    }

    #[test]
    fn seeds_default_library_and_roles() {
        let dir = temp_dir("seed");
        let store = AiStore::at(&dir);
        let view = store.view().unwrap();
        assert_eq!(view.models.len(), 4);
        assert!(view.models.iter().all(|m| m.builtin));
        assert!(!view.configured);
        assert_eq!(view.role_models.len(), Role::ALL.len());
        assert_eq!(
            view.role_status.get(&Role::SolverControl).unwrap().effective.as_deref(),
            Some(ID_DEEPSEEK)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_llm_rejects_model_missing_pair_caps() {
        let dir = temp_dir("shared");
        let store = AiStore::at(&dir);
        store.set_model_key(ID_DEEPSEEK, "sk-test-0123456789", ModelCaps {
            text: true,
            image: true,
            ..Default::default()
        }).unwrap();
        store.set_model_key(ID_QWEN_OMNI, "sk-test-0123456789", ModelCaps {
            text: true,
            image: true,
            audio: true,
            ..Default::default()
        }).unwrap();
        // 双方各自可配置
        assert!(store.resolve_role(Role::InterviewCoordinator).is_ok());
        assert!(store.resolve_role(Role::InterviewAnswerer).is_ok());
        // 把面试者绑定到缺少语音的 DeepSeek 后，共用来源不能切到面试者
        store.assign_role(Role::InterviewAnswerer, Some(ID_DEEPSEEK.into())).unwrap_err();
        // 关闭共用后可以独立绑定
        store.save_shared_llm(AgentPair::Interview, false, None).unwrap();
        store.assign_role(Role::InterviewAnswerer, Some(ID_DEEPSEEK.into())).unwrap();
        assert!(store.resolve_role(Role::InterviewAnswerer).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_model_cannot_be_removed() {
        let dir = temp_dir("remove");
        let store = AiStore::at(&dir);
        assert!(store.remove_model(ID_DEEPSEEK).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
