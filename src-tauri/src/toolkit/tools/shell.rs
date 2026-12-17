//! 命令执行：一件 shell。默认一次性跑完；给 interactive 才建持久会话，
//! 之后传 session_id 就能续写和轮询。

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::SystemTime;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "shell";

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "command",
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
            "description": "执行命令。默认一次性跑完并返回真实输出（退出码、stdout、stderr），同时把命令与真实输出记入本题运行记录（回执里带 run_id），供 code_shot 生成终端截图；需要持续交互（装依赖、反复输入）时传 interactive=true 建持久会话，之后用返回的 session_id 续写；传 session_id 且 cmd 为空表示只取新输出。",
            "parameters": {
                "type": "object",
                "properties": {
                    "cmd": {
                        "type": "string",
                        "description": "要执行的命令；续会话时是写给终端的输入"
                    },
                    "session_id": {
                        "type": "integer",
                        "description": "继续哪个持久会话；省略表示不续会话"
                    },
                    "interactive": {
                        "type": "boolean",
                        "description": "是否需要持久会话，默认 false（一次性执行）"
                    },
                    "workdir": {
                        "type": "string",
                        "description": "工作目录，默认题目工作区"
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "description": "一次性执行的超时毫秒，默认 120000，上限 600000"
                    }
                },
                "required": ["cmd"]
            }
        }
    })
}

#[cfg(not(target_os = "android"))]
pub fn run_async<'a, 'b>(
    host: &'a ToolHost<'b>,
    args: &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>> {
    Box::pin(async move {
        let cmd = args
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();
        let workdir = workdir(host, args)?;

        if let Some(session) = args.get("session_id").and_then(|v| v.as_i64()) {
            use crate::terminal::unified_exec::unified_exec_sessions;
            let sessions = unified_exec_sessions();
            let id = crate::terminal::unified_exec::SessionId(session as i32);
            let output = if cmd.is_empty() {
                sessions.read(id).await
            } else {
                sessions.write_stdin(id, &format!("{cmd}\n")).await
            }
            .map_err(|err| AppError::LocalShell(err.to_string()))?;
            let mut text = output.output;
            if output.exited {
                text.push_str(&format!(
                    "\n（会话已退出，exit_code={}）",
                    output.exit_code.unwrap_or(-1)
                ));
            } else {
                text.push_str(&format!("\n（会话仍在运行，session_id={session}）"));
            }
            return Ok(Outcome::text(text));
        }

        let interactive = args
            .get("interactive")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if interactive {
            use crate::terminal::unified_exec::unified_exec_sessions;
            let sessions = unified_exec_sessions();
            let opened = sessions
                .open(workdir, crate::terminal::support::terminal_size::ai_session_size())
                .await
                .map_err(|err| AppError::LocalShell(err.to_string()))?;
            let session = opened.session_id.0;
            let output = sessions
                .write_stdin(opened.session_id, &format!("{cmd}\n"))
                .await
                .map_err(|err| AppError::LocalShell(err.to_string()))?;
            let mut text = format!("{}{}", opened.output.output, output.output);
            if output.exited {
                text.push_str(&format!(
                    "\n（会话已退出，exit_code={}）",
                    output.exit_code.unwrap_or(-1)
                ));
            } else {
                text.push_str(&format!("\n（会话仍在运行，session_id={session}）"));
            }
            return Ok(Outcome::text(text));
        }

        if cmd.is_empty() {
            return Err(AppError::Api("shell 需要 cmd".into()));
        }
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(120_000)
            .clamp(1_000, 600_000);
        let before = snapshot_images(&workdir);
        let mut writable_roots = vec![workdir.clone()];
        if let Ok(pyenv) = crate::tools::python_runner::env_dir() {
            writable_roots.push(pyenv.to_path_buf());
        }
        let output = crate::terminal::run(crate::terminal::RunRequest {
            command: cmd.clone(),
            cwd: workdir.clone(),
            timeout_ms,
            writable_roots,
        })
        .await
        .map_err(|err| AppError::LocalShell(err.to_string()))?;
        let truncated = output.stdout.truncated_after_lines.is_some()
            || output.stderr.truncated_after_lines.is_some();
        let images = new_images(&before, &snapshot_images(&workdir));
        let record = crate::toolkit::runs::RunRecord {
            run_id: String::new(),
            command: cmd,
            cwd: workdir.display().to_string(),
            exit_code: Some(output.exit_code),
            timed_out: output.timed_out,
            stdout: output.stdout.text.clone(),
            stderr: output.stderr.text.clone(),
            duration_ms: output.duration.as_millis() as u64,
            truncated,
            images,
        };
        let saved = crate::toolkit::runs::save(host.work_dir()?, record)?;
        let run_id = saved
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let mut text = String::new();
        if !output.stdout.text.is_empty() {
            text.push_str(&output.stdout.text);
        }
        if !output.stderr.text.is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("[stderr]\n");
            text.push_str(&output.stderr.text);
        }
        text.push_str(&format!(
            "\n（exit_code={}，耗时 {}ms{}，run_id={}）",
            output.exit_code,
            output.duration.as_millis(),
            if truncated { "，输出已截断" } else { "" },
            if run_id.is_empty() { "-" } else { &run_id }
        ));
        Ok(Outcome::text(text))
    })
}

#[cfg(target_os = "android")]
pub fn run_async<'a, 'b>(
    _host: &'a ToolHost<'b>,
    _args: &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>> {
    Box::pin(async move {
        Err(AppError::Platform("手机端不能执行命令".into()))
    })
}

fn snapshot_images(dir: &Path) -> BTreeMap<PathBuf, Option<SystemTime>> {
    let mut out = BTreeMap::new();
    collect_images(dir, 0, &mut out);
    out
}

fn collect_images(dir: &Path, level: usize, out: &mut BTreeMap<PathBuf, Option<SystemTime>>) {
    if level > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if name.starts_with('.')
                || starts_with_any(&name, &["node_modules", "target", "__pycache__", "render-"])
            {
                continue;
            }
            collect_images(&path, level + 1, out);
            continue;
        }
        let is_png = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("png"))
            .unwrap_or(false);
        if !is_png || name.starts_with("code-shot-") {
            continue;
        }
        let modified = entry.metadata().and_then(|meta| meta.modified()).ok();
        out.insert(path, modified);
    }
}

fn new_images(
    before: &BTreeMap<PathBuf, Option<SystemTime>>,
    after: &BTreeMap<PathBuf, Option<SystemTime>>,
) -> Vec<String> {
    after
        .iter()
        .filter(|(path, modified)| before.get(*path) != Some(*modified))
        .map(|(path, _)| path.display().to_string())
        .collect()
}

fn starts_with_any(name: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| name.starts_with(prefix))
}

fn workdir(host: &ToolHost, args: &serde_json::Value) -> crate::error::Result<PathBuf> {
    match args.get("workdir").and_then(|v| v.as_str()) {
        Some(raw) if !raw.trim().is_empty() => {
            let path = PathBuf::from(raw.trim());
            if path.is_absolute() {
                if !path.is_dir() {
                    return Err(AppError::Api(format!("workdir 不存在：{raw}")));
                }
                Ok(path)
            } else {
                let full = host.work_dir()?.join(path);
                if !full.is_dir() {
                    return Err(AppError::Api(format!("workdir 不存在：{raw}")));
                }
                Ok(full)
            }
        }
        _ => Ok(host.work_dir()?.clone()),
    }
}
