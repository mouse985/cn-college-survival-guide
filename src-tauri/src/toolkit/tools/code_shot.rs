//! 工程证据截图：源码截图 + 真实终端运行截图 + 前端页面预览 + 本次运行产生的图表。

use std::future::Future;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;
use crate::toolkit::runs::RunRecord;

pub const NAME: &str = "code_shot";

const CODE_SHOT_WIDTH: u32 = 1080;
const TERMINAL_PAGE_HEIGHT: u32 = 6000;

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "convert",
    definition,
    run: None,
    run_async: Some(run_async),
    needs: Needs::DESKTOP_ONLY,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "给代码题/工程题生成截图：把工作区里的源码文件渲染成编辑器风格代码截图，并用 shell 的真实运行记录生成终端运行结果截图（不需要也不允许手抄运行输出）。参数只传 file_path；终端取最近一次 shell 运行，也可用 run_id 指定。源码是 .html/.htm 时还会加载工作区真实页面渲染预览图；本次运行新产生的图表 PNG 会一并列入回执。回执 roles 标明每张图的角色（code/terminal/preview/figure），markdown 字段可直接粘贴。",
            "parameters": {
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "工作区内的源码相对路径（如 main.py、frontend/index.html）"
                    },
                    "run_id": {
                        "type": "string",
                        "description": "指定用哪次 shell 运行记录渲染终端，省略取最近一次"
                    }
                },
                "required": ["file_path"]
            }
        }
    })
}

pub fn run_async<'a, 'b>(
    host: &'a ToolHost<'b>,
    args: &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>> {
    Box::pin(async move { run_inner(host, args).await })
}

async fn run_inner(
    host: &ToolHost<'_>,
    args: &serde_json::Value,
) -> crate::error::Result<Outcome> {
    let dir = host.work_dir()?.clone();
    let raw_path = args
        .get("file_path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let source = resolve_source(&dir, raw_path)?;
    let code = std::fs::read_to_string(&source)
        .map_err(|e| AppError::Api(format!("读取源码 {raw_path} 失败：{e}")))?;
    if code.trim().is_empty() {
        return Err(AppError::Api(format!("源码文件是空的：{raw_path}")));
    }
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("main.py")
        .to_string();

    let requested = args
        .get("run_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let record = match requested {
        Some(id) => Some(crate::toolkit::runs::load(&dir, id)?),
        None => crate::toolkit::runs::latest(&dir)?,
    };

    let default_command = format!("python {file_name}");
    let default_cwd = dir.display().to_string();
    let shot = crate::tools::code_shot::build(&crate::tools::code_shot::ShotInput {
        file_name: &file_name,
        code: &code,
        output: record.as_ref().map(|r| r.stdout.as_str()).unwrap_or(""),
        error: record.as_ref().map(|r| r.stderr.as_str()).unwrap_or(""),
        command: record
            .as_ref()
            .map(|r| r.command.as_str())
            .unwrap_or(default_command.as_str()),
        cwd: record
            .as_ref()
            .map(|r| r.cwd.as_str())
            .unwrap_or(default_cwd.as_str()),
    });

    let is_html = source
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
        .unwrap_or(false);
    let has_terminal = record.is_some();
    clear_previous_shots(&dir);

    let code_out = dir.join("code-shot-code.png");
    let term_out = dir.join("code-shot-terminal.png");
    let preview_out = dir.join("code-shot-preview.png");
    let base = dir.clone();
    let preview_src = if is_html { Some(source.clone()) } else { None };
    let rendered = tauri::async_runtime::spawn_blocking(move || -> crate::error::Result<_> {
        let code_pages = crate::tools::image::render_html_pages(
            &shot.code,
            Some(&base),
            &code_out,
            CODE_SHOT_WIDTH,
            code_shot_page_height(CODE_SHOT_WIDTH),
        )?;
        let terminal_pages = if has_terminal {
            crate::tools::image::render_html_pages(
                &shot.terminal,
                Some(&base),
                &term_out,
                CODE_SHOT_WIDTH,
                TERMINAL_PAGE_HEIGHT,
            )?
        } else {
            Vec::new()
        };
        let preview_pages = match preview_src {
            Some(path) => crate::tools::image::render_file_pages(
                &path,
                &preview_out,
                CODE_SHOT_WIDTH,
                code_shot_page_height(CODE_SHOT_WIDTH),
            )?,
            None => Vec::new(),
        };
        Ok((code_pages, terminal_pages, preview_pages))
    })
    .await
    .map_err(|e| AppError::Io(format!("代码截图任务失败：{e}")))??;

    let paths = |reports: &[crate::tools::image::PngReport]| -> Vec<String> {
        reports.iter().map(|r| r.path.clone()).collect()
    };
    let code_paths = paths(&rendered.0);
    let terminal_paths = paths(&rendered.1);
    let preview_paths = paths(&rendered.2);
    let figures: Vec<String> = record
        .as_ref()
        .map(|r| {
            r.images
                .iter()
                .filter(|path| Path::new(path).is_file())
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let content = receipt(
        &code_paths,
        &terminal_paths,
        &preview_paths,
        &figures,
        record.as_ref(),
    );
    let mut outcome = Outcome::text(content);
    for path in code_paths
        .into_iter()
        .chain(terminal_paths)
        .chain(preview_paths)
        .chain(figures)
    {
        outcome.artifacts.push(PathBuf::from(path));
    }
    Ok(outcome)
}

fn resolve_source(dir: &Path, raw: &str) -> crate::error::Result<PathBuf> {
    if raw.is_empty() {
        return Err(AppError::Api(
            "code_shot 需要 file_path（工作区内的源码相对路径）".into(),
        ));
    }
    let rel = Path::new(raw);
    if rel.is_absolute()
        || rel
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(AppError::Api(format!(
            "code_shot 的 file_path 必须是工作区内的相对路径：{raw}"
        )));
    }
    let path = dir.join(rel);
    if !path.is_file() {
        return Err(AppError::Api(format!("源码文件不存在：{raw}")));
    }
    Ok(path)
}

fn code_shot_page_height(width: u32) -> u32 {
    width * 5 / 8
}

fn clear_previous_shots(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("code-shot-") && name.ends_with(".png") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn receipt(
    code: &[String],
    terminal: &[String],
    preview: &[String],
    figures: &[String],
    record: Option<&RunRecord>,
) -> String {
    let mut files: Vec<String> = Vec::new();
    let mut roles: Vec<serde_json::Value> = Vec::new();
    let mut markdown = String::new();
    let mut push_group = |role: &str, label: &str, list: &[String], with_index: bool| {
        for (i, path) in list.iter().enumerate() {
            files.push(path.clone());
            roles.push(serde_json::json!({
                "role": role,
                "page": i + 1,
                "file": path
            }));
            let shown = if with_index && list.len() > 1 {
                format!("{label}（{}/{}）", i + 1, list.len())
            } else {
                label.to_string()
            };
            markdown.push_str(&format!("![{shown}]({})\n\n", path.replace('\\', "/")));
        }
    };
    push_group("code", "代码", code, true);
    push_group("terminal", "运行结果", terminal, true);
    push_group("preview", "页面预览", preview, true);
    push_group("figure", "运行图表", figures, false);

    let mut value = serde_json::json!({
        "ok": true,
        "files": files,
        "roles": roles,
        "markdown": markdown.trim_end(),
        "pages": files.len(),
    });
    if let Some(record) = record {
        value["run"] = serde_json::json!({
            "run_id": record.run_id,
            "command": record.command,
            "exit_code": record.exit_code,
            "timed_out": record.timed_out,
        });
    } else {
        value["note"] = serde_json::json!(
            "尚无 shell 运行记录，未生成终端截图：先用 shell 真实运行代码，再调 code_shot。"
        );
    }
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_paths_outside_workspace() {
        let dir = std::env::temp_dir().join("qingqian-toolkit-codeshot");
        std::fs::create_dir_all(&dir).expect("建临时目录失败");
        for bad in ["../secret.py", "C:\\Windows\\win.ini", "/etc/passwd", ""] {
            let err = resolve_source(&dir, bad).expect_err("越界路径必须被拒绝");
            assert!(err.to_string().contains("相对路径") || err.to_string().contains("需要 file_path"));
        }
    }

    #[test]
    fn receipt_exposes_roles_and_forward_slash_paths() {
        let record = RunRecord {
            run_id: "run-1".into(),
            command: "python main.py".into(),
            cwd: "C:\\task".into(),
            exit_code: Some(0),
            timed_out: false,
            stdout: "ok".into(),
            stderr: String::new(),
            duration_ms: 10,
            truncated: false,
            images: Vec::new(),
        };
        let content = receipt(
            &["C:\\task\\code-shot-code-p1.png".to_string()],
            &["C:\\task\\code-shot-terminal-p1.png".to_string()],
            &[],
            &["C:\\task\\fig.png".to_string()],
            Some(&record),
        );
        let value: serde_json::Value = serde_json::from_str(&content).expect("回执应是 JSON");
        let roles = value["roles"].as_array().expect("缺少 roles");
        assert_eq!(roles.len(), 3);
        assert_eq!(roles[0]["role"], "code");
        assert_eq!(roles[1]["role"], "terminal");
        assert_eq!(roles[2]["role"], "figure");
        let markdown = value["markdown"].as_str().unwrap();
        assert!(markdown.contains("C:/task/code-shot-terminal-p1.png"));
    }
}
