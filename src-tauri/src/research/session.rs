//! 研究会话的工程文件夹：`<数据目录>/project_data/<会话 id>/`
//!
//! 每个会话是一个独立、自包含的工程目录（会话之间上下文完全隔离）：
//!
//! ```text
//! project_data/<会话 id>/
//! ├── meta.json          标题 / 置顶 / 时间
//! ├── events.jsonl       事件流（回放与导出用，只追加）
//! ├── messages.jsonl     OpenAI 格式消息全文（续聊时重建上下文）
//! ├── pool.json          本会话的文献池快照（续聊恢复 + 研究面板数据源）
//! ├── workspace/         工程产物（Python / Lean 的源码、图表、数据）
//! ├── .key/              贯穿整个项目、永久保留的上下文（Markdown）
//! │   ├── research-design.md   研究设计（由科研助手自行设计，可热修改纠错）
//! │   ├── hypotheses.md        假设
//! │   ├── conclusions.md       论据与结论
//! │   └── insights.md         关键灵感
//! └── .refs/             参考文献源文件 + 全文知识库（R1/R2，见 knowledge/fulltext.rs）
//!     └── <文献编号>/    original.pdf|html + fulltext.md + source.json
//! ```
//!
//! `.key/` 里的笔记每次对话都会**完整**注入系统提示词，不参与上下文压缩。

use crate::error::{AppError, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 持久笔记清单：标识、中文名、文件名。
/// comparison（文献对比表）与 gaps（研究缺口）是 R3 的产出：精读全文后建表，
/// 缺口从表里来；顺序即系统提示词注入顺序（设计 → 对比 → 缺口 → 假设 → 结论 → 灵感）。
pub const KEY_NOTES: [(&str, &str, &str); 6] = [
    ("design", "研究设计", "research-design.md"),
    ("comparison", "文献对比表", "comparison.md"),
    ("gaps", "研究缺口", "gaps.md"),
    ("hypotheses", "假设", "hypotheses.md"),
    ("conclusions", "论据与结论", "conclusions.md"),
    ("insights", "关键灵感", "insights.md"),
];

/// 笔记内容的结构校验（R4 证据强制 + R3 对比表/缺口的结构要求）。
/// 返回 issues；为空表示通过。规则：
/// - hypotheses：每条假设必须有「状态」（待验证/已支持/被推翻）与「依据」（文献或实验输出）
/// - conclusions：每条结论必须有「依据」
/// - comparison：对比表必须含全部 7 列（文献/问题/方法/数据/指标/结果/局限）
/// - gaps：必须有「已有」「缺」「本研究」三段
pub fn validate_note(note: &str, content: &str) -> Vec<String> {
    let has = |kw: &str| content.contains(kw);
    let mut issues = Vec::new();
    match note {
        "hypotheses" => {
            if !has("状态") {
                issues.push("假设笔记缺少「状态」标记（每条假设标注：待验证 / 已支持 / 被推翻）".into());
            }
            if !has("依据") {
                issues.push("假设笔记缺少「依据」（文献标识或实验留档，禁止无依据的假设）".into());
            }
        }
        "conclusions" => {
            if !has("依据") {
                issues.push("结论笔记缺少「依据」（注明出自哪篇文献的哪部分或哪次实验输出）".into());
            }
        }
        "comparison" => {
            for col in ["文献", "问题", "方法", "数据", "指标", "结果", "局限"] {
                if !has(col) {
                    issues.push(format!("对比表缺少「{col}」列（列规范：文献/问题/方法/数据/指标/结果/局限）"));
                }
            }
        }
        "gaps" => {
            if !has("已有") {
                issues.push("缺口笔记缺少「已有」部分（文献里已经解决了什么）".into());
            }
            if !has("缺") {
                issues.push("缺口笔记缺少「缺少」部分（文献没解决什么）".into());
            }
            if !has("本研究") {
                issues.push("缺口笔记缺少「本研究做什么」部分".into());
            }
        }
        _ => {}
    }
    issues
}

/// 会话 id 只允许安全字符：它会被当作目录名使用
pub(crate) fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(AppError::Store(format!("非法的会话 id：{id}")))
    }
}

/// 会话工程目录
fn project_dir(root: &Path, id: &str) -> Result<PathBuf> {
    validate_id(id)?;
    Ok(root.join(id))
}

fn create_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", dir.display())))
}

fn read_bytes(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", path.display())))
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| AppError::Store(format!("序列化失败: {e}")))?;
    write_bytes(path, &bytes)
}

fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_slice(&read_bytes(path)?).map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display())))
}

fn write_line(path: &Path, value: &Value) -> Result<()> {
    let t0 = crate::diag::now_ms();
    let out = (|| -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| AppError::Io(format!("打开 {} 失败: {e}", path.display())))?;
        use std::io::Write;
        let line =
            serde_json::to_string(value).map_err(|e| AppError::Store(format!("序列化失败: {e}")))?;
        writeln!(f, "{line}").map_err(|e| AppError::Io(format!("写入 {} 失败: {e}", path.display())))
    })();
    let cost = crate::diag::now_ms() - t0;
    if cost >= 20 {
        crate::diag::log(
            "research",
            &format!(
                "[lat] 会话落盘 {cost}ms {}",
                path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
            ),
        );
    }
    out
}

fn read_lines(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", path.display()))))
        .collect()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn first_line(need: &str) -> String {
    let line = need.lines().next().unwrap_or("").trim();
    if line.chars().count() <= 40 {
        line.to_string()
    } else {
        let cut: String = line.chars().take(40).collect();
        format!("{cut}…")
    }
}

// ---------- meta ----------

/// 首次创建会话（标题取需求首行，超 40 字截断）
pub fn ensure_meta(root: &Path, id: &str, need: &str) -> Result<()> {
    let dir = project_dir(root, id)?;
    create_dir(&dir)?;
    let path = dir.join("meta.json");
    if path.exists() {
        return Ok(());
    }
    let now = now_secs();
    write_json(&path, &json!({ "id": id, "title": first_line(need), "pinned": false, "created_at": now, "updated_at": now }))
}

fn edit_meta(root: &Path, id: &str, f: impl FnOnce(&mut Value)) -> Result<()> {
    let path = project_dir(root, id)?.join("meta.json");
    if !path.exists() {
        return Err(AppError::Store(format!("会话不存在：{id}")));
    }
    let mut meta = read_json(&path)?;
    f(&mut meta);
    write_json(&path, &meta)
}

/// 会话有新动作后刷新 updated_at
pub fn touch(root: &Path, id: &str) -> Result<()> {
    edit_meta(root, id, |m| m["updated_at"] = json!(now_secs()))
}

pub fn rename(root: &Path, id: &str, title: &str) -> Result<()> {
    edit_meta(root, id, |m| m["title"] = json!(title.trim()))
}

pub fn set_pinned(root: &Path, id: &str, pinned: bool) -> Result<()> {
    edit_meta(root, id, |m| m["pinned"] = json!(pinned))
}

/// 删除整个会话工程文件夹（含消息、workspace、.refs 全文快照与独立知识库 .knowledge/kb.sqlite）
pub fn delete(root: &Path, id: &str) -> Result<()> {
    let dir = project_dir(root, id)?;
    if !dir.exists() {
        return Ok(());
    }
    if !dir.join("meta.json").exists() {
        return Err(AppError::Store(format!(
            "会话目录 {} 缺少 meta.json，拒绝删除以防误删",
            dir.display()
        )));
    }
    let root_canon = root
        .canonicalize()
        .map_err(|e| AppError::Io(format!("校验会话根目录失败: {e}")))?;
    let dir_canon = dir
        .canonicalize()
        .map_err(|e| AppError::Io(format!("校验会话目录失败: {e}")))?;
    if dir_canon.parent() != Some(root_canon.as_path()) {
        return Err(AppError::Store(format!(
            "会话目录 {} 不在会话根目录内，拒绝删除以防误删",
            dir.display()
        )));
    }
    std::fs::remove_dir_all(&dir_canon)
        .map_err(|e| AppError::Io(format!("删除 {} 失败: {e}", dir.display())))?;
    Ok(())
}

// ---------- events / messages / pool ----------

/// 追加一行事件
pub fn append(root: &Path, id: &str, event: &Value) -> Result<()> {
    let dir = project_dir(root, id)?;
    create_dir(&dir)?;
    write_line(&dir.join("events.jsonl"), event)
}

/// 回放整个会话（事件数组）
pub fn get(root: &Path, id: &str) -> Result<Vec<Value>> {
    let path = project_dir(root, id)?.join("events.jsonl");
    if !path.exists() {
        return Err(AppError::Store(format!("会话不存在：{id}")));
    }
    let mut events = Vec::new();
    for mut event in read_lines(&path)? {
        let kind = event.get("t").and_then(Value::as_str).unwrap_or("").to_string();
        if kind == "note" || kind == "answer" {
            if let Some(text) = event.get("text").and_then(Value::as_str) {
                let clean = crate::research::protocol::sanitize_research_text(text);
                if clean.trim().is_empty() {
                    continue;
                }
                if let Some(obj) = event.as_object_mut() {
                    obj.insert("text".to_string(), Value::String(clean));
                }
            }
        }
        events.push(event);
    }
    Ok(events)
}

/// 续聊前确认会话存在：messages.jsonl 是上下文隔离的载体
pub fn has_history(root: &Path, id: &str) -> Result<bool> {
    Ok(project_dir(root, id)?.join("messages.jsonl").exists())
}

/// 追加一条 OpenAI 格式消息（user / assistant 完整消息 / tool 回执）
pub fn append_message(root: &Path, id: &str, message: &Value) -> Result<()> {
    let dir = project_dir(root, id)?;
    create_dir(&dir)?;
    write_line(&dir.join("messages.jsonl"), message)
}

/// 续聊时重建完整消息历史
pub fn read_messages(root: &Path, id: &str) -> Result<Vec<Value>> {
    let path = project_dir(root, id)?.join("messages.jsonl");
    if !path.exists() {
        return Err(AppError::Store(format!("会话没有消息历史：{id}")));
    }
    let mut messages = Vec::new();
    for mut message in read_lines(&path)? {
        let is_assistant = message.get("role").and_then(Value::as_str) == Some("assistant");
        if is_assistant {
            if let Some(text) = message.get("content").and_then(Value::as_str) {
                let clean = crate::research::protocol::sanitize_research_text(text);
                if clean != text {
                    let has_tools = message
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|calls| !calls.is_empty());
                    if clean.trim().is_empty() && !has_tools {
                        continue;
                    }
                    if let Some(obj) = message.as_object_mut() {
                        obj.insert("content".to_string(), Value::String(clean));
                    }
                }
            }
        }
        messages.push(message);
    }
    Ok(messages)
}

/// 保存本会话文献池快照（覆盖写）
pub fn save_pool(root: &Path, id: &str, pool: &Value) -> Result<()> {
    let dir = project_dir(root, id)?;
    create_dir(&dir)?;
    write_json(&dir.join("pool.json"), pool)
}

pub fn read_pool(root: &Path, id: &str) -> Result<Value> {
    let path = project_dir(root, id)?.join("pool.json");
    if !path.exists() {
        return Ok(json!({ "papers": [], "counts": { "total": 0 } }));
    }
    read_json(&path)
}

// ---------- .key：贯穿项目、永久保留的上下文 ----------

/// 一份持久笔记
#[derive(Serialize)]
pub struct KeyNote {
    /// design / hypotheses / conclusions / insights
    pub note: String,
    pub title: String,
    /// Markdown 正文；尚未写入时为空串
    pub content: String,
    /// 文件修改时间（unix 秒）；尚未写入时为 0
    pub updated_at: u64,
}

fn note_file(root: &Path, id: &str, note: &str) -> Result<(PathBuf, &'static str)> {
    let Some((_, title, file)) = KEY_NOTES.iter().find(|(n, _, _)| *n == note) else {
        let valid: Vec<&str> = KEY_NOTES.iter().map(|(n, _, _)| *n).collect();
        return Err(AppError::Api(format!("未知的笔记类型「{note}」，只能是：{}", valid.join(" / "))));
    };
    Ok((project_dir(root, id)?.join(".key").join(file), title))
}

/// 写入一份笔记（`append=false` 整篇覆盖，用于纠错；`append=true` 追加一节）
pub fn key_write(root: &Path, id: &str, note: &str, content: &str, append: bool) -> Result<KeyNote> {
    let content = content.trim();
    if content.is_empty() {
        return Err(AppError::Api("笔记内容不能为空".into()));
    }
    let (path, title) = note_file(root, id, note)?;
    create_dir(path.parent().unwrap())?;
    let next = if append && path.exists() {
        let old = std::fs::read_to_string(&path)
            .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", path.display())))?;
        format!("{}\n\n{}", old.trim_end(), content)
    } else {
        content.to_string()
    };
    write_bytes(&path, next.as_bytes())?;
    Ok(KeyNote { note: note.to_string(), title: title.to_string(), content: next, updated_at: now_secs() })
}

/// 整篇删除一份笔记：文件移除，系统提示词与研究面板同步消失。
/// 要删掉笔记里的某一条（如某条已失效的灵感），用 `key_write` 重写整篇即可——
/// 笔记全文始终在模型上下文里，模型自己就能做条目级编辑。
pub fn key_delete(root: &Path, id: &str, note: &str) -> Result<KeyNote> {
    let (path, title) = note_file(root, id, note)?;
    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| AppError::Io(format!("删除 {} 失败: {}", path.display(), e)))?;
    }
    Ok(KeyNote { note: note.to_string(), title: title.to_string(), content: String::new(), updated_at: now_secs() })
}

fn mtime_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 读出全部笔记（按固定顺序；未写入的 content 为空）
pub fn key_read_all(root: &Path, id: &str) -> Result<Vec<KeyNote>> {
    let dir = project_dir(root, id)?.join(".key");
    Ok(KEY_NOTES
        .iter()
        .map(|(note, title, file)| {
            let path = dir.join(file);
            let exists = path.exists();
            KeyNote {
                note: note.to_string(),
                title: title.to_string(),
                content: if exists {
                    std::fs::read_to_string(&path).unwrap_or_default()
                } else {
                    String::new()
                },
                updated_at: if exists { mtime_secs(&path) } else { 0 },
            }
        })
        .collect())
}

/// 已写入的笔记拼成注入系统提示词的文本（每次对话完整注入，不参与压缩）
pub fn key_context(root: &Path, id: &str) -> Result<String> {
    let mut out = String::new();
    for k in key_read_all(root, id)? {
        if k.content.trim().is_empty() {
            continue;
        }
        // 纯文本标题：系统提示词不用 Markdown，省 token
        out.push_str(&format!("【{}】\n{}\n", k.title, k.content.trim()));
    }
    Ok(out)
}

// ---------- 列表 ----------

/// 会话列表项（前端会话侧栏）
#[derive(Serialize)]
pub struct SessionMeta {
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub updated_at: u64,
}

/// 列出全部会话：置顶优先，其余按修改时间倒序
pub fn list(root: &Path) -> Result<Vec<SessionMeta>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(root)
        .map_err(|e| AppError::Io(format!("读取 {} 失败: {e}", root.display())))?;
    let mut metas = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let meta_path = path.join("meta.json");
        if !meta_path.exists() {
            continue;
        }
        let Ok(v) = read_json(&meta_path) else { continue };
        metas.push(SessionMeta {
            id: v["id"].as_str().unwrap_or("").to_string(),
            title: v["title"].as_str().unwrap_or("").to_string(),
            pinned: v["pinned"].as_bool().unwrap_or(false),
            updated_at: v["updated_at"].as_u64().unwrap_or(0),
        });
    }
    metas.retain(|m| !m.id.is_empty());
    metas.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.updated_at.cmp(&a.updated_at)));
    Ok(metas)
}

/// 会话 id：时间戳 + 随机后缀，避免并发碰撞
pub fn new_session_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("s{}{:04x}", now.as_millis(), now.subsec_nanos() as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("qq_session_{tag}_{}", std::process::id()))
    }

    #[test]
    fn project_lifecycle() {
        let root = tmp("life");
        let _ = std::fs::remove_dir_all(&root);
        ensure_meta(&root, "s1", "研究需求").unwrap();
        rename(&root, "s1", "改名").unwrap();
        set_pinned(&root, "s1", true).unwrap();
        append(&root, "s1", &json!({ "t": "done" })).unwrap();
        assert!(has_history(&root, "s1").unwrap() == false);
        let metas = list(&root).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].title, "改名");
        assert!(metas[0].pinned);
        assert_eq!(get(&root, "s1").unwrap().len(), 1);
        delete(&root, "s1").unwrap();
        assert!(list(&root).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn messages_roundtrip() {
        let root = tmp("msg");
        let _ = std::fs::remove_dir_all(&root);
        append_message(&root, "s9", &json!({ "role": "user", "content": "你好" })).unwrap();
        append_message(&root, "s9", &json!({ "role": "assistant", "content": "收到" })).unwrap();
        let msgs = read_messages(&root, "s9").unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(has_history(&root, "s9").unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn key_notes_write_read_and_rejects_unknown() {
        let root = tmp("key");
        let _ = std::fs::remove_dir_all(&root);
        assert!(key_read_all(&root, "s1").unwrap().iter().all(|k| k.content.is_empty()));
        key_write(&root, "s1", "design", "# 设计 v1", false).unwrap();
        key_write(&root, "s1", "design", "# 设计 v2", false).unwrap();
        key_write(&root, "s1", "insights", "灵感一", false).unwrap();
        key_write(&root, "s1", "insights", "灵感二", true).unwrap();
        let notes = key_read_all(&root, "s1").unwrap();
        let get = |n: &str| notes.iter().find(|k| k.note == n).unwrap().content.clone();
        assert_eq!(get("design"), "# 设计 v2");
        assert!(get("insights").contains("灵感一") && get("insights").contains("灵感二"));
        let ctx = key_context(&root, "s1").unwrap();
        assert!(ctx.contains("研究设计") && ctx.contains("# 设计 v2"));
        // 删除：文件移除后读取为空，系统提示词不再包含它
        key_delete(&root, "s1", "insights").unwrap();
        let after = key_read_all(&root, "s1").unwrap();
        assert!(after.iter().find(|k| k.note == "insights").unwrap().content.is_empty());
        assert!(!key_context(&root, "s1").unwrap().contains("灵感一"));
        assert!(key_delete(&root, "s1", "nope").is_err());
        assert!(key_write(&root, "s1", "nope", "x", false).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_unsafe_id() {
        let root = tmp("safe");
        assert!(ensure_meta(&root, "../escape", "x").is_err());
        assert!(ensure_meta(&root, "", "x").is_err());
    }

    #[test]
    fn note_validation_enforces_evidence_and_structure() {
        // R4：假设必须有状态与依据
        assert!(validate_note("hypotheses", "H1 状态：待验证；依据：10.1234/abc").is_empty());
        assert_eq!(validate_note("hypotheses", "H1：图神经网络能提升药物性质预测。\n状态：待验证\n依据：10.1234/abc 第 3 节"), Vec::<String>::new());
        assert!(validate_note("hypotheses", "H1：某假设（没有状态与依据）").len() == 2);
        // R4：结论必须有依据
        assert!(validate_note("conclusions", "结论：X 有效").len() == 1);
        assert!(validate_note("conclusions", "结论：X 有效\n依据：留档 runs/1.json").is_empty());
        // R3：对比表七列齐全
        let table = "| 文献 | 问题 | 方法 | 数据 | 指标 | 结果 | 局限 |\n|---|---|---|---|---|---|---|\n| 10.1234/x | a | b | c | d | e | f |";
        assert!(validate_note("comparison", table).is_empty());
        assert!(validate_note("comparison", "| 文献 | 问题 | 方法 |\n|---|---|---|").len() == 4);
        // R3：缺口三段
        assert!(validate_note("gaps", "已有：……\n缺少：……\n本研究做什么：……").is_empty());
        assert!(validate_note("gaps", "只有一段").len() == 3);
        // design / insights 不限制
        assert!(validate_note("design", "任意内容").is_empty());
        assert!(validate_note("insights", "任意内容").is_empty());
    }
}
