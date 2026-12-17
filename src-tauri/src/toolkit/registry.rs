//! 工具注册表：登记所有工具，按能力与开关裁剪下发。

use std::future::Future;
use std::pin::Pin;

use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentKind {
    Solver,
    Research,
    Interview,
}

#[derive(Clone, Copy)]
pub struct Needs {
    pub app: bool,
    pub client: bool,
    pub task_dir: bool,
    pub android: bool,
}

impl Needs {
    pub const FILE: Self = Self {
        app: false,
        client: false,
        task_dir: true,
        android: true,
    };
    pub const PAGE: Self = Self {
        app: true,
        client: false,
        task_dir: false,
        android: false,
    };
    pub const DESKTOP_ONLY: Self = Self {
        app: false,
        client: false,
        task_dir: true,
        android: false,
    };
}

/// 调用方当前具备的能力，用来裁掉用不了的俏具
pub struct Caps {
    pub has_app: bool,
    pub has_client: bool,
    pub has_work: bool,
    pub android: bool,
}

impl Caps {
    pub fn desktop() -> Self {
        Self {
            has_app: false,
            has_client: false,
            has_work: false,
            android: false,
        }
    }
}

pub type AsyncRunner = for<'a, 'b> fn(
    &'a ToolHost<'b>,
    &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>>;

pub struct ToolDesc {
    pub name: &'static str,
    pub group: &'static str,
    pub definition: fn() -> serde_json::Value,
    pub run: Option<fn(&ToolHost, &serde_json::Value) -> crate::error::Result<Outcome>>,
    pub run_async: Option<AsyncRunner>,
    pub needs: Needs,
}

pub static REGISTRY: &[ToolDesc] = &[
    crate::toolkit::tools::read_file::DESC,
    crate::toolkit::tools::list_files::DESC,
    crate::toolkit::tools::apply_patch::DESC,
    crate::toolkit::tools::update_plan::DESC,
    crate::toolkit::tools::shell::DESC,
    crate::toolkit::tools::render_html_png::DESC,
    crate::toolkit::tools::code_shot::DESC,
    crate::toolkit::tools::markdown_to_docx::DESC,
    crate::toolkit::tools::web_search::DESC,
    crate::toolkit::tools::web_open::DESC,
    crate::toolkit::tools::web_read::DESC,
    crate::toolkit::tools::web_fetch::DESC,
    crate::toolkit::tools::web_grab::DESC,
    crate::toolkit::tools::web_click::DESC,
    crate::toolkit::tools::web_type::DESC,
    crate::toolkit::tools::web_wait::DESC,
];

fn usable(desc: &ToolDesc, caps: &Caps) -> bool {
    if caps.android && !desc.needs.android {
        return false;
    }
    if desc.needs.app && !caps.has_app {
        return false;
    }
    if desc.needs.client && !caps.has_client {
        return false;
    }
    if desc.needs.task_dir && !caps.has_work {
        return false;
    }
    true
}

/// 该助手的默认开关：面试全关，其余全开（update_plan 仅科研默认开）
pub fn default_enabled(agent: AgentKind, name: &str) -> bool {
    match agent {
        AgentKind::Interview => false,
        AgentKind::Solver => name != "update_plan",
        AgentKind::Research => true,
    }
}

pub fn definitions(
    agent: AgentKind,
    enabled: Option<&[String]>,
    caps: &Caps,
) -> Vec<serde_json::Value> {
    REGISTRY
        .iter()
        .filter(|desc| usable(desc, caps))
        .filter(|desc| match enabled {
            Some(list) => list.iter().any(|name| name == desc.name),
            None => default_enabled(agent, desc.name),
        })
        .map(|desc| (desc.definition)())
        .collect()
}

/// 同步工具入口；异步工具（shell）走 [`run_async`]
pub fn run(
    host: &ToolHost,
    name: &str,
    args: &serde_json::Value,
) -> crate::error::Result<Outcome> {
    let desc = find(name)?;
    let runner = desc.run.ok_or_else(|| {
        crate::error::AppError::Api(format!("{name} 是异步工具，请走 run_async"))
    })?;
    let started = crate::diag::now_ms();
    let result = runner(host, args);
    log(name, started, &result);
    result
}

pub async fn run_async(
    host: &ToolHost<'_>,
    name: &str,
    args: &serde_json::Value,
) -> crate::error::Result<Outcome> {
    let desc = find(name)?;
    let started = crate::diag::now_ms();
    let result = if let Some(runner) = desc.run {
        runner(host, args)
    } else if let Some(runner) = desc.run_async {
        runner(host, args).await
    } else {
        Err(crate::error::AppError::Api(format!("{name} 没有执行器")))
    };
    log(name, started, &result);
    result
}

fn find(name: &str) -> crate::error::Result<&'static ToolDesc> {
    REGISTRY
        .iter()
        .find(|desc| desc.name == name)
        .ok_or_else(|| crate::error::AppError::Api(format!("未注册的工具：{name}")))
}

fn log(name: &str, started: i64, result: &crate::error::Result<Outcome>) {
    crate::diag::log(
        "toolkit",
        &format!(
            "[toolkit] {name} {}ms{}",
            crate::diag::now_ms() - started,
            match result {
                Ok(_) => String::new(),
                Err(err) => format!(" 失败：{err}"),
            }
        ),
    );
}
