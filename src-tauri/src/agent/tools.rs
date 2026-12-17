//! 做题侧工具适配层：工具本体都在工具箱，这里只声明给模型并转换回执/产物。

use crate::error::{AppError, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 产物的种类，提交层按它决定走哪条上传通道
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactKind {
    Docx,
    Png,
    /// 源码文件：永远不是「最终交付物」，由输出口打包上传
    Source,
}

impl ArtifactKind {
    /// 报错文案里用的中文名
    pub fn label(self) -> &'static str {
        match self {
            ArtifactKind::Docx => "Word 文档",
            ArtifactKind::Png => "图片",
            ArtifactKind::Source => "源码文件",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Artifact {
    pub kind: ArtifactKind,
    pub path: PathBuf,
    /// 中间产物（源码等）：它们要等最终 Word/截图产出，不能提前关闭工具循环。
    pub provisional: bool,
}

/// 一次工具调用的结果：`content` 会原样回填给模型，artifacts 留给提交层
pub struct ToolOutcome {
    pub content: String,
    pub artifacts: Vec<Artifact>,
}

/// 做题侧工具适配：产物目录由调用传入；工具开关随配置缓存
pub struct ToolBox {
    solver_toggles: Option<Vec<String>>,
}

impl ToolBox {
    pub fn new() -> Self {
        Self { solver_toggles: None }
    }

    pub fn with_toggles(toggles: Option<Vec<String>>) -> Self {
        Self {
            solver_toggles: toggles,
        }
    }

    /// 做题助手可见的工具：按工具箱注册表声明，再按开关与桌面/移动能力裁剪
    pub fn definitions_all(&self) -> Vec<Value> {
        let caps = crate::toolkit::registry::Caps {
            has_app: false,
            has_client: false,
            has_work: true,
            android: crate::host::is_android(),
        };
        crate::toolkit::registry::definitions(
            crate::toolkit::registry::AgentKind::Solver,
            self.solver_toggles.as_deref(),
            &caps,
        )
    }

    /// 执行一个工具。`arguments` 是模型给的 JSON 文本（可能为空串）；
    /// `task_dir` 是本次任务的产物目录，由输入口（作业/问卷/随堂练习）决定。
    pub async fn run(&self, name: &str, arguments: &str, task_dir: &Path) -> Result<ToolOutcome> {
        let args: Value = if arguments.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(arguments)
                .map_err(|e| AppError::Api(format!("工具 {name} 的参数不是合法 JSON: {e}")))?
        };
        let host = crate::toolkit::ToolHost {
            app: None,
            client: None,
            task_dir: Some(task_dir.to_path_buf()),
        };
        let outcome = crate::toolkit::registry::run_async(&host, name, &args).await?;
        Ok(toolkit_outcome(name, outcome))
    }
}

fn toolkit_outcome(name: &str, outcome: crate::toolkit::Outcome) -> ToolOutcome {
    let (kind, provisional) = match name {
        "markdown_to_docx" => (ArtifactKind::Docx, false),
        "code_shot" | "render_html_png" => (ArtifactKind::Png, false),
        "apply_patch" => (ArtifactKind::Source, true),
        _ => {
            return ToolOutcome {
                content: outcome.text,
                artifacts: Vec::new(),
            };
        }
    };
    ToolOutcome {
        content: outcome.text,
        artifacts: outcome
            .artifacts
            .into_iter()
            .map(|path| Artifact {
                kind,
                path,
                provisional,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool_names() -> Vec<String> {
        ToolBox::new()
            .definitions_all()
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn solver_tools_come_from_toolkit() {
        let names = tool_names();
        for expected in [
            "read_file",
            "list_files",
            "apply_patch",
            "shell",
            "render_html_png",
            "code_shot",
            "markdown_to_docx",
            "web_search",
            "web_open",
            "web_read",
            "web_fetch",
            "web_grab",
        ] {
            assert!(names.iter().any(|n| n == expected), "缺少工具 {expected}: {names:?}");
        }
        for removed in ["write_file", "run_command", "terminal_session", "web_extract"] {
            assert!(
                !names.iter().any(|n| n == removed),
                "旧工具 {removed} 不应再声明: {names:?}"
            );
        }
        assert!(!names.iter().any(|n| n == "update_plan"));
        assert!(!names.iter().any(|n| n == "web_click"));
    }

    #[test]
    fn apply_patch_artifacts_are_provisional_sources() {
        let dir = std::env::temp_dir().join("qingqian-toolbox-apply-patch");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建临时目录失败");
        let args = json!({
            "input": "*** Begin Patch\n*** Add File: main.py\n+print(1)\n*** End Patch"
        })
        .to_string();
        let outcome = tauri::async_runtime::block_on(ToolBox::new().run(
            "apply_patch",
            &args,
            &dir,
        ))
        .expect("apply_patch 应成功");
        assert_eq!(outcome.artifacts.len(), 1);
        assert_eq!(outcome.artifacts[0].kind, ArtifactKind::Source);
        assert!(outcome.artifacts[0].provisional);
        assert_eq!(
            std::fs::read_to_string(dir.join("main.py"))
                .unwrap()
                .trim(),
            "print(1)"
        );
        let receipt: Value = serde_json::from_str(&outcome.content).expect("回执应为 JSON");
        assert_eq!(receipt["ok"], json!(true));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn web_tools_are_wired() {
        let dir = std::env::temp_dir().join("qingqian-agent-web-test");
        let _ = std::fs::create_dir_all(&dir);

        let err = match tauri::async_runtime::block_on(ToolBox::new().run(
            "web_search",
            "{}",
            &dir,
        )) {
            Ok(_) => panic!("缺 query 必须报错"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(text.contains("缺少参数"), "应当由 web 模块拦下: {text}");
        assert!(!text.contains("未注册"), "说明没接上工具箱: {text}");

        let err = match tauri::async_runtime::block_on(ToolBox::new().run(
            "web_open",
            r#"{"url":"http://127.0.0.1:8080/x"}"#,
            &dir,
        )) {
            Ok(_) => panic!("非 80/443 端口必须报错"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(text.contains("80/443"), "应当命中端口规则: {text}");
        assert!(!text.contains("未注册"), "说明没接上工具箱: {text}");
    }

    #[test]
    fn unknown_tool_is_rejected() {
        let dir = std::env::temp_dir().join("qingqian-agent-test");
        let err = match tauri::async_runtime::block_on(ToolBox::new().run("rm_rf", "{}", &dir)) {
            Ok(_) => panic!("未知工具必须报错，实际执行成功"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("未注册的工具"), "{err}");
    }
}
