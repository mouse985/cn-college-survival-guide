use serde_json::{json, Value};

use crate::context::insights::file_activity::str_of;
use crate::context::insights::projection::ToolRecord;

const COMMAND_TOOLS: [&str; 5] = [
    "shell",
    "run_command",
    "terminal_session",
    "terminal_run",
    "exec_command",
];

fn parse_exit_code(text: &str) -> Option<i64> {
    let idx = text.find("exit_code=")?;
    let rest = &text[idx + "exit_code=".len()..];
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

pub fn build_commands(tools: &[ToolRecord], session_id: &str) -> Value {
    let mut commands: Vec<Value> = Vec::new();
    let mut failed = 0u64;
    let mut total_ms = 0u64;
    for record in tools {
        if !COMMAND_TOOLS.contains(&record.name.as_str()) {
            continue;
        }
        let cmd = str_of(&record.args, &["cmd", "command", "script"]);
        let session = record.args.get("session_id").and_then(Value::as_i64);
        if cmd.is_empty() && session.is_none() {
            continue;
        }
        let ok = record.result.get("ok").and_then(Value::as_bool).unwrap_or(true);
        let content = record
            .result
            .get("content")
            .and_then(Value::as_str)
            .or_else(|| record.result.get("output").and_then(Value::as_str))
            .unwrap_or("");
        let exit = record
            .result
            .get("exit_code")
            .and_then(Value::as_i64)
            .or_else(|| parse_exit_code(content));
        let duration = record
            .result
            .get("duration_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        total_ms += duration;
        if !ok || exit.map(|code| code != 0).unwrap_or(false) {
            failed += 1;
        }
        let seq = (record.index + 1) as u64;
        let status = if ok && exit.map(|c| c == 0).unwrap_or(true) {
            "completed"
        } else {
            "failed"
        };
        let mut rec = json!({
            "seq": seq,
            "time": 0,
            "tool": record.name,
            "cmd": cmd,
            "start": 0,
            "status": status,
            "err": !ok || exit.map(|c| c != 0).unwrap_or(false),
            "outChars": content.chars().count(),
        });
        if let Some(exit) = exit {
            rec["exit"] = json!(exit);
        }
        let cwd = str_of(&record.args, &["workdir", "cwd"]);
        if !cwd.is_empty() {
            rec["cwd"] = json!(cwd);
        }
        if session.is_some() {
            rec["background"] = json!(true);
        }
        let timeout = record.args.get("timeout_ms").and_then(Value::as_u64);
        if let Some(timeout) = timeout {
            rec["timeoutMs"] = json!(timeout);
        }
        if record.name == "terminal_session" {
            rec["derived"] = json!(true);
        }
        commands.push(rec);
    }
    json!({
        "sessionId": session_id,
        "available": !commands.is_empty(),
        "commands": commands,
        "stats": {
            "runs": commands.len(),
            "failed": failed,
            "ms": total_ms,
            "bg": 0,
        },
        "programs": {},
    })
}
