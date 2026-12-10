//! M2：上下文压缩与进度笔记
//!
//! 四层结构（价值从高到低）：
//! 1. 题面：永久，永不截断（`capped_context` 的头部）；
//! 2. 进度笔记：永久，由循环维护，不让模型写——模型写会编；
//! 3. 最近 4 条工具回执：原文保留，模型可能还要引用；
//! 4. 更早的工具回执：只留开头。
//!
//! 只做第 4 层压缩是旧实现的全部策略，代价是工程题压缩后「忘了自己写过哪些文件」，
//! 于是重复写文件、重复跑脚本。进度笔记补的就是这一层的缺失。

use serde_json::{Value, json};

use crate::ai_store::ThinkingLevel;

/// 进度笔记在 messages 里的识别前缀
const NOTE_MARKER: &str = "【本题进度】";
/// 最多保留多少条动作
const MAX_ENTRIES: usize = 15;
/// 单条动作的字符上限
const ENTRY_CHARS: usize = 100;
/// 最近多少条工具回执保留原文
const KEEP_TOOL_RESULTS: usize = 4;
/// 较早工具回执保留的字符数
const OLD_TOOL_RESULT_CHARS: usize = 1200;

/// 循环维护的进度笔记
#[derive(Default)]
pub struct ProgressNotes {
    entries: Vec<String>,
    /// 因超限被折叠掉的动作数：合并成一行，而不是偷偷丢
    folded: usize,
}

impl ProgressNotes {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一次已完成的动作
    ///
    /// `detail` 是给下一轮看的摘要（产物文件名、stdout 尾部），不是完整回执：
    /// 笔记的目标是「不失忆」，不是「重放」。
    pub fn record(&mut self, tool: &str, ok: bool, detail: &str) {
        let detail = digest(detail);
        let line = if detail.is_empty() {
            format!("{tool} → {}", if ok { "成功" } else { "失败" })
        } else {
            format!("{tool} → {detail}")
        };
        self.entries.push(clip(&line, ENTRY_CHARS));
        while self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
            self.folded += 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 渲染成一条 system 消息的正文；没有动作时返回 `None`
    pub fn render(&self) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let mut body = String::from(NOTE_MARKER);
        body.push_str("本题已完成的动作（按时间顺序，不要重复做）：\n");
        if self.folded > 0 {
            body.push_str(&format!("（更早还有 {} 次动作已折叠）\n", self.folded));
        }
        for (index, entry) in self.entries.iter().enumerate() {
            body.push_str(&format!("{}. {entry}\n", index + 1));
        }
        Some(body)
    }

    /// 把笔记放进 messages：题面之后、历史之前
    ///
    /// 固定占同一条消息的位置，每轮原地替换；否则每轮追加一条，上下文会被笔记自己撑爆。
    pub fn inject(&self, messages: &mut Vec<Value>) {
        let Some(body) = self.render() else {
            return;
        };
        if let Some(existing) = messages.iter_mut().find(|message| {
            message.get("role").and_then(Value::as_str) == Some("system")
                && message
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.starts_with(NOTE_MARKER))
        }) {
            if let Some(map) = existing.as_object_mut() {
                map.insert("content".to_string(), json!(body));
            }
            return;
        }
        let at = 2.min(messages.len());
        messages.insert(at, json!({"role": "system", "content": body}));
    }
}

/// 把工具回执压成一行摘要：优先产物文件名，其次 stdout 尾部
pub fn outcome_digest(artifacts: &[crate::agent::Artifact], stdout_tail: Option<&str>) -> String {
    let names: Vec<String> = artifacts
        .iter()
        .filter_map(|item| item.path.file_name())
        .map(|name| name.to_string_lossy().to_string())
        .collect();
    if !names.is_empty() {
        return names.join("、");
    }
    stdout_tail.map(digest).unwrap_or_default()
}

/// 取 stdout 尾部：通常是脚本最终打印的结果数字
pub fn stdout_tail(receipt: &str, lines: usize) -> Option<String> {
    let value: Value = serde_json::from_str(receipt).ok()?;
    let stdout = value.get("stdout").and_then(Value::as_str)?;
    let all: Vec<&str> = stdout.lines().filter(|line| !line.trim().is_empty()).collect();
    let start = all.len().saturating_sub(lines);
    let tail = all[start..].join(" ");
    if tail.trim().is_empty() {
        None
    } else {
        Some(tail)
    }
}

/// stdout 里有没有从未出现过的行
///
/// 重复 describe、重复 print 同一批数字时，stdout 全是旧行——这是「工具成功了但没干活」
/// 最可靠的信号。`seen` 由调用方持有，跨轮次累积。
pub fn novel_stdout(receipt: &str, seen: &mut std::collections::HashSet<String>) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(receipt) else {
        return false;
    };
    let Some(stdout) = value.get("stdout").and_then(Value::as_str) else {
        return false;
    };
    let mut novel = false;
    for line in stdout.lines() {
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if seen.insert(text.to_string()) {
            novel = true;
        }
    }
    novel
}

/// 去空白、压成一行
fn digest(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    flat.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    format!("{}…", chars[..limit].iter().collect::<String>())
}

/// 每轮发请求前的压缩
///
/// 只做两件不改写模型自己说过的话的事：
/// - 关闭思考后清掉历史里的 `reasoning_content`；
/// - 较早的工具回执只留开头。
/// 绝不改写 `tool_calls` 的参数：模型会把自己上一轮的调用当范例照抄。
pub fn shrink(messages: &mut [Value], level: ThinkingLevel) {
    if level == ThinkingLevel::Off {
        for message in messages.iter_mut() {
            if message.get("role").and_then(Value::as_str) == Some("assistant") {
                if let Some(object) = message.as_object_mut() {
                    object.remove("reasoning_content");
                    object.remove("reasoning");
                }
            }
        }
    }

    let total: usize = messages.iter().map(|message| message.to_string().len()).sum();
    if total <= crate::api::deepseek::MAX_CONTEXT_BYTES * 3 / 4 {
        return;
    }

    let tool_total = messages
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
        .count();
    let mut tool_seen = 0usize;
    for message in messages.iter_mut() {
        if message.get("role").and_then(Value::as_str) != Some("tool") {
            continue;
        }
        tool_seen += 1;
        if tool_total.saturating_sub(tool_seen) < KEEP_TOOL_RESULTS {
            continue;
        }
        let Some(text) = message.get("content").and_then(Value::as_str) else {
            continue;
        };
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= OLD_TOOL_RESULT_CHARS {
            continue;
        }
        let head: String = chars[..OLD_TOOL_RESULT_CHARS].iter().collect();
        if let Some(object) = message.as_object_mut() {
            object.insert(
                "content".to_string(),
                json!(format!("{head}…（较早的工具回执已截断）")),
            );
        }
    }
}
