use serde_json::{json, Value};

use crate::context::insights::projection::ToolRecord;

pub fn str_of<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return s;
            }
        }
    }
    ""
}

fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

fn text_of_result(result: &Value, key: &str) -> String {
    result
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn op_of(seq: u64, path: &str, kind: &str, tool: &str, ok: bool) -> Value {
    json!({
        "seq": seq,
        "path": path,
        "kind": kind,
        "tool": tool,
        "err": !ok,
        "added": 0,
        "removed": 0,
    })
}

fn patch_ops(record: &ToolRecord, seq_base: u64) -> Vec<Value> {
    let input = str_of(&record.args, &["input"]);
    if input.is_empty() {
        return Vec::new();
    }
    let ok = record.result.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let mut out = Vec::new();
    let mut current_path = String::new();
    let mut added = 0u64;
    let mut removed = 0u64;
    let flush = |path: &str, added: &mut u64, removed: &mut u64, out: &mut Vec<Value>| {
        if path.is_empty() {
            return;
        }
        let seq = seq_base + out.len() as u64;
        let mut op = op_of(seq, path, "write", "apply_patch", ok);
        op["added"] = json!(*added);
        op["removed"] = json!(*removed);
        out.push(op);
        *added = 0;
        *removed = 0;
    };
    for line in input.lines() {
        if let Some(rest) = line.strip_prefix("*** Add File:") {
            flush(&current_path, &mut added, &mut removed, &mut out);
            current_path = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Update File:") {
            flush(&current_path, &mut added, &mut removed, &mut out);
            current_path = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Delete File:") {
            flush(&current_path, &mut added, &mut removed, &mut out);
            current_path = rest.trim().to_string();
            continue;
        }
        if line.starts_with("***") {
            flush(&current_path, &mut added, &mut removed, &mut out);
            current_path.clear();
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    flush(&current_path, &mut added, &mut removed, &mut out);
    out
}

pub fn build_file_ops(tools: &[ToolRecord], session_id: &str) -> Value {
    let mut ops: Vec<Value> = Vec::new();
    for record in tools {
        let ok = record.result.get("ok").and_then(Value::as_bool).unwrap_or(true);
        let seq = (record.index + 1) as u64;
        match record.name.as_str() {
            "read_file" => {
                let path = str_of(&record.args, &["file_path", "path"]);
                if path.is_empty() {
                    continue;
                }
                let content = text_of_result(&record.result, "content");
                let start = record.args.get("offset").and_then(Value::as_u64).unwrap_or(1);
                let count = record
                    .args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or_else(|| line_count(&content) as u64);
                let mut op = op_of(seq, path, "read", "read_file", ok);
                op["read"] = json!({ "start": start, "count": count });
                ops.push(op);
            }
            "read_paper" => {
                let path = str_of(&record.args, &["paper_id", "paperId", "doc_id", "id", "title"]);
                if path.is_empty() {
                    continue;
                }
                let mut op = op_of(seq, path, "read", "read_paper", ok);
                op["detail"] = json!(str_of(&record.args, &["locator", "section"]));
                ops.push(op);
            }
            "list_files" | "search_files" => {
                let path = {
                    let p = str_of(&record.args, &["path", "dir", "file_path"]);
                    if p.is_empty() { "." } else { p }
                };
                let content = text_of_result(&record.result, "content");
                let mut op = op_of(seq, path, "search", &record.name, ok);
                op["hits"] = json!(line_count(&content));
                ops.push(op);
            }
            "apply_patch" => {
                ops.extend(patch_ops(record, seq * 1000));
            }
            "write_file" | "write_outline" | "write_section" | "export_paper" => {
                let path = str_of(&record.args, &["file_path", "path", "filename", "name"]);
                if path.is_empty() {
                    continue;
                }
                let content = str_of(&record.args, &["content", "text", "markdown"]);
                let mut op = op_of(seq, path, "write", &record.name, ok);
                op["added"] = json!(line_count(content));
                ops.push(op);
            }
            "key_update" => {
                let note = str_of(&record.args, &["note"]);
                if note.is_empty() {
                    continue;
                }
                let content = str_of(&record.args, &["content", "text"]);
                let mut op = op_of(seq, &format!(".key/{note}.md"), "write", "key_update", ok);
                op["added"] = json!(line_count(content));
                ops.push(op);
            }
            "markdown_to_docx" | "render_html_png" | "pack_data" | "pack_repro" => {
                let files = record.result.get("files").and_then(Value::as_array);
                let path = str_of(&record.args, &["path", "output", "out", "name", "filename"]);
                if let Some(list) = files {
                    for (i, file) in list.iter().enumerate() {
                        let p = file.as_str().unwrap_or("").to_string();
                        if p.is_empty() {
                            continue;
                        }
                        let mut op = op_of(seq * 1000 + i as u64, &p, "write", &record.name, ok);
                        if p.contains('.') {
                            let ext = p.rsplit('.').next().unwrap_or("");
                            if ["png", "jpg", "jpeg", "svg", "webp"].contains(&ext) {
                                op["detail"] = json!("image");
                            }
                        }
                        ops.push(op);
                    }
                } else if !path.is_empty() {
                    let mut op = op_of(seq, path, "write", &record.name, ok);
                    op["detail"] = json!(record.name);
                    ops.push(op);
                }
            }
            _ => {}
        }
    }
    let mut totals = serde_json::Map::new();
    for key in ["read", "write", "search", "image"] {
        totals.insert(key.to_string(), json!({ "ops": 0, "added": 0, "removed": 0 }));
    }
    for op in &ops {
        let kind = op["kind"].as_str().unwrap_or("read");
        let entry = totals.entry(kind.to_string()).or_insert(json!({ "ops": 0, "added": 0, "removed": 0 }));
        let n = entry["ops"].as_u64().unwrap_or(0) + 1;
        let added = entry["added"].as_u64().unwrap_or(0) + op["added"].as_u64().unwrap_or(0);
        let removed = entry["removed"].as_u64().unwrap_or(0) + op["removed"].as_u64().unwrap_or(0);
        *entry = json!({ "ops": n, "added": added, "removed": removed });
    }
    json!({
        "sessionId": session_id,
        "available": !ops.is_empty(),
        "ops": ops,
        "totals": Value::Object(totals),
    })
}
