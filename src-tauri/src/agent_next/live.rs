//! 真实模型 + 真实工具的主考入口
//!
//! 回放（[`super::solver::ReplaySolver`]）验证的是循环逻辑；主考验证的是交付：
//! 这里的模型、Python 运行时、无头浏览器、docx 生成全部走生产实现，
//! 不注入任何假响应、不缩短超时、不改交付要求。
//!
//! 模型配置读取顺序：
//! 1. 环境变量 `QINGQIAN_LIVE_KEY`（可配 `QINGQIAN_LIVE_BASE_URL` / `QINGQIAN_LIVE_MODEL`）；
//! 2. 桌面端已保存的配置（`%APPDATA%\com.qingqian.app`）。
//!
//! 两者都没有就报错，不回退到假数据。

use std::path::{Path, PathBuf};
use std::sync::Once;

use serde_json::Value;

use crate::agent::{AgentAnswer, Deliverable};
use crate::ai_store::{
    AiConfig, AiStore, DEFAULT_BASE_URL, DEFAULT_MODEL,
};
use crate::error::{AppError, Result};
use crate::models::StudentProfile;

use super::engine;
use super::solver::RealSolver;
use super::tooling::RealToolHost;

/// 真实作答环境：一进程一套，评测里按题目复用
pub struct LiveAgent {
    solver: RealSolver,
    tools: RealToolHost,
    student: StudentProfile,
    model: String,
    base_url: String,
}

impl LiveAgent {
    /// 构造真实环境；Python 运行时与诊断日志只初始化一次
    pub fn new() -> Result<Self> {
        init_runtime();
        let cfg = load_config()?;
        if cfg.solver_worker.api_key.trim().is_empty() {
            return Err(AppError::Api(
                "没有可用的模型配置：先在应用里配置模型，或设置 QINGQIAN_LIVE_KEY".into(),
            ));
        }
        let model = cfg.solver_worker.model_id.clone();
        let base_url = cfg.solver_worker.base_url.clone();
        let student = cfg.student.clone();
        let tools = RealToolHost::new(cfg.tool_toggles.solver.clone());
        Ok(Self {
            solver: RealSolver::new(&cfg.solver_worker, cfg.thinking_scopes)?,
            tools,
            student,
            model,
            base_url,
        })
    }

    pub fn describe(&self) -> String {
        format!(
            "model={} base_url={} student={}",
            self.model,
            self.base_url,
            if self.student.is_empty() {
                "未填"
            } else {
                "已填"
            }
        )
    }

    /// 跑一题：与生产调用同一入口，只是不经过平台的取题与提交
    pub async fn answer(
        &self,
        content: Value,
        deliverable: Deliverable,
        judge: &str,
        task_dir: &Path,
        qid: &str,
    ) -> Result<AgentAnswer> {
        engine::run(
            &self.solver,
            &self.tools,
            content,
            deliverable,
            judge,
            &self.student,
            task_dir,
            qid,
        )
        .await
    }
}

/// 建本题工作区；目录名必须是 `q-<id>`（工具层产物都落在这里）
pub fn prepare_case_dir(base: &Path, qid: &str) -> Result<PathBuf> {
    crate::tools::reset_question_dir(base, qid)
}

fn load_config() -> Result<AiConfig> {
    if let Ok(key) = std::env::var("QINGQIAN_LIVE_KEY") {
        if !key.trim().is_empty() {
            let model = crate::ai_store::ResolvedModel {
                provider: "custom".into(),
                api_key: key,
                base_url: env_or("QINGQIAN_LIVE_BASE_URL", DEFAULT_BASE_URL),
                model_id: env_or("QINGQIAN_LIVE_MODEL", DEFAULT_MODEL),
                caps: crate::ai_store::ModelCaps {
                    text: true,
                    image: true,
                    ..Default::default()
                },
                context_window: 1_000_000,
            };
            return Ok(AiConfig {
                solver_control: model.clone(),
                solver_worker: model,
                thinking_scopes: crate::ai_store::ThinkingScopes::default(),
                student: StudentProfile::default(),
                tool_toggles: crate::ai_store::ToolToggles::default(),
            });
        }
    }
    let data = std::env::var("APPDATA")
        .map(|base| PathBuf::from(base).join("com.qingqian.app"))
        .map_err(|_| {
            AppError::Api("读不到 APPDATA：请设置 QINGQIAN_LIVE_KEY 后再跑主考".into())
        })?;
    let dir = crate::ai_store::newest_account_models(&data, crate::models::AgentKind::Answer)
        .ok_or_else(|| {
            AppError::Api(format!(
                "桌面端还没有任何账号的模型配置（{}）：请先配置模型，或设置 QINGQIAN_LIVE_KEY",
                data.display()
            ))
        })?;
    AiStore::at(&dir).load()
}

fn env_or(name: &str, fallback: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// Python 运行时 + 诊断日志：两者都是进程级一次性初始化
fn init_runtime() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // 与旧智能体联调同一入口：资源目录由 CARGO_MANIFEST_DIR 推出
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("python");
        crate::tools::python_runner::init(
            root,
            std::env::temp_dir().join("qingqian-pyenv-live"),
        );
        let diag_dir = std::env::temp_dir().join("qingqian-live-diag");
        let _ = std::fs::create_dir_all(&diag_dir);
        if let Err(e) = crate::diag::init(&diag_dir) {
            eprintln!("[live] 诊断日志初始化失败: {e}");
        } else {
            println!("[live] 诊断日志: {}", diag_dir.join("study_diag.log").display());
        }
    });
}
