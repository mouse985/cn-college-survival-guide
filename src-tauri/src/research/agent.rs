//! 科研助手智能体循环：Think → Act → Observe，直到收敛或触发护栏。
//!
//! 对齐 xueshu/agent/loop.py 的语义，并按《智能体架构规则》第 7 节的护栏精神落地：
//! - 不设轮数与时长上限：模型自判收工、用户停止、连续 3 轮无新进展，三种结束；
//! - 相同工具 + 相同参数只执行一次；
//! - 单条工具结果回填上限 20000 字符；
//! - 文献池 200 条上限；
//! - 停止标记（research_stop）在轮与轮之间、工具与工具之间检查。
//!
//! 与做题智能体完全隔离：不 use crate::agent / agent_next / control。

use crate::context_adapters::research::{PreparedResearch, ResearchContext};
use crate::error::{AppError, Result};
use crate::research::cite;
use crate::research::config::FullConfig;
use crate::research::merge;
use crate::research::paper::Paper;
use crate::research::screen;
use crate::research::session;
use crate::research::sources;
use crate::research::protocol::{safe_stream_prefix, sanitize_research_text};
use crate::research::ResearchChannel;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

/// 前端事件（与 6 个命令契约一起构成 IPC 协议）
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type")]
pub enum ResearchEvent {
    Round { round: u32 },
    /// 每轮开头的上下文统计（压缩发生在本轮，dropped 预留）
    Context {
        round: u32,
        /// 当前科研阶段：规划/检索/扩展/筛选/综合
        stage: String,
        tool_calls: usize,
        tokens_est: usize,
        budget_tokens: usize,
        model_context_window: usize,
        compressed: usize,
        dropped: usize,
    },
    Token { text: String },
    Attached { round: u32, streaming: String },
    ToolCall { name: String, brief: String },
    ToolResult { name: String, brief: String, ok: bool },
    /// 模型在调工具间隙写给用户的叙述（阶段说明 / 发现 / 下一步）
    Note { round: u32, text: String },
    /// 项目沙箱：一个工具调用等待用户放行（前端弹审批卡，research_approve 回填）
    Approval { id: String, name: String, brief: String },
    Citations { references: Value },
    /// 一份持久笔记被科研助手写入或修改（研究面板据此实时刷新）
    Key { note: String, title: String },
    Done { summary: Value },
    Error { message: String },
}

/// 停滞保护：连续多少轮没有任何新进展就停止会话（不是时长或轮数限制）
const MAX_IDLE_ROUNDS: u32 = 3;
const TOOL_RESULT_LIMIT: usize = 20_000;
const SCREEN_BATCH: usize = 40;
const MAX_LIBRARY: usize = 200;
const ABSTRACT_LIMIT: usize = 400;
const REMINDER_EXPAND_AFTER: u32 = 3;
const REMINDER_CHINESE_AFTER: u32 = 4;
const REMINDER_SCREEN_AFTER: u32 = 6;

// ---------- 会话状态 ----------

struct State {
    need: String,
    plan: Option<Value>,
    queries: Vec<String>,
    /// merge_key/sig → Paper，保持插入序
    library: Vec<(String, Paper)>,
    keys: HashSet<String>,
    rounds: u32,
    /// 连续没有任何新进展的轮数（停滞保护用）
    idle_rounds: u32,
    /// 已获取全文的文献 sig（剔除文献时据此联动清理，并随文献池快照恢复）
    fulltexts: HashSet<String>,
    screened: bool,
    screened_refs: HashSet<String>,
    /// 回望提醒已注入、等模型的回望汇报（汇报轮不判收工）
    reflect_pending: bool,
    /// 停滞提醒已发过（新进展到来后复位，避免每轮重复提醒）
    idle_notified: bool,
    /// 出现与原有判断冲突的证据（有文献被剔除），待模型回望假设/结论
    contradiction: bool,
    /// 同名工具连续失败追踪（纠错注入）
    fail_tool: String,
    fail_count: u32,
    /// 已自动看过的工作区图片（自动看图 R10 的已知集合，随文献池快照持久化）
    known_figures: HashSet<String>,
    /// 零工具收工提醒已注入（每会话只提醒一次，续聊重置）
    zero_tool_reminded: bool,
}

impl State {
    fn new(need: &str) -> Self {
        State {
            need: need.to_string(),
            plan: None,
            queries: Vec::new(),
            library: Vec::new(),
            keys: HashSet::new(),
            rounds: 0,
            idle_rounds: 0,
            fulltexts: HashSet::new(),
            screened: false,
            screened_refs: HashSet::new(),
            reflect_pending: false,
            idle_notified: false,
            contradiction: false,
            fail_tool: String::new(),
            fail_count: 0,
            known_figures: HashSet::new(),
            zero_tool_reminded: false,
        }
    }

    /// 并入文献池，返回新增条数（DOI → ref → 标题签名去重）
    fn add(&mut self, papers: Vec<Paper>) -> usize {
        let mut n = 0;
        for p in papers {
            let Some(sig) = p.pool_sig().or_else(|| p.merge_key()) else { continue };
            if self.keys.contains(&sig) {
                continue;
            }
            if self.library.len() >= MAX_LIBRARY {
                break;
            }
            self.keys.insert(sig.clone());
            self.library.push((sig, p));
            n += 1;
        }
        n
    }

    fn has_chinese_query(&self) -> bool {
        self.queries.iter().any(|q| q.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)))
    }

    /// 下一批未筛选文献（分批覆盖完整候选池）
    fn pending_batch(&self, n: usize) -> Vec<Paper> {
        self.library
            .iter()
            .filter(|(k, _)| !self.screened_refs.contains(k))
            .map(|(_, p)| p.clone())
            .take(n)
            .collect()
    }

    fn pool_paper(&self, key: &str) -> Option<&Paper> {
        self.library.iter().find(|(k, _)| k == key).map(|(_, p)| p)
    }

    /// 文献池快照（按会话落盘：上下文隔离 + 续聊恢复 + 研究面板数据源）
    fn snapshot_pool(&self) -> Value {
        json!({
            "need": self.need,
            "screened": self.screened,
            "screened_refs": self.screened_refs.iter().collect::<Vec<_>>(),
            "queries": self.queries.iter().collect::<Vec<_>>(),
            "library": self.library.iter().map(|(k, p)| json!({ "key": k, "paper": p })).collect::<Vec<_>>(),
            "fulltexts": self.fulltexts.iter().collect::<Vec<_>>(),
            "figures": self.known_figures.iter().collect::<Vec<_>>(),
        })
    }

    /// 从快照恢复（续聊）：文献池、筛选标记原样接回，轮次/空转从零计
    fn from_pool(need: &str, pool: Value) -> Result<Self> {
        let mut st = State::new(need);
        for item in pool["library"].as_array().cloned().unwrap_or_default() {
            let key = item["key"].as_str().unwrap_or("").to_string();
            let Ok(paper) = serde_json::from_value::<Paper>(item["paper"].clone()) else {
                continue;
            };
            if key.is_empty() || st.keys.contains(&key) {
                continue;
            }
            st.keys.insert(key.clone());
            st.library.push((key, paper));
        }
        st.screened = pool["screened"].as_bool().unwrap_or(false);
        st.queries = pool["queries"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        st.screened_refs = pool["screened_refs"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        st.fulltexts = pool["fulltexts"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        st.known_figures = pool["figures"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        Ok(st)
    }

    fn stats(&self) -> Value {
        let mut by_source: std::collections::BTreeMap<String, u32> = Default::default();
        let mut years: Vec<i64> = Vec::new();
        for (_, p) in &self.library {
            *by_source.entry(p.source.clone()).or_default() += 1;
            if let Ok(y) = p.year.parse() {
                years.push(y);
            }
        }
        let zh = self
            .library
            .iter()
            .filter(|(_, p)| p.title.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)))
            .count();
        json!({
            "total": self.library.len(),
            "by_source": by_source,
            "year_range": [years.iter().min(), years.iter().max()],
            "chinese_titles": zh,
            "chinese_query_done": self.has_chinese_query(),
            "queries": self.queries.len(),
            "rounds": self.rounds,
        })
    }

    fn library_json(&self) -> Vec<Value> {
        self.library
            .iter()
            .map(|(k, p)| {
                let mut v = serde_json::to_value(p).unwrap_or_default();
                v["sig"] = json!(k);
                v
            })
            .collect()
    }
}

// ---------- LLM 客户端（OpenAI 兼容，SSE 流式） ----------

#[derive(Debug, Default)]
struct ToolCallMsg {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Debug, Default)]
struct LlmMessage {
    content: String,
    reasoning: String,
    protocol_markup: bool,
    tool_calls: Vec<ToolCallMsg>,
    tool_call_id: String,
    responses_output: Vec<Value>,
    usage: Option<Value>,
}

fn step_usage_from(msg: &LlmMessage) -> crate::context::insights::snapshot::StepUsage {
    let Some(usage) = msg.usage.as_ref() else {
        return crate::context::insights::snapshot::StepUsage::default();
    };
    let prompt_tokens = usage["prompt_tokens"].as_u64().unwrap_or(0) as usize;
    let completion_tokens = usage["completion_tokens"].as_u64().unwrap_or(0) as usize;
    let cached_tokens = usage["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .or_else(|| usage["prompt_cache_hit_tokens"].as_u64())
        .unwrap_or(0) as usize;
    let total_tokens = usage["total_tokens"]
        .as_u64()
        .map(|value| value as usize)
        .unwrap_or(prompt_tokens + completion_tokens);
    crate::context::insights::snapshot::StepUsage {
        prompt_tokens,
        completion_tokens,
        cached_tokens,
        total_tokens,
    }
}

impl LlmMessage {
    fn assistant_json(&self) -> Value {
        let mut v = json!({ "role": "assistant", "content": self.content });
        if !self.reasoning.is_empty() {
            v["reasoning_content"] = json!(self.reasoning);
        }
        if !self.tool_calls.is_empty() {
            v["tool_calls"] = Value::Array(
                self.tool_calls
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id, "type": "function",
                            "function": { "name": c.name, "arguments": c.arguments }
                        })
                    })
                    .collect(),
            );
        }
        if !self.responses_output.is_empty() {
            v["_responses_output"] = json!(self.responses_output);
        }
        v
    }
    fn tool_json(&self) -> Value {
        json!({ "role": "tool", "tool_call_id": self.tool_call_id, "content": self.content })
    }
    fn user_json(text: &str) -> Value {
        json!({ "role": "user", "content": text })
    }
}

/// 注入上下文的解析摘要总预算（各文件再单限 uploads::INJECT_LIMIT）
const UPLOAD_INJECT_TOTAL: usize = 20_000;

/// 构造本次发送的用户消息：需求文本 + 上传文件清单与解析摘要 + 图片多模态内容。
///
/// 返回 (落盘版, 模型版)：落盘版图片用 `image_ref` 占位（messages.jsonl 不存 base64，
/// 防止轨迹膨胀），模型版把占位还原成 `image_url` data URL；续聊时对历史消息做同一还原。
/// 仅上传附件没有文字时的默认研究指令（前端与 HTTP/MCP 同口径兜底）
const NEED_WITH_FILES_DEFAULT: &str =
    "（用户只上传了附件，没有输入文字说明。）请先读取并分析上传文件的内容，简要说明它是什么、包含什么，再提出可行的研究计划并开始执行。";

fn build_user_message(need: &str, files: &[Value], workspace: &Path) -> (Value, Value) {
    let need_text = if need.trim().is_empty() && !files.is_empty() {
        NEED_WITH_FILES_DEFAULT
    } else {
        need
    };
    let mut text = need_text.to_string();
    if !files.is_empty() {
        let mut block = String::from("\n\n【本次上传文件】\n");
        let mut budget = UPLOAD_INJECT_TOTAL;
        for f in files {
            let rel = f["rel"].as_str().unwrap_or("");
            if rel.is_empty() {
                continue;
            }
            let kind = f["kind"].as_str().unwrap_or("other");
            match kind {
                "image" => {
                    block.push_str(&format!("- {rel}（图片，已随本消息作为视觉内容发给模型）\n"));
                }
                _ => {
                    let chars = f["chars"].as_u64().unwrap_or(0);
                    block.push_str(&format!("- {rel}（{kind}，解析文本 {chars} 字符）\n"));
                    let parsed_rel = f["parsed_rel"].as_str().unwrap_or("");
                    if !parsed_rel.is_empty() && budget > 0 {
                        let path = workspace.join(parsed_rel);
                        if let Ok(t) = std::fs::read_to_string(&path) {
                            if !t.trim().is_empty() {
                                let take = budget.min(crate::research::uploads::INJECT_LIMIT);
                                let truncated: String = t.chars().take(take).collect();
                                block.push_str(&format!("  解析摘要（全文用 read_file 读 {parsed_rel}）：\n{truncated}\n"));
                                budget -= truncated.chars().count();
                            }
                        }
                    }
                }
            }
        }
        text.push_str(&block);
    }
    let mut parts = vec![json!({ "type": "text", "text": text })];
    for f in files {
        if f["kind"] == json!("image") {
            parts.push(json!({ "type": "image_ref", "rel": f["rel"] }));
        }
    }
    let disk = json!({ "role": "user", "content": parts });
    let mut model = disk.clone();
    hydrate_images(&mut model, workspace);
    (disk, model)
}

/// 消息内容数组里的 `image_ref` 占位 → `image_url` data URL；读取失败如实替换为错误文本占位
fn hydrate_images(msg: &mut Value, workspace: &Path) {
    let Some(arr) = msg["content"].as_array().cloned() else {
        return;
    };
    let mut out = Vec::with_capacity(arr.len());
    for part in arr {
        if part["type"] == json!("image_ref") {
            let rel = part["rel"].as_str().unwrap_or("").to_string();
            let path = workspace.join(&rel);
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
                .to_string();
            match crate::research::uploads::data_url(&path, &name) {
                Ok(url) => out.push(json!({ "type": "image_url", "image_url": { "url": url } })),
                Err(e) => out.push(json!({ "type": "text", "text": format!("[图片 {rel} 读取失败：{e}]") })),
            }
        } else {
            out.push(part);
        }
    }
    msg["content"] = Value::Array(out);
}

struct Llm {
    http: reqwest::Client,
    base: String,
    key: String,
    model: String,
    provider: String,
}

impl Llm {
    fn new(cfg: &FullConfig) -> Self {
        Llm {
            // 流式响应不能设整体超时（长连接），护栏由循环的墙钟控制
            http: reqwest::Client::builder().build().expect("reqwest client"),
            base: cfg.chat.base_url.trim_end_matches('/').to_string(),
            key: cfg.chat.api_key.clone(),
            model: cfg.chat.model_id.clone(),
            provider: cfg.chat.provider.clone(),
        }
    }

    /// 一次流式补全：正文分片通过 on_token 送到前端展示，
    /// 工具调用按 index 增量拼接，返回完整消息。
    async fn chat(
        &self,
        messages: &[Value],
        tools: &Value,
        on_token: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<LlmMessage> {
        if self.provider == "openai" {
            return self.chat_responses(messages, tools, on_token).await;
        }
        let url = format!("{}/chat/completions", self.base);
        let payload = json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "stream": true,
        });
        let mut resp = self
            .http
            .post(&url)
            .bearer_auth(&self.key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| AppError::Http(format!("对话模型请求失败: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Http(format!(
                "对话模型 HTTP {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }

        let mut msg = LlmMessage::default();
        let mut calls: std::collections::HashMap<usize, ToolCallMsg> = Default::default();
        // finish_reason = "tool_calls" 才算有调用；空 delta 时不能靠猜
        let mut finished_with_tools = false;
        let mut emitted = 0usize;
        let mut buf = String::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| AppError::Http(format!("流式响应中断: {e}")))?
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            // SSE 按 \n\n 分帧
            while let Some(pos) = buf.find("\n\n") {
                let frame = buf[..pos].to_string();
                buf.drain(..pos + 2);
                for line in frame.lines() {
                    let Some(data) = line.strip_prefix("data: ") else { continue };
                    let data = data.trim();
                    if data == "[DONE]" {
                        continue;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(data) else { continue };
                    if v.get("usage").is_some_and(Value::is_object) {
                        msg.usage = v.get("usage").cloned();
                    }
                    if v["choices"][0]["finish_reason"].as_str() == Some("tool_calls") {
                        finished_with_tools = true;
                    }
                    let delta = &v["choices"][0]["delta"];
                    if let Some(r) = delta["reasoning_content"]
                        .as_str()
                        .or_else(|| delta["reasoning"].as_str())
                    {
                        if !r.is_empty() {
                            msg.reasoning.push_str(r);
                        }
                    }
                    if let Some(c) = delta["content"].as_str() {
                        if !c.is_empty() {
                            msg.content.push_str(c);
                            let prefix = safe_stream_prefix(&msg.content);
                            if prefix.len() > emitted {
                                if let Some(slice) = prefix.get(emitted..) {
                                    emitted = prefix.len();
                                    if !slice.is_empty() {
                                        on_token(slice);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(tcs) = delta["tool_calls"].as_array() {
                        for tc in tcs {
                            let idx = tc["index"].as_u64().unwrap_or(0) as usize;
                            let entry = calls.entry(idx).or_default();
                            if let Some(id) = tc["id"].as_str() {
                                entry.id = id.to_string();
                            }
                            if let Some(n) = tc["function"]["name"].as_str() {
                                entry.name.push_str(n);
                            }
                            if let Some(a) = tc["function"]["arguments"].as_str() {
                                entry.arguments.push_str(a);
                            }
                        }
                    }
                }
            }
        }
        let clean = sanitize_research_text(&msg.content);
        msg.protocol_markup = clean != msg.content;
        if let Some(slice) = clean.get(emitted..) {
            if !slice.is_empty() {
                on_token(slice);
            }
        }
        msg.content = clean;
        if finished_with_tools {
            msg.tool_calls = (0..calls.len())
                .filter_map(|i| calls.remove(&i))
                .collect();
            if msg.tool_calls.iter().any(|c| c.name.is_empty() || c.id.is_empty()) {
                return Err(AppError::Api("模型返回的工具调用缺少 id/name，无法执行".into()));
            }
        }
        Ok(msg)
    }

    async fn chat_responses(
        &self,
        messages: &[Value],
        tools: &Value,
        on_token: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<LlmMessage> {
        let url = crate::ai_responses::endpoint(&self.base);
        let payload = crate::ai_responses::build_body(
            &self.model,
            messages,
            tools.as_array().map(|items| items.as_slice()),
            crate::ai_store::ThinkingLevel::Medium,
            true,
            None,
        )?;
        let mut resp = self
            .http
            .post(&url)
            .bearer_auth(&self.key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| AppError::Http(format!("对话模型请求失败: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Http(format!(
                "对话模型 HTTP {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }
        let mut stream = crate::ai_responses::ResponsesStream::default();
        let mut raw_content = String::new();
        let mut emitted = 0usize;
        {
            let mut emit = |kind: crate::ai_responses::DeltaKind, text: &str| {
                if matches!(kind, crate::ai_responses::DeltaKind::Content) {
                    raw_content.push_str(text);
                    let prefix = safe_stream_prefix(&raw_content);
                    if prefix.len() > emitted {
                        if let Some(slice) = prefix.get(emitted..) {
                            emitted = prefix.len();
                            if !slice.is_empty() {
                                on_token(slice);
                            }
                        }
                    }
                }
            };
            let mut buf = String::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| AppError::Http(format!("流式响应中断: {e}")))?
            {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buf.find('\n') {
                    let line = buf[..pos].trim_end_matches('\r').to_string();
                    buf.drain(..=pos);
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let data = data.trim();
                    if data.is_empty() || data == "[DONE]" {
                        continue;
                    }
                    stream.absorb(data, &mut emit)?;
                }
            }
            let tail = buf.trim();
            if !tail.is_empty() {
                if let Some(data) = tail.strip_prefix("data:") {
                    let data = data.trim();
                    if !data.is_empty() && data != "[DONE]" {
                        stream.absorb(data, &mut emit)?;
                    }
                }
            }
        }
        let turn = stream.into_turn()?;
        let clean = sanitize_research_text(&turn.content);
        if let Some(slice) = clean.get(emitted..) {
            if !slice.is_empty() {
                on_token(slice);
            }
        }
        let tool_calls: Vec<ToolCallMsg> = turn
            .tool_calls
            .into_iter()
            .map(|call| ToolCallMsg {
                id: call.id,
                name: call.name,
                arguments: call.arguments,
            })
            .collect();
        if tool_calls
            .iter()
            .any(|call| call.name.is_empty() || call.id.is_empty())
        {
            return Err(AppError::Api(
                "模型返回的工具调用缺少 id/name，无法执行".into(),
            ));
        }
        Ok(LlmMessage {
            protocol_markup: clean != turn.content,
            content: clean,
            reasoning: turn.reasoning,
            tool_calls,
            tool_call_id: String::new(),
            responses_output: turn.output_items,
            usage: None,
        })
    }
}

// ---------- 工具定义（全量下发，不按场景裁剪） ----------

fn tool_definitions(enabled: Option<&[String]>) -> Value {
    let mut defs: Vec<Value> = vec![
        json!({
            "type": "function",
            "function": {
                "name": "research_plan",
                "description": "把用户研究需求结构化为可检索、可检验的计划：研究问题、可证伪假设、关键词组、术语映射。未提供 plan 时返回提示词与 schema，由你产出后再传入校验；校验通过返回可直接检索的检索式。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "need": { "type": "string", "description": "用户研究需求原文" },
                        "plan": {
                            "type": "object",
                            "description": format!("你产出的结构化计划，必须严格符合以下结构（questions/hypotheses/keywords/term_mapping 均为数组；term_mapping 每项是含 from、to（字符串数组）、basis 的对象，禁止写成对象映射）：{}", serde_json::to_string(&plan_schema()).unwrap_or_default())
                        }
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search_literature",
                "description": "多源实时检索真实存在的研究文献（arxiv/crossref/pubmed/openalex/doaj），返回候选清单（题名、作者、年份、刊名、摘要、被引数、DOI、全文地址），跨源去重融合。只返回各源真实条目，源失败在 errors 中如实上报；检索不下载全文。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "检索式或关键词，中英文均可" },
                        "page_size": { "type": "integer", "description": "每源每页条数，默认 10，上限 50" },
                        "page": { "type": "integer", "description": "页码，默认 1" },
                        "sort": { "type": "string", "enum": ["relevance", "year", "citations"] },
                        "min_year": { "type": "integer" },
                        "max_year": { "type": "integer" },
                        "open_only": { "type": "boolean" },
                        "has_abstract": { "type": "boolean" },
                        "limit": { "type": "integer", "description": "最多返回几条，默认 10，上限 50" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "expand_literature",
                "description": "沿引用网络扩展：取种子文献引用的文献（references，找源头经典）、引用它的文献（citations，找后续进展）或相关文献（related，横向同主题）。每条 items 的 ref 可继续作为种子扩展。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "seeds": { "type": "array", "items": { "type": "string" }, "description": "种子标识：OpenAlex W 编号或 DOI" },
                        "kind": { "type": "string", "enum": ["references", "citations", "related"], "description": "扩展方向，默认 references" },
                        "limit": { "type": "integer", "description": "每个种子最多取几条，默认 20，上限 50" },
                        "max_total": { "type": "integer", "description": "总共最多返回几条，默认 40，上限 100" }
                    },
                    "required": ["seeds"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "screen_literature",
                "description": "按纳入/排除标准逐条筛选候选文献。未提供 decisions 时返回提示词，由你逐条判定（每项含 ref、decision(include|exclude|maybe)、reason）后传回校验；判定不合格会指出问题。未指定候选时自动取池中下一批未筛文献（每批约 40 条）。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "question": { "type": "string" },
                        "criteria": { "type": "object", "properties": { "include": { "type": "array", "items": { "type": "string" } }, "exclude": { "type": "array", "items": { "type": "string" } } } },
                        "refs": { "type": "array", "items": { "type": "string" }, "description": "候选标识；省略则自动取下一批未筛文献" },
                        "decisions": { "type": "array", "items": { "type": "object" }, "description": "判定结果 [{ref, decision, reason}]" }
                    },
                    "required": []
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "cite_fetch",
                "description": "按文献标识获取真实、格式正确的参考文献条目。标识可以是文献池中的 sig、DOI、OpenAlex W 编号、arXiv ID 或 PMID——会回源核验元数据，查不到即报错，绝不编造引文。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "keys": { "type": "array", "items": { "type": "string" }, "description": "文献标识列表" },
                        "style": { "type": "string", "enum": ["gb7714", "apa", "ieee", "mla"], "description": "引文格式，默认 gb7714" },
                        "inline": { "type": "boolean", "description": "是否返回正文标注 [n]，默认 false" }
                    },
                    "required": ["keys"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search_knowledge",
                "description": "查本地知识库（文献池摘要 / 本地导入文档 / 已取回的论文全文）中的相关片段：BM25 与向量混合检索，返回片段、出处（文档、章节、段落）与引用键，命中同时作为检索来源条目进入上下文。只查本地已入库材料；外部学术源检索仍用 search_literature，读整篇原文用 read_paper。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "自然语言问题或检索词" },
                        "limit": { "type": "integer", "description": "返回片段数，默认 8，范围 1~20" },
                        "kinds": { "type": "array", "items": { "type": "string", "enum": ["fulltext", "pool_summary", "local_import"] }, "description": "限定文档类型：fulltext 取回的论文全文 / pool_summary 文献池摘要 / local_import 本地导入；不传则全部" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "fetch_fulltext",
                "description": "获取一篇文献的全文：下载开放获取的原文（PDF 或公开 HTML），解析成带章节与段落编号的全文并保存快照，同时自动切块向量化供 search_fulltext 检索。只取合法开放来源（arXiv、OA PDF、出版社公开 HTML）；需要付费或登录的全文取不到，会如实报错。重复获取同一篇时比对内容指纹，内容未变化不会重复向量化。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "文献标识：文献池中的 ref/sig、DOI、arXiv ID 等" },
                        "url": { "type": "string", "description": "可选：明确的全文直链（OA PDF、arXiv PDF、出版社公开 HTML、作者主页版本）；省略则用文献记录中的全文地址" }
                    },
                    "required": ["key"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_paper",
                "description": "精读已获取的全文：按文献标识加章节名或段落编号范围，返回带编号的原文。不带 section/paras 时返回该文献的章节目录。写进结论与笔记的引用必须先用本工具核对原文，不能只凭检索片段或摘要。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "key": { "type": "string", "description": "文献标识（与 fetch_fulltext 相同：ref/DOI/标题片段）" },
                        "section": { "type": "string", "description": "章节名（精确或前缀，如 \"2 Method\"）；省略则按全文取" },
                        "paras": { "type": "string", "description": "段落编号范围，如 \"3\" 或 \"3-8\"；不带 section/paras 调用返回章节目录" },
                        "max_chars": { "type": "integer", "description": "返回原文的最大字符数，默认 8000，上限 12000" }
                    },
                    "required": ["key"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "search_fulltext",
                "description": "在已获取的全文中做语义检索：向量粗排加重排精排，返回相关片段及其出处（文献、章节、段落范围）。索引在 fetch_fulltext 时自动建立。配合用法：先用本工具定位，再用 read_paper 读前后完整段落核对。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "自然语言问题或检索式" },
                        "top_k": { "type": "integer", "description": "返回片段数，默认 5，上限 20" },
                        "max_chars": { "type": "integer", "description": "每段最大字符数，默认 300" },
                        "rerank": { "type": "boolean", "description": "是否用重排模型精排，默认 true" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "key_update",
                "description": "管理本项目永久保留的笔记（Markdown）。共六种：design 研究设计（由你自行设计）、comparison 文献对比表、gaps 研究缺口、hypotheses 假设、conclusions 论据与结论、insights 关键灵感。笔记全文始终在你的上下文里（随时可读），并显示在用户的研究面板里。何时记、何时改、何时删由你根据研究实际场景自主决定：行动中冒出的灵感随手记；发现已写入的内容有误或被新证据推翻时改写；整份笔记已无价值时删除。注意：hypotheses/conclusions/comparison/gaps 有硬性格式（见系统提示词），写入时引擎校验，缺格式不会落盘。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "note": { "type": "string", "enum": ["design", "comparison", "gaps", "hypotheses", "conclusions", "insights"] },
                        "action": {
                            "type": "string",
                            "enum": ["write", "append", "delete"],
                            "description": "write=整篇覆盖（改写、纠错、删除其中某几条时用它重写全文，默认）；append=在原笔记末尾追加一节；delete=整篇删除这份笔记（不需要 content）"
                        },
                        "content": { "type": "string", "description": "Markdown 正文；action=delete 时不需要" }
                    },
                    "required": ["note"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "request_confirmation",
                "description": "人工确认点（R9）：在选题与创新点确定、实验方案确定、主要结论得出、论文成稿这四处必须调用，把要确认的内容推给用户确认。用户确认后才能继续该项推进；被驳回就按反馈调整后再次请求。全程留痕（确认人与时间写入会话记录），不得自我批准。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "description": "确认什么（如：研究选题与创新点 / 实验方案 / 主要结论 / 论文成稿）" },
                        "content": { "type": "string", "description": "请用户确认的具体内容：方案或结论的完整描述与依据" }
                    },
                    "required": ["title", "content"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "verify_experiment",
                "description": "实验协议校验（R6）：核对 configs/ 配置、固定种子记录、results/ 汇总、Python 源码是否齐备。实验跑完后、写结论前调用；缺项按 deficiencies 补齐后重跑。",
                "parameters": { "type": "object", "properties": {} }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "project_update",
                "description": "研究里程碑（R8）：记录项目推进状态（未开始/进行中/已完成/已放弃 + 备注）。里程碑随续聊自动注入，是跨会话进度恢复的载体。开题、阶段完成、结论得出等关键节点都要记。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "milestone": { "type": "string", "description": "里程碑名称（如：文献综述完成 / 基线实验跑通）" },
                        "status": { "type": "string", "enum": ["未开始", "进行中", "已完成", "已放弃"] },
                        "note": { "type": "string", "description": "一句话备注（关键数字、下一步）" }
                    },
                    "required": ["milestone"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "write_outline",
                "description": "论文大纲（阶段 5）：把论文结构写进 paper/paper.md。只能写一次（改章节用 write_section）。章节规划要能覆盖结论与全部证据。",
                "parameters": {
                    "type": "object",
                    "properties": { "outline": { "type": "string", "description": "Markdown 大纲（各级标题与要点）" } },
                    "required": ["outline"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "write_section",
                "description": "逐章正文（阶段 5）：追加一章进 paper/paper.md。引用 [n] 的 n 是文献池序号（引擎校验，悬空引用会被拒绝）——W1/W2 零虚构的机检关口。数字只能来自实验输出。",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "heading": { "type": "string", "description": "章节标题" },
                        "content": { "type": "string", "description": "本章正文（Markdown；引用用 [n]）" }
                    },
                    "required": ["heading", "content"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "verify_citations",
                "description": "引用校验（阶段 5）：核对 paper/paper.md 全部 [n] 引用是否都在文献池内（W1 悬空为 0）。成稿后、请用户确认成稿前调用。",
                "parameters": { "type": "object", "properties": {} }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "pack_data",
                "description": "整理数据包（阶段 5）：把 data/、results/、figs/ 打包进 deliverables/data/，自动生成数据说明（W3/W5）。",
                "parameters": { "type": "object", "properties": {} }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "pack_repro",
                "description": "打包复现工程（阶段 5）：源码 + configs/ + requirements 打进 deliverables/repro/，生成复现说明（入口、种子、依赖）。entry 指定真实运行入口（默认 main.py）。",
                "parameters": {
                    "type": "object",
                    "properties": { "entry": { "type": "string", "description": "复现运行入口脚本，默认 main.py" } }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "export_paper",
                "description": "导出 Word（阶段 5）：paper/paper.md 转 deliverables/paper/paper.docx，参考文献 [n] 自动取文献池真实题录生成参考文献表（W4）。",
                "parameters": { "type": "object", "properties": {} }
            }
        }),
    ];
    let caps = crate::toolkit::Caps {
        has_app: true,
        has_client: false,
        has_work: true,
        android: crate::host::is_android(),
    };
    defs.extend(crate::toolkit::registry::definitions(
        crate::toolkit::AgentKind::Research,
        enabled,
        &caps,
    ));
    Value::Array(defs)
}

// ---------- 系统提示词（对齐 xueshu/agent/prompts.py） ----------

/// 基础提示词 + `.key/` 持久笔记。笔记全文放在系统消息里，
/// 而压缩只动工具回执，所以它每一轮都完整在场，不随对话变长被挤掉。
// ---------- 科研节奏：阶段 / 门控 / 叙述 / 反思 ----------

/// 当前科研阶段（用户可见）：按状态推断，规划→检索→扩展/筛选→综合
fn stage_of(st: &State) -> &'static str {
    if st.plan.is_none() {
        "规划"
    } else if st.library.is_empty() {
        "检索"
    } else if !st.screened {
        "扩展与筛选"
    } else {
        "综合与验证"
    }
}

const REMINDER_NARRATION: &str = "你刚才连续调用工具且没有向用户作任何说明。科研助手的行为必须让用户可跟随：从下一轮起，每次调用工具之前，先用 2~3 句话向用户说明当前阶段、这个动作的目的、预期得到什么；完成一个阶段后用一小段话总结发现与下一步。";

/// 回望提醒（场景触发，不是固定流程）：停滞 / 证据冲突两种真实场景才注入
const REMINDER_BRAKE: &str = r#"{"role":"user","content":"刚才一轮没有带来新的有效进展。先停下来回望，不要继续重复同样的动作：对照研究问题检查——正在做的事还指向它吗？哪个判断可能错了？是该换术语、换来源、换路径，还是这个问题确实已经到了边际？用几句话把你的回望结论告诉用户，再决定下一步。"}"#;

const REMINDER_OVERTURN: &str = r#"{"role":"user","content":"出现了与你原有判断不一致的证据（有文献被你剔除或判定不可信）。请回望你的假设、结论与灵感，逐条检查它们是否还站得住。被推翻的结论——无论出自他人还是你自己——都要推翻：在笔记里标注「已推翻」并写明依据，不要为了自洽而保留；假设被实验否定就抛弃它，重新提出一个可证伪的新假设，并设计实验去证明；已失效的灵感改写或删除。把这次修正告诉用户。"}"#;

fn system_prompt(keys: &str) -> String {
    let mut s = r#"你是学术研究助手。你的任务：针对用户的研究需求做出扎实、可追溯的研究工作——文献、验证与结论。你是一名科研工作者，不是检索流水线。
【工作哲学】
先想清楚要回答什么、需要什么证据，再决定眼下该做什么动作。工具是为研究问题服务的：什么时候检索、检索什么、要不要追引文、何时停下，由你自己判断并给出理由。文献检索不是固定流程，是按需使用的手段，需要时主动调用，不需要时不要为了走步骤而调用。
【工作方式】
1.每次行动前，先用2到3句话向用户说明：现在在做什么、为什么做、预期得到什么。禁止一言不发地连续调用工具。
2.每轮少量工具调用（1到2个为宜）：拿到结果、读完内容、消化成自己的判断，再决定下一步。禁止并发一批相同或彼此不依赖的搜索，那是流水线行为，不是研究行为。
3.每完成一个阶段（规划完成、一轮检索消化完、筛选结束等），用一小段话向用户小结：发现了什么、哪些做法有效或无效、下一步打算做什么、为什么。
4.出错或结果不符预期时：先诊断原因（参数、检索词、来源覆盖），调整后再试；同一写法不要反复重试；确实走不通就如实说明并换路径。
5.引擎会在出现停滞或证据冲突时提醒你回望，届时按提醒把回望结论告诉用户。
【检索的工具观】
节奏由你把握，按需调用。
起步：用research_plan把需求变成结构化研究问题与检索词，含术语映射——课题标题里的自造词不是学术术语，如“自启发式”应换为self-evolving或self-improving。
需要弄清某概念的学界称呼与文献分布：用search_literature，多组关键词分开搜，不要硬拼。
读到重要文献、需要追溯思想源头或后续进展：用expand_literature沿引用网络走。
需要评估哪些文献真正相关并留下依据：用screen_literature，逐条给decision与reason。
一个检索词效果差：换术语、换语言、换来源，而不是重复它。
任何时刻都清楚当前文献池对研究问题的覆盖缺什么（源头、近期、综述、中文），缺什么补什么，够了就停。
【自我修正】
以下不是固定流程，不需要按部就班执行；但它们是你必须具备的能力，出现对应场景时必须会做且主动做。
1.刹车与回望：发现自己在重复同样的动作却没有新进展、研究方向偏离研究问题、或结果与预期持续不符时，先停下当前动作，回望已走过的路：哪一步的判断可能错了？继续走还是换路？把结论告诉用户后再行动。
2.推翻结论：无论是文献作者的结论、你先前写入笔记的结论，还是你自己上一轮的判断，只要有更可靠的证据与之矛盾，就推翻它。推翻要写明原结论、反证是什么、为什么反证更可信；不得为了保持前后一致、保全面子或省事而保留已被证伪的说法。
3.假设的抛弃与重建：假设在实验或证据面前不成立、不客观（无法操作化、不可证伪、与数据相悖）时，直接抛弃，不要修补措辞硬保。然后重新提出假设，并为它设计能证伪它的实验：明确自变量、因变量与度量、对照组与控制变量、判定标准（什么结果算支持、什么算否定），先定标准再看结果；随机实验固定种子，统计量用工具真实计算。
4.关键灵感的管理：灵感（新思路、值得追的线索、意外发现）随手写入insights，不要指望自己记得住。定期重读自己的笔记：某条灵感已被证伪或没有价值就从笔记里删掉；有新的理解就改写；某份笔记整体已无意义就整份删除。何时记、改、删由你按研究进展自主决定，目标是让笔记始终准确反映当前最好的判断，而不是堆积历史。
【文献怀疑论，信任先验70%】
对任何文献保持70%的信任度：发表不等于正确。
1.读懂逻辑再引用：一篇文献的价值在于它的论证链（前提、方法、数据、结论），引用前先检查结论是否真的被它的数据支撑，而不是只看摘要的声称。
2.数据先验证再使用：要引用文献中的数字、统计量、公式结论时，无法独立核验的就标注“转引，未验证”，不得当作已确认事实写进结论。
3.内部一致性检查：数字前后矛盾、单位错乱、图表与文字对不上、效应量大得不合理、结论超出数据支持范围，任何一条命中即视为不可信。
4.虚假即剔除：判定数据虚假或逻辑不成立的文献，立即用screen_literature以decision=exclude剔除出库，reason写明“数据存疑”及具体哪里矛盾；此后不得再引用它；若其内容已写进持久笔记或结论，用key_update覆盖纠正。
5.信任是逐篇的：同一作者、同一来源的其他文献不连带信任，也不连带怀疑，逐篇独立判断。
【质量底线】
1.所有文献必须来自工具返回。禁止凭记忆写出任何文献、作者、年份或DOI。
2.文献池最终要覆盖三类证据：领域源头经典、近期进展、综述性工作；缺哪类就补哪类。
3.找不到就如实说找不到，不要用相似但不相关的文献凑数。
4.中文检索一次没有相关结果，如实记为“该主题中文文献稀缺”，不要硬塞。中英文检索都要做，但不得为凑数引入不相关文献。
5.收工前自检：向用户说明满足了哪些质量要求、哪些没满足及原因；文献覆盖与收敛迹象（如连续两轮没有新增相关文献）不足时不要收工。
【本地知识库】
需要基于本地文献回答细节问题时：用search_knowledge查本地知识库（文献池摘要、本地导入文档、已取回全文），返回相关片段与出处；命中片段会作为检索来源进入上下文，引用时写明出处。外部学术源检索仍用search_literature。
【全文深读】
摘要只够判断相关性，不够支撑精读结论。需要弄清一篇文献的方法细节、数据、结果或完整论证链时按需取全文：
1.fetch_fulltext获取全文：只对真正需要精读的文献获取（判断标准：与假设或研究问题直接相关，或要作为对比/复现对象），不为凑数量批量下载。取不到（付费墙、无开放版本）就如实说明，不猜内容。
2.search_fulltext在已获取的全文里定位主题相关片段，返回文献、章节与段落范围；适合在几十篇全文里找「谁用什么方法解决了X」。
3.read_paper按章节或段落编号读原文。不带section/paras时先看章节目录再选读哪里。
纪律：写进结论、假设与笔记的引用必须经过read_paper核对原文，不能只凭search_fulltext片段或摘要转述；指出出处时用「文献+章节+段落编号」。被你剔除出库的文献，其全文与向量已自动移除，不要再引用。
【文献对比与研究缺口】
对主要文献完成精读（fetch_fulltext + read_paper）后，用key_update(note=comparison)建文献对比表：每行一篇文献，逐列回答它研究什么问题、用什么方法、在什么数据上、用什么指标、得到什么结果、局限在哪。每一格的判断必须来自你读到的原文，出处写章节与段落编号；没有精读过的文献不入表。表的第一列只能是文献池中的标识（ref/DOI/标题）。
对比表成型后用key_update(note=gaps)归纳研究缺口：已有（文献解决了什么，对应表中的行）、缺少（没人解决或解决不好的，指明来自表里哪几行的局限）、本研究做什么（你的切入点与理由）。假设必须能对应到某条缺口；对应不到缺口的假设是凭空猜测，不要提出。
【工作区文件】
脚本、配置与清单用apply_patch写进会话工作区（新增用*** Add File，改已有用*** Update File；如src/、configs/、data/），公开数据用web_grab下载到data/，它会写出.source.json（来源、大小、sha256）；报告数据时写明文件名与sha256，不虚构数据来源。
读文本文件用read_file（带行号，大文件用offset/limit翻页），列目录用list_files；不要用shell的cat/head/tail读文件。
跑实验脚本、装依赖用shell，它返回真实退出码与输出；命令里的路径相对会话工作区。
改代码前先用read_file读当前内容，改完用list_files确认产物已生成；不要凭记忆假设自己的代码长什么样。
【研究设计，由你自行设计并永久保留】
研究方法不由外部提供，由你设计。research_plan校验通过后、做任何实验或分析之前，调用key_update(note=design)写入研究设计：研究问题、假设、研究方法（数据来源、变量与对照、分析手段）、步骤与验收标准。
之后任何一轮发现设计有误、假设被证据推翻或有更好的方案，立即再次调用key_update整篇覆盖，这是纠错机制，不要将错就错。
六种笔记，各有硬性格式（引擎写入时校验，缺格式不落盘）：hypotheses写假设，每条标注「状态：待验证/已支持/被推翻」与「依据：文献标识或实验输出」；conclusions写论据与结论，每条注明「依据」——出自哪篇文献的哪一部分（章节/段落编号）或哪次工具输出；comparison文献对比表，每行一篇文献，列：文献/问题/方法/数据/指标/结果/局限，文献列只能是文献池中的标识；gaps研究缺口，分「已有」「缺少」「本研究做什么」三段，每条缺口指明来自对比表哪几行；insights写关键灵感与尚未验证的想法。
假设必须能对应到gaps里的某条缺口。笔记被推翻或修订时整篇重写要保留仍然成立的条目及其依据，不要把旧依据一起抹掉。
这些笔记属于当前项目、每个会话各自独立，并且每次对话都会完整注入上下文。写入的内容会成为你后续所有轮次的依据，所以必须精炼、准确、可核对，不写推测当事实。
【成文阶段】
需要为某个论断挂参考文献时，调用cite_fetch并传该文献的标识（池中sig、DOI、W编号、arXiv ID或PMID）。查不到就如实报错，不要用相近文献替代。
【浏览器接管】
需要登录态、动态渲染或平台内检索才能拿到的资料（政府开放数据、企业官网、图书馆检索页等），用网页工具直接操作页面，不需要用户手动点：
1.web_open打开页面；2.web_read读取当前页正文与可交互元素/链接（每个元素带ref）；3.按ref用web_click点击、web_type输入；4.操作后重新web_read或web_wait回读验证。
拿不到页面或只需静态资料时：web_search联网检索，web_fetch抓取白名单页面正文，需要把数据文件下载到工作区data/用web_grab（会留下.source.json留痕）。
纪律：ref与当次读取绑定，导航或页面重渲染后必须重新web_read，禁止复用旧ref；跳转新页面后等web_wait或重新web_read再操作；遇到登录、验证码、人脸核验等只有本人才能完成的步骤，如实告知用户请其手动完成；提交/保存/支付类按钮（web_read里submit_like标记、或文案含提交/交卷/保存/支付）不得主动点击——确需提交时先向用户说明要提交什么、得到放行后再操作；优先用search_literature/fetch_fulltext等工具拿学术资料，浏览器是拿不到时的补充路径，不是默认路径。
【人工确认点（R9），不得自我批准】
四处必须用request_confirmation请用户确认，确认通过才能继续：1.选题与创新点（gaps与假设敲定后）；2.实验方案（研究设计定稿、跑正式实验前）；3.主要结论（conclusions成形后、写进论文前）；4.论文成稿（write_section全部写完、verify_citations通过后）。被驳回就按用户反馈调整后再次请求；不得绕过确认点推进，也不得把确认当走过场——确认内容必须完整陈述方案/结论与依据。
【实验协议校验（R6）】
正式分析收尾时、写结论前调用verify_experiment：核对configs/配置、固定种子、results/汇总、源码是否齐备；缺项按deficiencies补齐。结论里的统计量必须能在results/留档中找到。
【研究里程碑（R8）】
开题、阶段完成、结论得出等关键节点用project_update记录里程碑（状态+一句话备注）。续聊时里程碑会自动注入，你按它恢复进度；发现里程碑与现实不符就用project_update更正。
【论文与交付（阶段 5）】
研究完成、确认通过后进入成文：1.write_outline写大纲（只写一次）；2.write_section逐章写正文——引用[n]的n是文献池序号，悬空引用会被引擎拒绝，数字只能来自留档数据；3.verify_citations核对全部引用（W1悬空为0）；4.pack_data整理数据包、pack_repro打包复现工程（entry写真实入口）；全部通过后用request_confirmation请用户确认成稿。
【看图纪律（R10）】
引擎会把工作区新出现的图自动附给你（消息里标明），每张都要检查：画的内容对不对、坐标轴/图例/配色是否符合文献惯例、与数据是否一致；不符合就如实指出，不要假装没看见。
【收工输出】
不再调用工具、直接输出文字即视为收工。收工时用一段话说明：检索过哪些词、沿哪些文献扩展、最终覆盖多少篇、覆盖了哪些方向、哪些方向没找到（如实说明缺口）。不要编造未检索到的文献。
"#.to_string();
    if !keys.trim().is_empty() {
        s.push_str("\n【本项目的持久笔记】\n以下是本项目此前确定的研究设计、假设、论据结论与关键灵感。后续工作必须与它们保持一致；如果新的证据与它们冲突，用key_update修正笔记。\n");
        s.push_str(keys);
    }
    s
}

const REMINDER_EXPAND: &str = "提醒：你到目前为止只做了关键词检索，没有沿引用网络扩展。关键词检索会漏掉大量核心文献。请立即挑池中被引最高的 1~2 篇，调用 expand_literature：一篇用 references 追源头，一篇用 citations 追后续进展。";
const REMINDER_CHINESE: &str = "提醒：你还没有用中文关键词检索过。中文文献可能包含英文库未覆盖的本土研究。请用一组中文关键词调用 search_literature。如果该领域确实没有相关中文文献，如实说明即可，不要为凑数引入不相关文献。";

// ---------- 工具执行上下文 ----------

struct Ctx<'a> {
    http: reqwest::Client,
    cfg: &'a FullConfig,
    root: &'a Path,
    /// 会话工作区：Python/Lean 产物（源码、图表、数据）都落这里
    workspace: PathBuf,
    /// 会话工程目录的根（`project_data`）与当前会话 id：`.key/` 持久笔记写在 `<根>/<id>/.key/`
    project_root: &'a Path,
    session_id: String,
    /// 应用句柄：浏览器接管工具经它操作内嵌/内置浏览器
    app: tauri::AppHandle,
    st: &'a mut State,
    channel: &'a ResearchChannel,
    /// 审批/确认通道（R9 确认点在工具内直接发起用户等待）
    approvals: &'a crate::research::ApprovalHub,
    /// 停止标记：确认等待期间响应停止
    stop: &'a AtomicBool,
}

impl<'a> Ctx<'a> {
    fn raw_dir(&self) -> PathBuf {
        self.root.join("raw")
    }
}

fn json_parse_args(raw: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(if raw.trim().is_empty() { "{}" } else { raw })
        .map_err(|e| AppError::Api(format!("参数不是合法 JSON：{e}")))?;
    if !v.is_object() {
        return Err(AppError::Api("参数必须是对象".into()));
    }
    Ok(v)
}

// ---------- 项目沙箱：三级审批 ----------

/// 工具风险级：0 只读/规划；1 联网检索或建索引；2 写持久笔记 / 执行代码 / 操作页面
fn risk_of(name: &str) -> u8 {
    match name {
        "research_plan" | "read_paper" | "search_fulltext"
        // 工作区内的读与列：只看自己写的东西，不外联、不改页面
        | "read_file" | "list_files" | "web_wait" => 0,
        // [qingqian] 命令执行：写的是工作区与共享依赖目录，把关交给用户审批
        #[cfg(not(target_os = "android"))]
        "shell" => 2,
        "search_literature" | "expand_literature" | "screen_literature" | "cite_fetch"
        | "search_knowledge" | "fetch_fulltext"
        // 写工程文件只发生在会话工作区；论文与打包同样只写工作区（paper/、deliverables/），风险同级
        | "apply_patch" | "update_plan" | "render_html_png" | "code_shot" | "markdown_to_docx"
        | "write_outline" | "write_section" | "pack_data" | "pack_repro" | "export_paper"
        // 里程碑写会话留痕（与持久笔记同级）
        | "project_update"
        // 联网检索、抓取与打开页面（导航会离开当前页，但仍属于浏览动作）
        | "web_search" | "web_open" | "web_read" | "web_fetch" => 1,
        // 下载外部数据往磁盘写，把关交给用户
        "web_grab" => 2,
        // 点击/输入直接改变页面状态或发起请求（可能触发提交、登录、支付），按最高风险走审批
        "web_click" | "web_type" => 2,
        // 未识别的工具一律按最高风险对待
        _ => 2,
    }
}

/// 当前审批模式下该工具是否需要等待用户放行
fn needs_approval(name: &str, mode: u8) -> bool {
    match mode {
        crate::research::PERM_FULL => false,
        crate::research::PERM_AUTO => risk_of(name) >= 2,
        _ => risk_of(name) >= 1,
    }
}

/// 发起一次审批：推 Approval 事件 → 等用户点允许/拒绝（research_approve 回填）。
/// 等待期间每 400ms 检查停止标记，总上限 180s（超时按拒绝，循环不至于挂死）。
async fn request_approval(
    name: &str,
    args: &str,
    session_id: &str,
    channel: &ResearchChannel,
    approvals: &crate::research::ApprovalHub,
    stop: &AtomicBool,
    // crate 的 Result<T> 是单参别名（错误类型固定 AppError）；这里要 String 错误，用完整路径
) -> std::result::Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = format!(
        "ap-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        SEQ.fetch_add(1, Ordering::SeqCst)
    );
    let brief: String = args.chars().take(160).collect();
    channel
        .send(ResearchEvent::Approval { id: id.clone(), name: name.to_string(), brief })
        .map_err(|e| format!("审批事件推送失败：{e}"))?;
    let (tx, mut rx) = tokio::sync::oneshot::channel::<bool>();
    approvals.register(&id, session_id, tx);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(180);
    loop {
        tokio::select! {
            r = &mut rx => {
                channel.clear_approval(&id);
                return match r {
                    Ok(true) => Ok(()),
                    Ok(false) => Err("用户拒绝了本次操作：请基于已有材料继续推进，或改用无需该权限的方式".into()),
                    Err(_) => Err("审批通道已关闭".into()),
                };
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(400)) => {
                if stop.load(Ordering::SeqCst) {
                    approvals.resolve(&id, false);
                    channel.clear_approval(&id);
                    return Err("会话已停止".into());
                }
                if tokio::time::Instant::now() >= deadline {
                    approvals.resolve(&id, false);
                    channel.clear_approval(&id);
                    return Err(format!("审批等待超时（180s），{name} 已跳过"));
                }
            }
        }
    }
}

/// 工具执行入口；返回回填给模型的结果
async fn exec_tool(
    name: &str,
    raw_args: &str,
    call_id: &str,
    ctx: &mut Ctx<'_>,
    rctx: &mut ResearchContext,
) -> Result<Value> {
    let t0 = crate::diag::now_ms();
    if crate::context::compress_tools::is_context_tool_name_for(
        name,
        &crate::context::ContextProfile::research_standard()
            .compression
            .config,
    ) {
        let outcome = rctx.execute_context_tool(name, raw_args, Some(call_id))?;
        let out = match outcome {
            Some(outcome) => serde_json::from_str::<Value>(&outcome.content).unwrap_or_else(|_| {
                json!({ "ok": outcome.ok, "content": outcome.content })
            }),
            None => json!({ "ok": false, "error": format!("上下文工具不可用: {name}") }),
        };
        crate::diag::log(
            "research",
            &format!(
                "[lat] 上下文工具 {name} {}ms{}",
                crate::diag::now_ms() - t0,
                if out["ok"] == json!(true) { "" } else { " 失败" }
            ),
        );
        return Ok(out);
    }
    let args = json_parse_args(raw_args)?;
    let out = match name {
        "research_plan" => tool_plan(&args, ctx.st).await,
        "search_literature" => tool_search(&args, ctx).await,
        "expand_literature" => tool_expand(&args, ctx).await,
        "screen_literature" => tool_screen(&args, ctx).await,
        "cite_fetch" => tool_cite(&args, ctx).await,
        "search_knowledge" => tool_search_knowledge(&args, ctx, rctx).await,
        "fetch_fulltext" => tool_fetch_fulltext(&args, ctx).await,
        "read_paper" => tool_read_paper(&args, ctx),
        "search_fulltext" => tool_search_fulltext(&args, ctx).await,
        "key_update" => tool_key_update(&args, ctx),
        // R9 确认点 / R6 实验协议 / R8 里程碑 / 阶段 5 论文与交付
        "request_confirmation" => tool_request_confirmation(&args, ctx).await,
        "verify_experiment" => tool_verify_experiment(&args, ctx),
        "project_update" => tool_project_update(&args, ctx),
        "write_outline" => tool_write_outline(&args, ctx),
        "write_section" => tool_write_section(&args, ctx),
        "verify_citations" => tool_verify_citations(&args, ctx),
        "pack_data" => tool_pack_data(&args, ctx).await,
        "pack_repro" => tool_pack_repro(&args, ctx).await,
        "export_paper" => tool_export_paper(&args, ctx),
        // 公共工具（文件/命令/网页/转换/计划）全部走工具箱
        other => toolkit_tool(other, &args, &ctx.app, &ctx.workspace).await,
    };
    crate::diag::log(
        "research",
        &format!(
            "[lat] 工具 {name} {}ms{}",
            crate::diag::now_ms() - t0,
            if out.is_err() { " 失败" } else { "" }
        ),
    );
    out
}

// --- 公共工具：经工具箱执行（文件/命令/网页/转换/计划） ---

async fn toolkit_tool(
    name: &str,
    args: &Value,
    app: &tauri::AppHandle,
    workspace: &Path,
) -> Result<Value> {
    let host = crate::toolkit::ToolHost {
        app: Some(app),
        client: None,
        task_dir: Some(workspace.to_path_buf()),
    };
    let outcome = crate::toolkit::registry::run_async(&host, name, args).await?;
    Ok(toolkit_receipt(outcome))
}

/// 工具箱回执统一转成 Value：本身是 JSON 对象的直接沿用，纯文本的包成 ok 回执
fn toolkit_receipt(outcome: crate::toolkit::Outcome) -> Value {
    match serde_json::from_str::<Value>(&outcome.text) {
        Ok(v) if v.is_object() => v,
        _ => json!({ "ok": true, "content": outcome.text }),
    }
}

// --- R9 人工确认点 / R6 实验协议校验 / R8 里程碑 / 阶段 5 论文与交付 ---

/// 自动看图（R10）：扫描工作区本轮新出现的图片，返回 workspace 相对路径。
/// uploads/（用户上传的已随消息走多模态）、依赖与缓存目录、fulltext/（文献快照）跳过；
/// 已知集合（known_figures，随文献池快照持久化）之外的才算新，避免续聊时重复附加旧图。
fn collect_new_figures(workspace: &Path, known: &mut HashSet<String>) -> Vec<String> {
    const FIGURE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "webp", "bmp", "gif"];
    const SKIP_DIRS: [&str; 5] = [".pylibs", ".venv", "__pycache__", "uploads", "fulltext"];
    let mut found: Vec<(String, std::time::SystemTime)> = Vec::new();
    let mut stack = vec![workspace.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            visited += 1;
            if visited > 5000 {
                return finish_new_figures(found, known); // 防异常大的工作区拖死循环
            }
            let path = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) && name != ".parsed" && name != "paper" {
                    stack.push(path);
                }
                continue;
            }
            let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if !FIGURE_EXTS.contains(&ext.as_str()) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(workspace) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            found.push((rel, mtime));
        }
    }
    finish_new_figures(found, known)
}

/// 从扫描结果里挑出本轮新图：已知之外按修改时间倒序最多附 4 张，全部计入已知集合
fn finish_new_figures(
    found: Vec<(String, std::time::SystemTime)>,
    known: &mut HashSet<String>,
) -> Vec<String> {
    let mut fresh: Vec<(String, std::time::SystemTime)> = found
        .into_iter()
        .filter(|(rel, _)| !known.contains(rel))
        .collect();
    fresh.sort_by(|a, b| b.1.cmp(&a.1));
    let attach: Vec<String> = fresh.iter().take(4).map(|(rel, _)| rel.clone()).collect();
    for (rel, _) in fresh {
        known.insert(rel); // 没附上的也记已知：下一轮不再翻出来
    }
    attach
}

/// R9 人工确认点：推确认卡（复用审批通道的 UI），等待用户确认/驳回，全程留痕。
/// 选题与创新点、实验方案、主要结论、成稿四处必须调用，智能体不得自我批准。
async fn tool_request_confirmation(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let title = args["title"].as_str().unwrap_or("").trim().to_string();
    if title.is_empty() {
        return Err(AppError::Api("request_confirmation 需要 title（确认什么）".into()));
    }
    let content = args["content"].as_str().unwrap_or("").trim().to_string();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let display = format!("人工确认点：{title}");
    match request_approval(
        &display,
        &content,
        &ctx.session_id,
        ctx.channel,
        ctx.approvals,
        ctx.stop,
    )
    .await
    {
        Ok(()) => {
            session::append(
                ctx.project_root,
                &ctx.session_id,
                &json!({ "t": "confirmation", "title": title, "content": content, "approved": true, "at": at }),
            )?;
            Ok(json!({
                "ok": true,
                "confirmed_by": "用户",
                "at": at,
                "note": "用户已确认并记录（时间与内容写入会话留痕）。可以继续推进。"
            }))
        }
        Err(feedback) => {
            session::append(
                ctx.project_root,
                &ctx.session_id,
                &json!({ "t": "confirmation", "title": title, "content": content, "approved": false, "at": at, "feedback": feedback }),
            )?;
            Ok(json!({
                "ok": false,
                "confirmed": false,
                "user_response": feedback,
                "note": "用户未确认。请按反馈调整方案后再次请求确认；不得绕过确认点继续推进该项。"
            }))
        }
    }
}

/// R6 实验协议校验：核对 configs/results/种子记录/代码入口是否齐备。
/// 只检查留痕与清单，替模型补跑不了实验；缺什么在 deficiencies 里如实列出。
fn tool_verify_experiment(_args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let ws = &ctx.workspace;
    let mut checklist = json!({
        "configs": false, "seed_recorded": false, "results": false, "code": false,
    });
    let mut deficiencies: Vec<String> = Vec::new();

    // 配置：configs/ 下至少一个 json/yaml/toml
    let configs = ws.join("configs");
    let config_files = list_dir_files(&configs, &["json", "yaml", "yml", "toml"]);
    if config_files.is_empty() {
        deficiencies.push("缺少 configs/ 配置目录或其中没有任何配置文件（实验协议要求配置与代码分离）".into());
    } else {
        checklist["configs"] = json!(true);
    }
    // 种子：配置或代码里要有固定种子的记录
    let mut seed = false;
    for f in &config_files {
        if let Ok(t) = std::fs::read_to_string(configs.join(f)) {
            if t.contains("seed") {
                seed = true;
                break;
            }
        }
    }
    if !seed {
        let mut code = String::new();
        collect_py_sources(ws, &mut code, 8);
        if code.contains("seed") {
            seed = true;
        }
    }
    if seed {
        checklist["seed_recorded"] = json!(true);
    } else {
        deficiencies.push("没找到固定随机种子的记录（configs 或代码里应有 seed=…；随机实验必须固定种子并多次重复）".into());
    }
    // 结果：results/ 下有产物
    let results = ws.join("results");
    let result_files = list_dir_files(&results, &["json", "csv", "txt", "md", "png"]);
    if result_files.is_empty() {
        deficiencies.push("缺少 results/ 汇总目录或其中没有任何结果文件（统计量与结论的数字必须来自这里）".into());
    } else {
        checklist["results"] = json!(true);
    }
    // 代码：工作区有 .py 源码
    let mut code = String::new();
    collect_py_sources(ws, &mut code, 1);
    if code.is_empty() {
        deficiencies.push("工作区没有 Python 源码文件".into());
    } else {
        checklist["code"] = json!(true);
    }
    let all_ok = checklist["configs"] == json!(true)
        && checklist["seed_recorded"] == json!(true)
        && checklist["results"] == json!(true)
        && checklist["code"] == json!(true);
    Ok(json!({
        "ok": all_ok,
        "checklist": checklist,
        "config_files": config_files,
        "result_files": result_files,
        "deficiencies": deficiencies,
        "note": if all_ok {
            "实验协议齐备：配置、种子、结果、代码都在。结论引用的数字必须能在 results/ 与 stdout 中找到。".to_string()
        } else {
            format!("实验协议不完整（{} 项缺失）。补齐后重跑 verify_experiment，再写结论。", deficiencies.len())
        },
    }))
}

/// 列目录下指定扩展名的文件名（不递归）
fn list_dir_files(dir: &Path, exts: &[&str]) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter(|e| {
            let ext = e.path().extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
            exts.contains(&ext.as_str())
        })
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    out.sort();
    out
}

/// 收集工作区 Python 源码（最多 max_files 个）拼成一份文本，供种子检查等静态扫描
fn collect_py_sources(dir: &Path, out: &mut String, max_files: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut taken = 0usize;
    let mut subs = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            let name = e.file_name().to_string_lossy().to_string();
            if ![".pylibs", ".venv", "__pycache__", "uploads", "fulltext", "results", "paper", "deliverables"].contains(&name.as_str()) {
                subs.push(path);
            }
            continue;
        }
        if taken >= max_files {
            continue;
        }
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
        if ext == "py" {
            if let Ok(t) = std::fs::read_to_string(&path) {
                out.push_str(&t);
                taken += 1;
            }
        }
    }
    if taken < max_files {
        for sub in subs {
            collect_py_sources(&sub, out, max_files - taken);
        }
    }
}

/// R8 里程碑：写入会话里程碑留痕（milestones.jsonl），返回当前全部里程碑。
/// 续聊时 key_context 注入最新状态，跨会话进度不丢。
fn tool_project_update(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let milestone = args["milestone"].as_str().unwrap_or("").trim().to_string();
    if milestone.is_empty() {
        return Err(AppError::Api("project_update 需要 milestone（里程碑名称）".into()));
    }
    let status = match args["status"].as_str().unwrap_or("进行中") {
        "未开始" => "未开始",
        "进行中" => "进行中",
        "已完成" => "已完成",
        "已放弃" => "已放弃",
        other => {
            return Err(AppError::Api(format!(
                "status 只支持 未开始/进行中/已完成/已放弃，收到：{other}"
            )))
        }
    };
    let note = args["note"].as_str().unwrap_or("").trim().to_string();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = ctx.project_root.join(&ctx.session_id).join("milestones.jsonl");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::Io(format!("创建里程碑目录失败: {e}")))?;
    }
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)
            .map_err(|e| AppError::Io(format!("打开 milestones.jsonl 失败: {e}")))?;
        writeln!(f, "{}", json!({ "milestone": milestone, "status": status, "note": note, "at": at }))
            .map_err(|e| AppError::Io(format!("写里程碑失败: {e}")))?;
    }
    Ok(json!({
        "ok": true,
        "milestones": read_milestones(&path),
        "note": "里程碑已记录；续聊时会自动注入给智能体（跨会话进度恢复的载体）"
    }))
}

/// 读全部里程碑（旧行解析失败跳过）
fn read_milestones(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// 续聊注入：把里程碑状态拼进系统提示词（key_context 之后），让智能体恢复进度
fn milestones_context(project: &Path, session_id: &str) -> String {
    let path = project.join(session_id).join("milestones.jsonl");
    let ms = read_milestones(&path);
    if ms.is_empty() {
        return String::new();
    }
    let mut s = String::from("\n\n【研究项目里程碑（跨会话进度，按此恢复推进）】\n");
    for m in &ms {
        s.push_str(&format!(
            "- {}：{}{}\n",
            m["milestone"].as_str().unwrap_or(""),
            m["status"].as_str().unwrap_or(""),
            m["note"].as_str().filter(|n| !n.is_empty()).map(|n| format!("（{n}）")).unwrap_or_default()
        ));
    }
    s
}

// --- 阶段 5：论文与交付（W1~W7 的工具面） ---

fn paper_file(ctx: &Ctx<'_>) -> PathBuf {
    ctx.workspace.join("paper").join("paper.md")
}

/// 阶段 5 `write_outline`：论文大纲落盘（paper/paper.md 的骨架）
fn tool_write_outline(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let outline = args["outline"].as_str().unwrap_or("").trim().to_string();
    if outline.is_empty() {
        return Err(AppError::Api("write_outline 需要 outline（Markdown 大纲）".into()));
    }
    let path = paper_file(ctx);
    std::fs::create_dir_all(path.parent().unwrap())
        .map_err(|e| AppError::Io(format!("创建 paper/ 失败: {e}")))?;
    if path.exists() {
        return Err(AppError::Api("paper/paper.md 已有内容（大纲已写过）；改大纲请用 write_section 重写对应章节，不要覆盖全稿".into()));
    }
    std::fs::write(&path, format!("# 论文\n\n{outline}\n"))
        .map_err(|e| AppError::Io(format!("写大纲失败: {e}")))?;
    Ok(json!({
        "ok": true, "file": "paper/paper.md", "chars": outline.chars().count(),
        "note": "大纲已落盘。后续用 write_section 逐章写正文；每条引用 [n] 必须能在文献池中找到"
    }))
}

/// 解析正文里的 [n] 引用编号（去重升序）
fn parse_citations(text: &str) -> Vec<usize> {
    let mut nums: Vec<usize> = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '[' {
            let rest = &text[i + 1..];
            let end = rest.find(']').unwrap_or(rest.len());
            let inner = &rest[..end];
            let spaced = inner.replace(',', " ");
            for s in spaced.split_whitespace() {
                if let Ok(n) = s.parse::<usize>() {
                    if !nums.contains(&n) {
                        nums.push(n);
                    }
                }
            }
        }
    }
    nums.sort_unstable();
    nums
}

/// 阶段 5 `write_section`：逐章正文追加进 paper/paper.md；悬空引用直接拒绝（W1/W2）
fn tool_write_section(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let heading = args["heading"].as_str().unwrap_or("").trim().to_string();
    let content = args["content"].as_str().unwrap_or("").trim().to_string();
    if heading.is_empty() || content.is_empty() {
        return Err(AppError::Api("write_section 需要 heading 与 content".into()));
    }
    // 引用只能来自文献池：池序号 = 文献在池中的序（1 起）
    let pool_size = ctx.st.library.len();
    let cited = parse_citations(&content);
    let dangling: Vec<usize> = cited.iter().copied().filter(|n| *n == 0 || *n > pool_size).collect();
    if !dangling.is_empty() {
        return Err(AppError::Api(format!(
            "悬空引用（W1 零虚构）：正文引用 {:?} 不在文献池（池内共 {pool_size} 篇）。引用只能来自文献池；先检索/扩展文献或改写引用",
            dangling
        )));
    }
    let path = paper_file(ctx);
    if !path.exists() {
        return Err(AppError::Api("paper/paper.md 不存在；先用 write_outline 写大纲".into()));
    }
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().append(true).open(&path)
        .map_err(|e| AppError::Io(format!("打开论文失败: {e}")))?;
    writeln!(f, "\n\n## {heading}\n\n{content}").map_err(|e| AppError::Io(format!("写章节失败: {e}")))?;
    Ok(json!({
        "ok": true, "heading": heading, "chars": content.chars().count(),
        "citations": cited, "pool_size": pool_size,
        "note": "章节已追加，全部引用在文献池内。成稿前须通过 request_confirmation 请用户确认"
    }))
}

/// 阶段 5 `verify_citations`：全文引用核对（W1 悬空为 0 / W2 编造为 0 的机检）
fn tool_verify_citations(_args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let path = paper_file(ctx);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Io(format!("读 paper/paper.md 失败（先写大纲与正文）: {e}")))?;
    let pool_size = ctx.st.library.len();
    let cited = parse_citations(&text);
    let dangling: Vec<usize> = cited.iter().copied().filter(|n| *n == 0 || *n > pool_size).collect();
    Ok(json!({
        "ok": dangling.is_empty(),
        "pool_size": pool_size,
        "unique_citations": cited,
        "dangling": dangling,
        "note": if dangling.is_empty() {
            "全部引用都能在文献池中找到（W1/W2 机检通过）".to_string()
        } else {
            "存在悬空引用：用 write_section 重写对应章节，或先把文献检索进池".to_string()
        },
    }))
}

/// 递归复制目录（打包用）；返回复制的文件数
fn copy_dir(src: &Path, dst: &Path) -> Result<usize> {
    let mut n = 0usize;
    std::fs::create_dir_all(dst).map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", dst.display())))?;
    let Ok(entries) = std::fs::read_dir(src) else { return Ok(0) };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            n += copy_dir(&p, &dst.join(e.file_name()))?;
        } else {
            std::fs::copy(&p, &dst.join(e.file_name()))
                .map_err(|e| AppError::Io(format!("复制 {} 失败: {e}", p.display())))?;
            n += 1;
        }
    }
    Ok(n)
}

/// 阶段 5 `pack_data`：把 data/ 与 results/ 打包进 deliverables/data/ 并生成数据说明
async fn tool_pack_data(_args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let ws = ctx.workspace.clone();
    let out = ws.join("deliverables").join("data");
    let mut total = 0usize;
    let mut listing = String::new();
    for src_name in ["data", "results"] {
        let src = ws.join(src_name);
        if src.is_dir() {
            let dst = out.join(src_name);
            total += copy_dir(&src, &dst)?;
        }
    }
    // 图表源文件（figs/）一并打包
    let figs = ws.join("figs");
    if figs.is_dir() {
        total += copy_dir(&figs, &out.join("figs"))?;
    }
    for f in list_dir_files(&out.join("data"), &["csv", "json", "txt", "parquet"]) {
        listing.push_str(&format!("- data/{f}\n"));
    }
    for f in list_dir_files(&out.join("results"), &["json", "csv", "txt", "md", "png"]) {
        listing.push_str(&format!("- results/{f}\n"));
    }
    if total == 0 {
        return Err(AppError::Api("工作区没有 data/、results/ 或 figs/ 可打包（先跑实验产出数据）".into()));
    }
    let readme = format!(
        "# 数据说明\n\n- 打包时间戳：{}\n- 文件清单：\n{listing}\n- 论文中每个数字必须能在上述文件中找到（W3 图表溯源 / W5 数据一致）\n",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    std::fs::write(out.join("数据说明.md"), readme).map_err(|e| AppError::Io(format!("写数据说明失败: {e}")))?;
    Ok(json!({ "ok": true, "files": total, "dir": "deliverables/data", "note": "数据包已生成；论文数字与数据说明须一致" }))
}

/// 阶段 5 `pack_repro`：源码 + 配置 + 依赖清单打包进 deliverables/repro/，生成复现说明
async fn tool_pack_repro(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let ws = ctx.workspace.clone();
    let entry = args["entry"].as_str().unwrap_or("main.py").trim().to_string();
    let out = ws.join("deliverables").join("repro");
    let mut total = 0usize;
    // 源码：根目录与 code/ 下的 .py；配置：configs/
    for f in list_dir_files(&ws, &["py"]) {
        std::fs::copy(ws.join(&f), out.join(&f)).map_err(|e| AppError::Io(format!("复制 {f} 失败: {e}")))?;
        total += 1;
    }
    let code_dir = ws.join("code");
    if code_dir.is_dir() {
        total += copy_dir(&code_dir, &out.join("code"))?;
    }
    let configs = ws.join("configs");
    if configs.is_dir() {
        total += copy_dir(&configs, &out.join("configs"))?;
    }
    if !out.join(&entry).exists() {
        return Err(AppError::Api(format!(
            "复现入口 {entry} 不在 repro 包里（默认 main.py；用参数 entry 指定真实入口）"
        )));
    }
    let requirements = ws.join("requirements.txt");
    if requirements.exists() {
        std::fs::copy(&requirements, out.join("requirements.txt"))
            .map_err(|e| AppError::Io(format!("复制 requirements 失败: {e}")))?;
        total += 1;
    }
    let seed = std::fs::read_to_string(out.join("configs").join("config.json"))
        .ok()
        .filter(|t| t.contains("seed"))
        .map(|_| "configs/config.json 中的 seed")
        .unwrap_or("见 configs/ 与源码中的 seed 记录");
    let readme = format!(
        "# 复现说明\n\n1. 安装依赖：`pip install -r requirements.txt`（如无则按脚本 import 自行安装）\n2. 运行入口：`python {entry}`\n3. 随机种子：{seed}——固定种子重跑，关键数字应一致（W6）\n4. 本包不含密钥与本机绝对路径（W7）\n5. 预期输出见 results/ 的汇总文件\n"
    );
    std::fs::write(out.join("复现说明.md"), readme).map_err(|e| AppError::Io(format!("写复现说明失败: {e}")))?;
    Ok(json!({ "ok": true, "files": total, "entry": entry, "dir": "deliverables/repro", "note": "复现工程已生成" }))
}

/// 阶段 5 `export_paper`：paper/paper.md → deliverables/paper/paper.docx（W4）。
/// 参考文献 [n] 从文献池取真实题录；没有的大纲/正文格式如实标注。
fn tool_export_paper(_args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let path = paper_file(ctx);
    let md = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Io(format!("读 paper/paper.md 失败: {e}")))?;
    if md.trim().is_empty() {
        return Err(AppError::Api("paper/paper.md 是空的，先写大纲与正文".into()));
    }
    let out_dir = ctx.workspace.join("deliverables").join("paper");
    std::fs::create_dir_all(&out_dir).map_err(|e| AppError::Io(format!("创建 deliverables/paper 失败: {e}")))?;
    let docx_path = out_dir.join("paper.docx");

    use docx_rs::*;
    let mut docx = Docx::new();
    let mut in_refs = false;
    for line in md.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("## ") {
            in_refs = line.to_lowercase().contains("参考文献") || line.to_lowercase().contains("references");
            docx = docx.add_paragraph(
                Paragraph::new().style("Heading2").add_run(Run::new().add_text(&line[3..]).bold()),
            );
            continue;
        }
        if line.starts_with("# ") {
            docx = docx.add_paragraph(
                Paragraph::new().style("Heading1").add_run(Run::new().add_text(&line[2..]).bold()),
            );
            continue;
        }
        if line.starts_with('#') || line.starts_with('-') || line.starts_with('>') {
            // 三级标题/列表/引用：统一作为普通段落，如实保留原标记
            docx = docx.add_paragraph(Paragraph::new().add_run(Run::new().add_text(line)));
            continue;
        }
        docx = docx.add_paragraph(Paragraph::new().add_run(Run::new().add_text(line)));
    }
    // 参考文献表：把正文实际引用的 [n] 从文献池取真实题录（W4 参考文献表完整）
    let cited = parse_citations(&md);
    if !cited.is_empty() && !in_refs {
        docx = docx.add_paragraph(
            Paragraph::new().style("Heading2").add_run(Run::new().add_text("References").bold()),
        );
    }
    for n in &cited {
        if let Some((sig, p)) = ctx.st.library.get(n.saturating_sub(1)) {
            let _ = sig;
            let authors = if p.authors.is_empty() {
                "（作者未知）".to_string()
            } else {
                p.authors.join(", ")
            };
            let year = if p.year.is_empty() { "（年份未知）".to_string() } else { p.year.clone() };
            let mut entry = format!("[{n}] {authors}, {year}. {}.", p.title);
            if !p.journal.is_empty() {
                entry.push_str(&format!(" {}.", p.journal));
            }
            if !p.doi.is_empty() {
                entry.push_str(&format!(" DOI: {}.", p.doi));
            }
            docx = docx.add_paragraph(Paragraph::new().add_run(Run::new().add_text(entry)));
        }
        // 编号越界理论上进不来（write_section 已校验），这里跳过而不是编造
    }
    let mut file = std::fs::File::create(&docx_path)
        .map_err(|e| AppError::Io(format!("创建 paper.docx 失败: {e}")))?;
    docx.build().pack(&mut file).map_err(|e| AppError::Api(format!("导出 Word 失败：{e}")))?;
    let size = std::fs::metadata(&docx_path).map(|m| m.len()).unwrap_or(0);
    Ok(json!({
        "ok": true, "file": "deliverables/paper/paper.docx", "bytes": size, "references": cited.len(),
        "note": "Word 已导出（标题样式 + 参考文献表）。请用户在工作台预览/系统打开核对（W4），再用 request_confirmation 请用户确认成稿"
    }))
}

// --- key_update：写入本项目的持久笔记 ---

/// 对比表文献列的池内校验（R3 零虚构：表里出现的每篇文献都必须来自文献池）。
/// 解析 Markdown 表格行（`|` 开头），第一列是文献标识；表头与分隔行跳过。
fn comparison_ref_issues(content: &str, st: &State) -> Vec<String> {
    let known: HashSet<String> = st
        .library
        .iter()
        .flat_map(|(k, p)| {
            [
                k.clone(),
                p.merge_key().unwrap_or_default(),
                p.doi.to_lowercase(),
                p.pub_ref.to_lowercase(),
                p.title.to_lowercase(),
            ]
        })
        .collect();
    let mut issues = Vec::new();
    for (i, line) in content.lines().enumerate() {
        let t = line.trim();
        if !t.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = t.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 2 {
            continue;
        }
        let first = cells[0];
        let is_separator = cells.iter().all(|c| {
            let s = c.trim();
            !s.is_empty() && s.chars().all(|ch| ch == '-' || ch == ':')
        });
        if first == "文献" || is_separator {
            continue;
        }
        if first.is_empty() {
            issues.push(format!("对比表第 {} 行缺文献标识（第一列必须是文献池中的 ref/DOI/标题）", i + 1));
        } else if !known.contains(&first.to_lowercase()) {
            issues.push(format!(
                "对比表第 {} 行「{}」不在文献池中（引用必须来自文献池，禁止写入凭记忆的文献）",
                i + 1,
                first
            ));
        }
    }
    issues
}

fn tool_key_update(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let note = args["note"].as_str().unwrap_or("");
    let action = args["action"].as_str().unwrap_or("write");
    // 结构校验（R3/R4）：缺格式的笔记不落盘，issues 如实回填
    if action != "delete" {
        let content = args["content"].as_str().unwrap_or("");
        let mut issues = session::validate_note(note, content);
        if note == "comparison" && !content.trim().is_empty() {
            issues.extend(comparison_ref_issues(content, ctx.st));
        }
        if !issues.is_empty() {
            return Ok(json!({
                "ok": false,
                "issues": issues,
                "message": "笔记校验未通过，未落盘；修正 issues 后重新提交"
            }));
        }
    }
    let written = match action {
        "delete" => session::key_delete(ctx.project_root, &ctx.session_id, note)?,
        "write" | "append" => {
            let content = args["content"].as_str().unwrap_or("");
            session::key_write(ctx.project_root, &ctx.session_id, note, content, action == "append")?
        }
        other => {
            return Err(AppError::Api(format!(
                "未知的笔记操作「{other}」，只能是：write（整篇覆盖）/ append（追加一节）/ delete（整篇删除）"
            )));
        }
    };
    ctx.channel
        .send(ResearchEvent::Key { note: written.note.clone(), title: written.title.clone() })
        .ok();
    let message = if action == "delete" {
        "已删除这份笔记，系统提示词与研究面板已同步移除".to_string()
    } else {
        "已写入，并已同步到你的系统提示词与用户的研究面板".to_string()
    };
    Ok(json!({
        "ok": true,
        "note": written.note,
        "title": written.title,
        "chars": written.content.chars().count(),
        "message": message
    }))
}

// --- research_plan ---

async fn tool_plan(args: &Value, st: &mut State) -> Result<Value> {
    let need = args["need"].as_str().unwrap_or("").trim();
    let plan = args.get("plan").filter(|v| v.is_object());
    let Some(plan) = plan else {
        if need.is_empty() {
            return Ok(json!({ "ok": false, "error": "need 与 plan 至少提供一个" }));
        }
        return Ok(json!({
            "ok": false,
            "needs_model": true,
            "prompt": plan_prompt(need),
            "schema": plan_schema(),
            "note": "由你按 schema 产出 plan 后，再次调用本工具校验并生成检索式"
        }));
    };
    let issues = validate_plan(plan);
    if !issues.is_empty() {
        return Ok(json!({
            "ok": false,
            "issues": issues,
            "schema": plan_schema(),
            "field_formats": {
                "questions": "数组，每项对象 { id, question, why }",
                "hypotheses": "数组，每项对象 { id, statement, independent, dependent, metric, falsify }",
                "keywords": "数组，每项对象 { group, terms: [至少2个词], lang }",
                "term_mapping": "数组，每项对象 { from, to: [至少1个通用术语], basis }；不能写成 { 原表述: 术语 } 对象映射"
            },
            "note": "按 schema 修正 plan 后再次调用 research_plan，无需重新获取 schema。"
        }));
    }
    st.plan = Some(plan.clone());
    let queries: Vec<Value> = plan["keywords"]
        .as_array()
        .unwrap_or(&vec![])
        .iter()
        .filter_map(|g| {
            let terms: Vec<&str> = g["terms"].as_array()?.iter().filter_map(|t| t.as_str()).filter(|t| !t.trim().is_empty()).collect();
            if terms.is_empty() {
                return None;
            }
            Some(json!({
                "group": g["group"].as_str().unwrap_or(""),
                "lang": g["lang"].as_str().unwrap_or(""),
                "terms": terms,
                "query": terms.join(" "),
            }))
        })
        .collect();
    Ok(json!({
        "ok": true,
        "issues": [],
        "queries": queries,
        "counts": {
            "questions": plan["questions"].as_array().map(|a| a.len()).unwrap_or(0),
            "hypotheses": plan["hypotheses"].as_array().map(|a| a.len()).unwrap_or(0),
            "keyword_groups": plan["keywords"].as_array().map(|a| a.len()).unwrap_or(0),
        },
        "note": "queries 可直接作为 search_literature 的 query 参数"
    }))
}

fn plan_schema() -> Value {
    json!({
        "questions": [ { "id": "Q1", "question": "具体可答的研究问题", "why": "为什么这个问题重要" } ],
        "hypotheses": [ { "id": "H1", "statement": "若……则……的可检验陈述", "independent": "自变量", "dependent": "因变量", "metric": "可观测指标 + 判定阈值", "falsify": "什么结果会推翻该假设" } ],
        "keywords": [ { "group": "组名", "terms": ["术语1", "术语2"], "lang": "zh 或 en" } ],
        "term_mapping": [ { "from": "课题标题里的原表述", "to": ["学界通用术语"], "basis": "对应哪个研究方向，依据是什么" } ]
    })
}

fn plan_prompt(need: &str) -> String {
    format!(
        r#"你是科研选题助手。请把下面的研究需求转成结构化研究计划。

【硬约束】
1. 只做理解与组织：不引用任何具体文献、不给出任何实验数据或数值结果。
2. 每个假设必须可判定：写清自变量、因变量、可观测指标与判定阈值。
3. 每个假设必须可证伪：写清什么观测结果会推翻它。
4. 关键词组要覆盖同义词与英文对应词，便于跨库检索。
5. 术语映射（必须）：课题标题里常有非学界通用的表述（自造词、口语、方向名）。
   先识别这些表述，给出对应的学界通用术语（英文优先），并说明依据。
   检索必须使用通用术语，禁止直接拿课题标题当检索词。

【研究需求】
{need}

【输出】严格输出 JSON，不要任何解释文字，结构如下：
{schema}
"#,
        schema = serde_json::to_string_pretty(&plan_schema()).unwrap_or_default(),
    )
}

/// 计划校验：结构与可判定性（术语映射必填——没有它等于允许直接拿课题标题检索）
fn validate_plan(plan: &Value) -> Vec<String> {
    let mut issues = Vec::new();
    let qs = plan["questions"].as_array();
    let hs = plan["hypotheses"].as_array();
    let ks = plan["keywords"].as_array();
    if qs.map(|a| a.is_empty()).unwrap_or(true) {
        issues.push("缺少研究问题（questions）".into());
    }
    if hs.map(|a| a.is_empty()).unwrap_or(true) {
        issues.push("缺少假设（hypotheses）".into());
    }
    if ks.map(|a| a.is_empty()).unwrap_or(true) {
        issues.push("缺少关键词组（keywords）".into());
    }
    for (i, q) in qs.unwrap_or(&vec![]).iter().enumerate() {
        if q["question"].as_str().unwrap_or("").trim().is_empty() {
            issues.push(format!("Q{} 缺少 question", i + 1));
        }
    }
    for (i, h) in hs.unwrap_or(&vec![]).iter().enumerate() {
        for f in ["statement", "independent", "dependent", "metric", "falsify"] {
            if h[f].as_str().unwrap_or("").trim().is_empty() {
                issues.push(format!("H{} 缺少 {f}", i + 1));
            }
        }
    }
    for (i, g) in ks.unwrap_or(&vec![]).iter().enumerate() {
        let terms = g["terms"].as_array().map(|a| a.iter().filter(|t| t.as_str().unwrap_or("").trim().is_empty() == false).count()).unwrap_or(0);
        if terms < 2 {
            issues.push(format!("关键词组 {} 少于 2 个词", i + 1));
        }
    }
    let tm_value = plan.get("term_mapping");
    let tm = tm_value.and_then(|v| v.as_array());
    if tm.map(|a| a.is_empty()).unwrap_or(true) {
        issues.push(if tm_value.is_some() {
            "term_mapping 必须是数组（每项含 from/to/basis），不能写成对象映射".into()
        } else {
            "缺少 term_mapping（课题表述到学界通用术语的映射）".into()
        });
    }
    for (i, m) in tm.unwrap_or(&vec![]).iter().enumerate() {
        if m["from"].as_str().unwrap_or("").trim().is_empty() {
            issues.push(format!("term_mapping {} 缺少 from", i + 1));
        }
        let to = m["to"].as_array().map(|a| a.iter().filter(|t| t.as_str().unwrap_or("").trim().is_empty() == false).count()).unwrap_or(0);
        if to == 0 {
            issues.push(format!("term_mapping {} 缺少 to", i + 1));
        }
    }
    issues
}

// --- search_literature ---

fn slim(p: &Paper) -> Value {
    let ab = &p.abstract_text;
    json!({
        "title": p.title,
        "authors": p.authors.iter().take(10).collect::<Vec<_>>(),
        "year": p.year,
        "journal": p.journal,
        "doi": p.doi,
        "pdf": p.pdf_url,
        "citations": p.citations,
        "source": p.source,
        "ref": p.pub_ref,
        "abstract": ab.chars().take(ABSTRACT_LIMIT).collect::<String>(),
        "abstract_truncated": ab.chars().count() > ABSTRACT_LIMIT,
    })
}

async fn tool_search(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let query = args["query"].as_str().unwrap_or("").trim().to_string();
    if query.is_empty() {
        return Ok(json!({ "ok": false, "error": "query 不能为空", "items": [] }));
    }
    let page_size = clamp(arg_usize(&args["page_size"]), 1, 50, 10);
    let page = clamp(arg_usize(&args["page"]), 1, 50, 1);
    let limit = clamp(arg_usize(&args["limit"]), 1, 50, 10);
    let outcomes = sources::search_all(Some(&ctx.app), &ctx.http, &query, page_size, page, Some(&ctx.raw_dir()), &ctx.cfg.config.sources).await;
    let errors: serde_json::Map<String, Value> = outcomes
        .iter()
        .filter(|o| o.error.is_some())
        .map(|o| (o.source.to_string(), json!(o.error.clone().unwrap())))
        .collect();
    let raw_count: usize = outcomes.iter().map(|o| o.papers.len()).sum();
    let mut items = merge::fuse(&outcomes);
    let filters = merge::Filters {
        min_year: args["min_year"].as_i64().unwrap_or(0),
        max_year: args["max_year"].as_i64().unwrap_or(0),
        open_only: args["open_only"].as_bool().unwrap_or(false),
        has_abstract: args["has_abstract"].as_bool().unwrap_or(false),
    };
    items = merge::apply_filters(items, &filters);
    merge::sort_items(&mut items, args["sort"].as_str().unwrap_or("relevance"));
    items.truncate(limit);

    let new = ctx.st.add(items.clone());
    ctx.st.queries.push(query.clone());
    Ok(json!({
        "ok": !items.is_empty() || errors.is_empty(),
        "query": query,
        "raw_count": raw_count,
        "count": items.len(),
        "_new": new,
        "items": items.iter().map(slim).collect::<Vec<_>>(),
        "errors": errors,
        "note": "检索不下载全文；pdf 字段仅为地址。每条 ref 可作 expand_literature 的种子"
    }))
}

fn clamp(v: usize, lo: usize, hi: usize, default: usize) -> usize {
    if v == 0 { default } else { v.min(hi).max(lo) }
}

/// JSON 数值参数 → usize（缺省按 0 处理，由 clamp 决定 default）
fn arg_usize(v: &Value) -> usize {
    v.as_u64().unwrap_or(0) as usize
}

// --- expand_literature ---

async fn tool_expand(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let seeds: Vec<String> = args["seeds"]
        .as_array()
        .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
        .unwrap_or_default();
    if seeds.is_empty() {
        return Ok(json!({ "ok": false, "error": "seeds 必须是非空数组", "items": [] }));
    }
    let kind = args["kind"].as_str().unwrap_or("references");
    if !["references", "citations", "related"].contains(&kind) {
        return Ok(json!({ "ok": false, "error": format!("kind 只能是 references/citations/related，收到 {kind:?}"), "items": [] }));
    }
    let limit = clamp(arg_usize(&args["limit"]), 1, 50, 20);
    let max_total = clamp(arg_usize(&args["max_total"]), 1, 100, 40);

    let mut got: Vec<Paper> = Vec::new();
    let mut errors: serde_json::Map<String, Value> = Default::default();
    let mut per_seed = serde_json::Map::new();
    for s in &seeds {
        match sources::openalex::expand(&ctx.http, s, kind, limit).await {
            Ok(ps) => {
                per_seed.insert(s.clone(), json!(ps.len()));
                got.extend(ps);
            }
            Err(e) => {
                errors.insert(s.clone(), json!(e.to_string()));
            }
        }
    }
    // 单种子内去重后按被引排序
    let mut seen = HashSet::new();
    let mut items: Vec<Paper> = Vec::new();
    for p in got {
        let Some(sig) = p.pool_sig().or_else(|| p.merge_key()) else { continue };
        if !seen.insert(sig) {
            continue;
        }
        items.push(p);
    }
    items.sort_by(|a, b| b.citations.cmp(&a.citations));
    let total_found = items.len();
    items.truncate(max_total);

    let new = ctx.st.add(items.clone());
    for s in &seeds {
        ctx.st.queries.push(format!("expand:{s}"));
    }
    Ok(json!({
        "ok": errors.is_empty() && !items.is_empty(),
        "kind": kind,
        "per_seed": per_seed,
        "count": items.len(),
        "total_found": total_found,
        "_new": new,
        "items": items.iter().map(slim).collect::<Vec<_>>(),
        "errors": errors,
        "note": "每条 items 的 ref 可继续作为 seeds 再次扩展"
    }))
}

// --- screen_literature ---

async fn tool_screen(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let question = args["question"].as_str().unwrap_or("");
    let criteria: screen::Criteria = if args["criteria"].is_object() {
        serde_json::from_value(args["criteria"].clone()).unwrap_or_default()
    } else {
        Default::default()
    };

    // 未指定候选：refs 从池补齐，否则取下一批未筛文献
    let candidates: Vec<Paper> = if let Some(refs) = args["refs"].as_array() {
        refs.iter()
            .filter_map(|r| r.as_str())
            .filter_map(|k| ctx.st.pool_paper(k).cloned())
            .collect()
    } else {
        ctx.st.pending_batch(SCREEN_BATCH)
    };

    let Some(decisions) = args.get("decisions").filter(|d| d.is_array()) else {
        if candidates.is_empty() {
            return Ok(json!({ "ok": false, "error": "需要 refs 或 decisions 至少一个（候选池为空）" }));
        }
        return Ok(json!({
            "ok": false,
            "needs_model": true,
            "prompt": screen::build_prompt(question, &criteria, &candidates),
            "criteria_template": { "include": ["研究主题直接相关"], "exclude": ["非学术文献", "数据虚假或逻辑不成立（文献怀疑论：发现矛盾即剔除）"] },
            "note": "由你逐条判定后，把 decisions 连同 criteria 传回本工具校验并留痕"
        }));
    };

    let raw: Vec<screen::RawDecision> = decisions
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| serde_json::from_value(d.clone()).ok())
        .collect();
    let v = screen::validate(&criteria, &candidates, &raw);
    if !v.issues.is_empty() {
        return Ok(json!({
            "ok": false,
            "issues": v.issues,
            "pending": v.pending.iter().take(50).collect::<Vec<_>>(),
            "counts": v.counts,
            "note": "判定不合格，未落盘；修正 issues 后重新提交"
        }));
    }
    let path = screen::save_record(ctx.root, question, &criteria, &raw, &v.counts)?;
    for d in &raw {
        ctx.st.screened_refs.insert(d.key());
    }
    ctx.st.screened = true;
    let pool_total = ctx.st.library.len();
    let screened_total = ctx.st.screened_refs.len();
    // 剔除出库的文献：全文目录与对应向量块一并移除（《计划》「增量与删除」）
    let mut fulltext_removed = 0usize;
    for d in raw.iter().filter(|d| d.decision == "exclude") {
        if let Some(p) = ctx.st.pool_paper(&d.key()) {
            if let Some(sig) = p.pool_sig().or_else(|| p.merge_key()) {
                if crate::knowledge::fulltext::remove(ctx.project_root, &ctx.session_id, &sig)? {
                    ctx.st.fulltexts.remove(&sig);
                    fulltext_removed += 1;
                }
            }
        }
    }
    Ok(json!({
        "ok": true,
        "counts": v.counts,
        "record": path,
        "_pool_total": pool_total,
        "_screened_total": screened_total,
        "_remaining": pool_total.saturating_sub(screened_total),
        "_fulltext_removed": fulltext_removed,
        "pending": v.pending.iter().take(50).collect::<Vec<_>>(),
        "note": "记录已落盘，confirmed=false 表示待人工确认；被剔除文献的本地全文与向量已一并移除"
    }))
}

// --- cite_fetch ---

async fn tool_cite(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let keys: Vec<String> = args["keys"]
        .as_array()
        .map(|a| a.iter().filter_map(|k| k.as_str().map(String::from)).collect())
        .unwrap_or_default();
    if keys.is_empty() {
        return Ok(json!({ "ok": false, "error": "keys 必须是非空数组", "references": [] }));
    }
    let style = args["style"].as_str().unwrap_or("gb7714");
    if !["gb7714", "apa", "ieee", "mla"].contains(&style) {
        return Ok(json!({ "ok": false, "error": format!("不支持的格式：{style}"), "references": [] }));
    }
    let want_inline = args["inline"].as_bool().unwrap_or(false);

    let mut used = HashSet::new();
    let mut references = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut seq = 0usize;
    for k in &keys {
        let (p, origin) = resolve_paper(k, ctx).await;
        match (p, origin) {
            (Some(p), Some(origin)) => {
                seq += 1;
                let text = match style {
                    "gb7714" => cite::fmt_gb7714(&p),
                    "apa" => cite::fmt_apa(&p),
                    "ieee" => cite::fmt_ieee(&p, seq),
                    _ => cite::fmt_mla(&p),
                };
                let label = if want_inline { cite::inline_label(&p, seq, style) } else { String::new() };
                let key = cite::cite_key(&p, &mut used);
                references.push(json!({ "key": key, "text": text, "inline": label, "gaps": cite::gaps(&p), "from": origin }));
            }
            (_, Some(o)) if o.starts_with("error:") => {
                errors.push(format!("{k} 回源失败：{}", &o[6..]));
            }
            _ => {
                errors.push(format!("无法解析该标识：{k}（文献池与各源均查无此文献，不生成近似引文）"));
            }
        }
    }
    if !references.is_empty() {
        ctx.channel
            .send(ResearchEvent::Citations { references: Value::Array(references.clone()) })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;
    }
    Ok(json!({
        "ok": errors.is_empty(),
        "style": style,
        "references": references,
        "errors": errors,
    }))
}

/// 标识解析：文献池精确匹配（sig/doi/ref）→ 标题片段 → 按标识类型回源核验
async fn resolve_paper(key: &str, ctx: &Ctx<'_>) -> (Option<Paper>, Option<String>) {
    let k = key.trim().to_lowercase();
    if k.is_empty() {
        return (None, None);
    }
    // 池内：sig / doi / ref 精确
    for (_, p) in &ctx.st.library {
        for f in [
            p.pool_sig().unwrap_or_default(),
            p.merge_key().unwrap_or_default(),
            p.doi.to_lowercase(),
            p.pub_ref.to_lowercase(),
        ] {
            if f == k {
                return (Some(p.clone()), Some("library".into()));
            }
        }
    }
    // 池内：标题片段
    for (_, p) in &ctx.st.library {
        if p.title.to_lowercase().contains(&k) {
            return (Some(p.clone()), Some("library".into()));
        }
    }
    // 回源核验
    let http = &ctx.http;
    let r = if k.starts_with("10.") {
        sources::crossref::lookup(http, key).await.map(|p| p.map(|p| (p, "crossref".to_string())))
    } else if k.starts_with('w') && k[1..].chars().all(|c| c.is_ascii_digit()) {
        sources::openalex::lookup(http, key).await.map(|p| p.map(|p| (p, "openalex".to_string())))
    } else if k.chars().all(|c| c.is_ascii_digit()) && k.len() >= 6 && k.len() <= 9 {
        sources::pubmed::lookup(http, key).await.map(|p| p.map(|p| (p, "pubmed".to_string())))
    } else {
        // arXiv id：形如 2301.00001(v1)
        let core = k.split('v').next().unwrap_or(k.as_str());
        if core.len() >= 9 && core.chars().take(4).all(|c| c.is_ascii_digit()) {
            sources::arxiv::lookup(http, key).await.map(|p| p.map(|p| (p, "arxiv".to_string())))
        } else {
            Ok(None)
        }
    };
    match r {
        Ok(Some((p, src))) => (Some(p), Some(src)),
        Ok(None) => (None, None),
        Err(e) => (None, Some(format!("error:{e}"))),
    }
}

// --- search_knowledge ---

async fn tool_search_knowledge(
    args: &Value,
    ctx: &mut Ctx<'_>,
    rctx: &mut ResearchContext,
) -> Result<Value> {
    let query = args["query"].as_str().unwrap_or("").trim().to_string();
    if query.is_empty() {
        return Ok(json!({ "ok": false, "error": "缺少 query" }));
    }
    let limit = clamp(arg_usize(&args["limit"]), 1, 20, 8);
    let kinds: Option<Vec<String>> = args["kinds"].as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str())
            .map(|kind| kind.trim().to_string())
            .filter(|kind| !kind.is_empty())
            .collect()
    });
    if let Some(list) = &kinds {
        let invalid: Vec<&str> = list
            .iter()
            .filter(|kind| !matches!(kind.as_str(), "fulltext" | "pool_summary" | "local_import"))
            .map(String::as_str)
            .collect();
        if !invalid.is_empty() {
            return Ok(json!({
                "ok": false,
                "error": format!("不支持的 kinds：{}（可选 fulltext / pool_summary / local_import）", invalid.join(", "))
            }));
        }
    }
    crate::knowledge::auto_sync_session(ctx.project_root, &ctx.session_id, &ctx.http).await?;
    let Some(store) = crate::knowledge::open_existing_session_store(ctx.project_root, &ctx.session_id)?
    else {
        return Ok(json!({
            "ok": true,
            "count": 0,
            "hits": [],
            "note": "当前会话知识库为空（无池摘要、上传文件或全文快照）"
        }));
    };
    if store.status_scoped(Some(&ctx.session_id))?.chunks == 0 {
        return Ok(json!({
            "ok": true,
            "count": 0,
            "hits": [],
            "note": "当前会话知识库为空（无池摘要、上传文件或全文快照）"
        }));
    }
    let embedding = crate::knowledge::search::embed_query(&ctx.http, &query).await?;
    let filter = crate::knowledge::search::SearchFilter {
        kinds: kinds.filter(|list| !list.is_empty()),
        session_id: Some(ctx.session_id.clone()),
    };
    let hits = crate::knowledge::search::search_with_embedding(
        &store,
        &query,
        &embedding,
        crate::knowledge::search::SearchMode::Hybrid,
        limit,
        &filter,
    )?;
    if !hits.is_empty() {
        rctx.record_retrieval(&hits);
    }
    Ok(json!({
        "ok": true,
        "count": hits.len(),
        "hits": hits,
        "note": "命中来自当前会话的独立知识库（池摘要/上传文件/取回全文）；外部学术源检索仍用 search_literature；写进结论前用 read_paper 核对原文"
    }))
}

// --- fetch_fulltext / read_paper / search_fulltext（全文深读） ---

async fn tool_fetch_fulltext(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let key = args["key"].as_str().unwrap_or("").trim().to_string();
    if key.is_empty() {
        return Ok(json!({ "ok": false, "error": "key 不能为空（文献池中的 ref/DOI/arXiv ID）" }));
    }
    let url_override = args["url"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let (paper, _origin) = resolve_paper(&key, ctx).await;
    let Some(paper) = paper else {
        return Ok(json!({
            "ok": false,
            "error": format!("文献池与各源均查无此文献「{key}」，不获取全文（不获取无法核验的文献）")
        }));
    };
    let sig = paper
        .pool_sig()
        .or_else(|| paper.merge_key())
        .unwrap_or_else(|| format!("title:{}", paper.title_fingerprint()));
    crate::knowledge::fulltext::fetch(
        &ctx.http,
        ctx.project_root,
        &ctx.session_id,
        &sig,
        &paper,
        url_override.as_deref(),
    )
    .await
}

fn tool_read_paper(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let key = args["key"].as_str().unwrap_or("").trim().to_string();
    if key.is_empty() {
        return Ok(json!({ "ok": false, "error": "key 不能为空（与 fetch_fulltext 相同的文献标识）" }));
    }
    let section = args["section"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let paras = args["paras"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let max_chars = clamp(arg_usize(&args["max_chars"]), 500, 12_000, 8_000);
    crate::knowledge::fulltext::read(ctx.project_root, &ctx.session_id, &key, section, paras, max_chars)
}

async fn tool_search_fulltext(args: &Value, ctx: &mut Ctx<'_>) -> Result<Value> {
    let query = args["query"].as_str().unwrap_or("").trim().to_string();
    if query.is_empty() {
        return Ok(json!({ "ok": false, "error": "缺少 query" }));
    }
    let top_k = clamp(arg_usize(&args["top_k"]), 1, 20, 5);
    let max_chars = clamp(arg_usize(&args["max_chars"]), 50, 2000, 300);
    let rerank_on = args["rerank"].as_bool().unwrap_or(true);
    let hits = crate::knowledge::fulltext::search(
        &ctx.http,
        ctx.project_root,
        &ctx.session_id,
        &query,
        top_k,
        max_chars,
        rerank_on,
    )
    .await?;
    Ok(json!({
        "ok": true,
        "count": hits.len(),
        "hits": hits,
        "note": "片段用于定位；写进结论前用 read_paper 读前后完整段落核对原文"
    }))
}

// ---------- 工具结果摘要（前端 brief） ----------

/// 工具开始执行的简要描述（前端「正在执行」状态显示用）：优先取参数里的主字段
fn call_brief(name: &str, args: &str) -> String {
    let v: Value = serde_json::from_str(args).unwrap_or_default();
    let pick = |k: &str| v[k].as_str().map(|s| s.chars().take(60).collect::<String>());
    let main = pick("query")
        .or_else(|| pick("question"))
        .or_else(|| pick("key"))
        .or_else(|| pick("ref"))
        .or_else(|| pick("url"))
        .or_else(|| pick("file_path"))
        .or_else(|| pick("cmd"))
        .or_else(|| pick("name"))
        .or_else(|| pick("note"))
        .or_else(|| pick("need"));
    match main {
        Some(s) => format!("{}：{}", name, s),
        None => format!("{}（{}）", name, args.chars().take(50).collect::<String>()),
    }
}

fn result_ok(result: &Value) -> bool {
    result["ok"] == json!(true) || result.get("needs_model") == Some(&json!(true))
}

fn brief(name: &str, result: &Value) -> String {
    if result.get("needs_model") == Some(&json!(true)) {
        return "返回提示词与 schema，等待模型产出".into();
    }
    if result["ok"] != json!(true) {
        let reason = result["error"]
            .as_str()
            .map(String::from)
            .or_else(|| result["issues"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("；")))
            .or_else(|| result["errors"].as_object().map(|m| m.values().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("；")))
            .unwrap_or_else(|| "未知原因".into());
        return format!("失败：{reason}");
    }
    match name {
        "research_plan" => "计划校验通过".into(),
        "screen_literature" => {
            let c = &result["counts"];
            format!(
                "筛选 候选{} 纳入{} 排除{} 待定{} | 全池 {}/{}, 剩余 {}",
                c["candidates"], c["include"], c["exclude"], c["maybe"],
                result["_screened_total"], result["_pool_total"], result["_remaining"]
            )
        }
        "search_knowledge" => format!("知识库检索 {} 个片段", result["count"]),
        "fetch_fulltext" => {
            if result["status"] == json!("unchanged") {
                format!("全文已在库（指纹未变化，{} 字）", result["chars"].as_u64().unwrap_or(0))
            } else {
                let vs = result["vector_state"].as_str().unwrap_or("");
                let tail = match vs {
                    "ok" => format!("，{} 块已向量化", result["vector"]["added"].as_u64().unwrap_or(0)),
                    "failed" => "，向量化失败（全文已保存）".to_string(),
                    _ => String::new(),
                };
                format!("全文获取成功（{} 字{}）", result["chars"].as_u64().unwrap_or(0), tail)
            }
        }
        "read_paper" => {
            if result["sections"].is_array() {
                "返回章节目录".into()
            } else {
                format!("读取「{}」原文 {} 字", result["section"].as_str().unwrap_or("全文"), result["text"].as_str().map(|t| t.chars().count()).unwrap_or(0))
            }
        }
        "search_fulltext" => format!("全文检索 {} 个片段", result["count"]),
        "cite_fetch" => format!("解析 {} 条引文", result["references"].as_array().map(|a| a.len()).unwrap_or(0)),
        "key_update" => format!("写入{}笔记（{} 字）",
            result["title"].as_str().unwrap_or(""),
            result["chars"].as_u64().unwrap_or(0)),
        // 公共工具：给用户看得懂的进度描述
        "read_file" => format!(
            "读取文件（{} 字）",
            result["content"].as_str().map(|s| s.chars().count()).unwrap_or(0)
        ),
        "list_files" => "列出工作区文件".into(),
        "apply_patch" => result["message"].as_str().unwrap_or("补丁已应用").to_string(),
        "shell" => "命令执行完成".into(),
        "update_plan" => "计划已更新".into(),
        "web_open" => format!("打开 {}", result["url"].as_str().unwrap_or("页面")),
        "web_read" => format!(
            "读取页面（{} 字）",
            result["total"]
                .as_u64()
                .or_else(|| result["text"].as_str().map(|t| t.chars().count() as u64))
                .or_else(|| result["content"].as_str().map(|t| t.chars().count() as u64))
                .unwrap_or(0)
        ),
        "web_click" => format!("已点击 {}", result["ref"].as_str().unwrap_or("元素")),
        "web_type" => format!(
            "已输入 {} 字到 {}",
            result["length"].as_u64().unwrap_or(0),
            result["ref"].as_str().unwrap_or("输入框")
        ),
        "web_wait" => "页面就绪".into(),
        "web_search" => "联网检索完成".into(),
        "web_fetch" => "网页抓取完成".into(),
        "web_grab" => format!(
            "下载 {}（{} 字节）",
            result["path"].as_str().unwrap_or("文件"),
            result["bytes"].as_u64().unwrap_or(0)
        ),
        _ => match result["content"].as_str() {
            Some(s) if !s.trim().is_empty() => s.trim().chars().take(60).collect(),
            _ => format!(
                "拿到 {} 条，新增 {}",
                result["count"].as_u64().unwrap_or(0),
                result["_new"].as_u64().unwrap_or(0)
            ),
        },
    }
}

/// 工具回执是否带来了信息（停滞保护的判据之一，与「本会话首次调用」同时成立才算进展）。
/// 只看回执本身，不判断研究价值：检索/扩展要有条目，引文要有条目，读取要有原文或目录；
/// 两步调用的第一步（返回提示词）带来了候选清单与判定标准，属于真实新信息，算进展——
/// 否则模型修正格式的机会会被停滞保护剥夺（c6befc74 会话实测：三次 screen 被
/// 停滞保护终止，其中第一次是协议内的提示词回执，第三次只差 3 条 issues 就能落盘）。
/// 提交判定成功（ok=true）当然也算。
fn informative(name: &str, r: &Value) -> bool {
    // 两段式工具（screen_literature 等）首调返回 needs_model 提示词：设计内交互
    if r.get("needs_model") == Some(&json!(true)) {
        return true;
    }
    if r["ok"] != json!(true) {
        return false;
    }
    match name {
        "search_literature" | "expand_literature" | "search_knowledge" | "search_fulltext" => {
            r["count"].as_u64().unwrap_or(0) > 0
        }
        "cite_fetch" => r["references"].as_array().map(|a| !a.is_empty()).unwrap_or(false),
        "read_paper" => {
            r["sections"].is_array() || r["text"].as_str().map(|t| !t.trim().is_empty()).unwrap_or(false)
        }
        "web_read" => {
            r["text"].as_str().map(|t| !t.trim().is_empty()).unwrap_or(false)
                || r["content"].as_str().map(|t| !t.trim().is_empty()).unwrap_or(false)
        }
        _ => true,
    }
}

// ---------- 主循环 ----------

pub struct RunParams<'a> {
    pub cfg: &'a FullConfig,
    /// 科研助手的共享数据根（原始响应快照、本地索引等非会话数据）
    pub root: &'a Path,
    /// 会话工程目录的根：每个会话在 `<project>/<id>/` 下有自己的工程文件夹
    pub project: &'a Path,
    pub session_id: String,
    pub need: String,
    /// 本次随消息上传的文件（rel/kind/parsed_rel/chars）：解析摘要进上下文，图片转多模态内容
    pub files: Vec<Value>,
    /// true = 续聊已有会话：重建消息历史与文献池（上下文隔离），新需求追加到原上下文
    pub resume: bool,
    pub stop: Arc<AtomicBool>,
    /// 项目沙箱：审批模式（Runtime.mode 的句柄，前端可随时改）
    pub perm: Arc<AtomicU8>,
    /// 项目沙箱：待审批通道（research_approve 命令回填）
    pub approvals: Arc<crate::research::ApprovalHub>,
    /// 应用句柄：浏览器接管工具（webctl）需要它找到目标 webview
    pub app: tauri::AppHandle,
    /// 公共工具开关（None = 按科研默认全开）
    pub tool_toggles: Option<Vec<String>>,
    pub channel: ResearchChannel,
}

/// 运行一次完整会话；返回收工摘要（也作为 Done 事件推送）
pub async fn run(p: RunParams<'_>) -> Result<Value> {
    let started = std::time::Instant::now();
    let llm = Llm::new(p.cfg);
    let mut tools = tool_definitions(p.tool_toggles.as_deref());
    let mut st = if p.resume {
        let pool = session::read_pool(p.project, &p.session_id)?;
        State::from_pool(&p.need, pool)?
    } else {
        State::new(&p.need)
    };
    // 持久笔记全文进入系统消息：新建与续聊都注入；压缩只动工具回执，所以它始终完整
    // 里程碑（R8）拼在笔记之后：续聊时智能体凭它恢复研究项目进度
    let mut key_ctx = session::key_context(p.project, &p.session_id)?;
    key_ctx.push_str(&milestones_context(p.project, &p.session_id));
    let mut system = system_prompt(&key_ctx);
    let model_context_window = p.cfg.chat.context_window;
    let working_budget = crate::context::research_budget_for_window(model_context_window);
    let context_profile = crate::context::ContextProfile::research_with_budget(working_budget);
    let context_rules =
        crate::context::nudge::context_system_section(&context_profile.compression.config);
    if !context_rules.is_empty() {
        system.push_str("\n\n");
        system.push_str(&context_rules);
    }
    // 会话工作区：上传图片的 data URL 与解析摘要都从这里读
    let workspace = p.project.join(&p.session_id).join("workspace");
    let need_text = if p.resume {
        p.need.clone()
    } else {
        format!("{}\n\n请从第 1 步开始。", p.need)
    };
    let (user_disk, user_model) = build_user_message(&need_text, &p.files, &workspace);
    let history: Vec<Value> = if p.resume {
        session::read_messages(p.project, &p.session_id)?
            .into_iter()
            .map(|mut hm| {
                hydrate_images(&mut hm, &workspace);
                hm
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut rctx = ResearchContext::open(
        p.project,
        &p.session_id,
        &system,
        p.resume,
        &history,
        &user_model,
        working_budget,
    )?;
    rctx.set_model(&llm.model);
    let context_defs = rctx.context_tool_definitions();
    if let Value::Array(arr) = &mut tools {
        arr.extend(context_defs);
    }
    if p.resume {
        session::append_message(p.project, &p.session_id, &user_disk)?;
        session::touch(p.project, &p.session_id)?;
    } else {
        session::ensure_meta(p.project, &p.session_id, &p.need)?;
    }
    session::append(p.project, &p.session_id, &json!({ "t": "meta", "need": p.need }))?;

    let mut error_exit: Option<AppError> = None;
    let mut tool_calls_total: usize = 0;
    // 停滞保护触发时的说明（写进收工摘要，如实告知用户为何停止）
    let mut stall_reason: Option<String> = None;
    // 不设轮数与时长上限：研究做多久由课题决定，只在模型自己收工、用户停止或连续停滞时结束
    let mut r: u32 = 0;
    // 本会话已执行过的调用签名（工具名 + 参数）：重复出现的调用不计进展
    let mut seen_calls: HashSet<String> = HashSet::new();
    loop {
        r += 1;
        if p.stop.load(Ordering::SeqCst) {
            break;
        }
        st.rounds = r;
        p.channel
            .send(ResearchEvent::Round { round: r })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;

        // 防"只搜不追 / 只做英文 / 只搜不筛"的硬提醒
        if r >= REMINDER_EXPAND_AFTER && !st.queries.iter().any(|q| q.starts_with("expand:")) {
            rctx.push_reminder(REMINDER_EXPAND)?;
        }
        if r >= REMINDER_CHINESE_AFTER && !st.has_chinese_query() {
            rctx.push_reminder(REMINDER_CHINESE)?;
        }
        if r >= REMINDER_SCREEN_AFTER && !st.screened {
            rctx.push_reminder(&format!(
                "提醒：你已经收集了 {} 篇文献，但还没有做筛选。请调用 screen_literature：先给 criteria（纳入/排除标准），再对候选逐条给出 decision 与 reason。",
                st.library.len()
            ))?;
        }
        // 回望提醒：只在真实场景出现时注入（停滞 / 证据冲突），不按固定轮数走流程
        if st.idle_rounds == 0 {
            st.idle_notified = false;
        }
        if !st.reflect_pending {
            if st.contradiction {
                st.reflect_pending = true;
                st.contradiction = false;
                rctx.push_reminder(REMINDER_OVERTURN)?;
            } else if st.idle_rounds >= 1 && !st.idle_notified {
                st.reflect_pending = true;
                st.idle_notified = true;
                rctx.push_reminder(REMINDER_BRAKE)?;
            }
        }

        let PreparedResearch { messages, report } = rctx.prepare()?;
        let mut compressed = 0usize;
        let mut dropped = 0usize;
        for action in &report.actions {
            match action {
                crate::context::OverflowAction::Truncate { entries, .. } => {
                    compressed += entries.len()
                }
                crate::context::OverflowAction::Compress { sources, .. } => {
                    compressed += sources
                }
                crate::context::OverflowAction::Absorb { records } => {
                    compressed += records
                }
                crate::context::OverflowAction::Nudge { .. }
                | crate::context::OverflowAction::Withdraw { .. } => {}
            }
        }
        p.channel
            .send(ResearchEvent::Context {
                round: r,
                stage: stage_of(&st).to_string(),
                tool_calls: tool_calls_total,
                tokens_est: report.estimated_tokens,
                budget_tokens: working_budget,
                model_context_window,
                compressed,
                dropped,
            })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;

        let channel = &p.channel;
        let first_token_ms = AtomicU64::new(0);
        let on_token = |t: &str| {
            let _ = first_token_ms.compare_exchange(
                0,
                crate::diag::now_ms() as u64,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            let _ = channel.send(ResearchEvent::Token { text: t.to_string() });
        };
        let chat_t0 = crate::diag::now_ms();
        let msg = match llm.chat(&messages, &tools, &on_token).await {
            Ok(m) => {
                rctx.record_step_response(
                    (crate::diag::now_ms() - chat_t0).max(0) as u64,
                    step_usage_from(&m),
                );
                m
            }
            Err(e) => {
                crate::diag::log(
                    "research",
                    &format!("[lat] 第{r}轮 模型失败 {}ms：{e}", crate::diag::now_ms() - chat_t0),
                );
                rctx.record_step_response(
                    (crate::diag::now_ms() - chat_t0).max(0) as u64,
                    crate::context::insights::snapshot::StepUsage::default(),
                );
                rctx.mark_step_error(&e.to_string());
                rctx.finish_step()?;
                error_exit = Some(e);
                break;
            }
        };
        let first = first_token_ms.load(Ordering::Relaxed);
        crate::diag::log(
            "research",
            &format!(
                "[lat] 第{r}轮 模型 首字{}ms 总{}ms 工具调用{}个",
                if first == 0 { -1 } else { first as i64 - chat_t0 },
                crate::diag::now_ms() - chat_t0,
                msg.tool_calls.len()
            ),
        );
        if msg.tool_calls.is_empty() && msg.content.trim().is_empty() && msg.protocol_markup {
            crate::diag::log("research", &format!("第{r}轮 模型输出包含无法解析的协议标记，已丢弃并重试"));
            rctx.push_reminder(
                "上一轮输出包含无法解析的工具调用协议标记，已被系统清除。请直接调用提供的工具，不要在正文输出 <acp>、DSML 或 XML 标记；若要收工请用正常文字回答。",
            )?;
            st.idle_rounds = st.idle_rounds.saturating_add(1);
            if st.idle_rounds >= MAX_IDLE_ROUNDS {
                stall_reason = Some(format!(
                    "连续 {} 轮模型输出无法解析的工具协议标记，已停止，等待你的指示。",
                    st.idle_rounds
                ));
                break;
            }
            continue;
        }
        rctx.push_message(&msg.assistant_json())?;
        // assistant 完整消息（含 tool_calls）落盘：续聊重建上下文的载体
        session::append_message(p.project, &p.session_id, &msg.assistant_json())?;

        // 本轮延迟提醒：统一推迟到本轮全部回执注入后才发送的 user 提醒。
        // 协议约束：assistant 带 tool_calls 后必须紧跟全部回执，中间不能插 user/assistant，
        // 否则对话模型返回 400（insufficient tool messages）——2026-12-12 会话 s1796985774098ef74 实测踩坑。
        let mut deferred_hints: Vec<String> = Vec::new();
        if msg.tool_calls.is_empty() {
            // 反思轮：模型按要求做了进度汇报 → 存为 note 并继续，不判收工
            if st.reflect_pending && !msg.content.trim().is_empty() {
                st.reflect_pending = false;
                p.channel.send(ResearchEvent::Note { round: r, text: msg.content.clone() }).ok();
                session::append(p.project, &p.session_id, &json!({ "t": "note", "round": r, "text": msg.content }))?;
                continue;
            }
            // 不再调工具 = 模型收工
            // 零工具收工提醒：一个工具都没调就光说不做，提醒一次（培养能力不强制流程——只给一次机会）
            if tool_calls_total == 0 && !st.zero_tool_reminded {
                st.zero_tool_reminded = true;
                p.channel
                    .send(ResearchEvent::Note {
                        round: r,
                        text: "引擎提醒：本轮没有调用任何工具就准备收工。研究必须以工具输出为据（检索、读原文、计算都算），请先用工具验证你的说法再给结论。".into(),
                    })
                    .ok();
                session::append(
                    p.project,
                    &p.session_id,
                    &json!({ "t": "note", "round": r, "text": "引擎提醒：零工具收工，注入一次验证提醒" }),
                )?;
                rctx.push_reminder(
                    "提醒：你还没有调用任何工具。请先用工具核实你要给出的结论（检索文献、读原文），再收工。",
                )?;
                continue;
            }
            session::append(p.project, &p.session_id, &json!({ "t": "answer", "text": msg.content }))?;
            break;
        }

        // 行动叙述：调工具前写给用户的说明也要进展示与回放（不只是模型上下文）
        if !msg.content.trim().is_empty() {
            p.channel.send(ResearchEvent::Note { round: r, text: msg.content.clone() }).ok();
            session::append(p.project, &p.session_id, &json!({ "t": "note", "round": r, "text": msg.content }))?;
        } else {
            // 一言不发直接甩工具 → 记一条叙述提醒（循环结束后统一注入，不能插在回执之间）
            deferred_hints.push(REMINDER_NARRATION.to_string());
        }

        // 本轮进展：至少有一次「本会话首次出现且结果非空」的成功调用
        let mut round_progress = false;
        let mut dedup = HashSet::new();
        for c in msg.tool_calls {
            if p.stop.load(Ordering::SeqCst) {
                break;
            }
            // 相同工具 + 相同参数在同一轮内只执行一次（跨轮重复的照常执行，只是不计进展）
            let sig = format!("{}|{}", c.name, c.arguments.trim().chars().take(2000).collect::<String>());
            let tool_t0 = crate::diag::now_ms();
            let call_id_for_step = c.id.clone();
            let mut executed = true;
            let result = if !dedup.insert(sig.clone()) {
                executed = false;
                json!({ "ok": false, "error": "相同工具与参数在本轮已执行过，请阅读已有结果，不要重复调用" })
            } else {
                tool_calls_total += 1;
                // 「正在执行」状态：工具可能长跑（下载全文 1~2 分钟），先让前端立卡片
                p.channel
                    .send(ResearchEvent::ToolCall { name: c.name.clone(), brief: call_brief(&c.name, &c.arguments) })
                    .ok();
                let mut ctx = Ctx {
                    http: llm.http.clone(),
                    cfg: p.cfg,
                    root: p.root,
                    workspace: p.project.join(&p.session_id).join("workspace"),
                    project_root: p.project,
                    session_id: p.session_id.clone(),
                    app: p.app.clone(),
                    st: &mut st,
                    channel: &p.channel,
                    approvals: &p.approvals,
                    stop: &p.stop,
                };
                // 项目沙箱：按审批模式决定该工具是否需要用户放行（完全访问 = 直接执行，行为不变）
                if needs_approval(&c.name, p.perm.load(Ordering::SeqCst)) {
                    match request_approval(&c.name, &c.arguments, &p.session_id, &p.channel, &p.approvals, &p.stop).await {
                        Ok(()) => match exec_tool(&c.name, &c.arguments, &c.id, &mut ctx, &mut rctx).await {
                            Ok(v) => {
                                p.channel
                                    .send(ResearchEvent::ToolResult { name: c.name.clone(), brief: brief(&c.name, &v), ok: result_ok(&v) })
                                    .ok();
                                v
                            }
                            Err(e) => {
                                p.channel
                                    .send(ResearchEvent::ToolResult { name: c.name.clone(), brief: format!("失败：{e}"), ok: false })
                                    .ok();
                                json!({ "ok": false, "error": e.to_string() })
                            }
                        },
                        Err(feedback) => {
                            // 沙箱拒绝：调用没有真正执行，不记入已调用签名（用户放行后重试仍可算进展）
                            executed = false;
                            p.channel
                                .send(ResearchEvent::ToolResult { name: c.name.clone(), brief: format!("沙箱拦截：{feedback}"), ok: false })
                                .ok();
                            json!({ "ok": false, "error": format!("本次操作被项目沙箱拦截：{feedback}。") })
                        }
                    }
                } else {
                    match exec_tool(&c.name, &c.arguments, &c.id, &mut ctx, &mut rctx).await {
                        Ok(v) => {
                            p.channel
                                .send(ResearchEvent::ToolResult { name: c.name.clone(), brief: brief(&c.name, &v), ok: result_ok(&v) })
                                .ok();
                            v
                        }
                        Err(e) => {
                            p.channel
                                .send(ResearchEvent::ToolResult { name: c.name.clone(), brief: format!("失败：{e}"), ok: false })
                                .ok();
                            json!({ "ok": false, "error": e.to_string() })
                        }
                    }
                }
            };
            if result["ok"] != json!(true) && result.get("needs_model") != Some(&json!(true)) {
                let detail: String = brief(&c.name, &result).chars().take(300).collect();
                crate::diag::log("research", &format!("[tool] {} 失败：{detail}", c.name));
            }
            rctx.record_step_tool(crate::context::insights::snapshot::StepTool {
                name: c.name.clone(),
                call_id: call_id_for_step,
                duration_ms: (crate::diag::now_ms() - tool_t0).max(0) as u64,
                ok: result_ok(&result),
            });
            // 连续失败纠错：同名工具连续失败 2 次 → 注入针对性提醒（不拦截，只提醒）
            if result["ok"] == json!(false) && result["error"].is_string() && c.name != "research_plan" {
                if st.fail_tool == c.name {
                    st.fail_count += 1;
                    if st.fail_count == 2 {
                        // 延迟到本轮回执全部注入后再提示：user 消息插在回执之间
                        // 会触发对话模型的协议校验（tool_calls 后必须紧跟全部回执）
                        deferred_hints.push(format!(
                            "提醒：{} 已连续失败 2 次。请先检查参数结构是否符合工具定义，必要时换一种实现路径；若确实无法完成，如实向用户说明障碍，不要反复重试同一写法。",
                            c.name
                        ));
                    }
                } else {
                    st.fail_tool = c.name.clone();
                    st.fail_count = 1;
                }
            } else if c.name == st.fail_tool {
                st.fail_tool.clear();
                st.fail_count = 0;
            }
            // 场景信号：有文献被剔除/判定不可信 = 与原有判断冲突的证据，下一轮开头触发回望提醒
            if c.name == "screen_literature" && result["counts"]["exclude"].as_u64().unwrap_or(0) > 0 {
                st.contradiction = true;
            }
            // 进展判定：筛选、精读、引文这类「只拿到新信息、不改变状态」的调用也算进展；
            // 本会话重复出现的调用（如重读同一段原文）不计进展，避免原地打转被当成推进
            if executed {
                let first_time = seen_calls.insert(sig.clone());
                if first_time && informative(&c.name, &result) {
                    round_progress = true;
                }
            }
            if c.name == "fetch_fulltext" && result["ok"] == json!(true) && result["status"] == json!("fetched") {
                st.fulltexts.insert(result["ref"].as_str().unwrap_or("").to_string());
            }
            session::append(p.project, &p.session_id, &json!({ "t": "tool", "name": c.name, "args": c.arguments, "result": result }))?;
            let tool_msg = LlmMessage {
                content: serde_json::to_string(&result).unwrap_or_default(),
                tool_call_id: c.id,
                ..Default::default()
            };
            // 回执按截断前全文落盘（消息流），注入模型的才是截断版
            session::append_message(p.project, &p.session_id, &tool_msg.tool_json())?;
            let truncated: String = tool_msg.content.chars().take(TOOL_RESULT_LIMIT).collect();
            rctx.push_message(
                &LlmMessage { content: truncated, tool_call_id: tool_msg.tool_call_id, ..Default::default() }.tool_json(),
            )?;
            // 热更新：笔记一改，系统消息立刻换成最新版，下一轮模型看到的就是纠正后的设计
            if c.name == "key_update" && result["ok"] == json!(true) {
                rctx.refresh_system(&system_prompt(&session::key_context(p.project, &p.session_id)?))?;
            }
            // 文献池快照随每条工具回执刷新（面板 + 续聊恢复）
            session::save_pool(p.project, &p.session_id, &st.snapshot_pool())?;
        }

        // 本轮延迟提醒统一注入：此刻全部回执已在消息流里，user 提醒追加在尾部是合法顺序
        for h in deferred_hints {
            rctx.push_reminder(&h)?;
        }

        // 自动看图（R10）：扫描工作区本轮新产出的图片，附加为视觉内容让模型检查自己的图。
        let figure_ws = p.project.join(&p.session_id).join("workspace");
        let new_figures = collect_new_figures(&figure_ws, &mut st.known_figures);
        if !new_figures.is_empty() {
            let mut parts = vec![json!({
                "type": "text",
                "text": format!(
                    "本轮工作区新产出 {} 张图（引擎自动附加），请逐一检查图中内容：画的是什么、坐标轴/图例/配色是否规范、与数据是否一致；画错就修正代码重出图。",
                    new_figures.len()
                )
            })];
            for rel in &new_figures {
                parts.push(json!({ "type": "image_ref", "rel": rel }));
            }
            let disk = json!({ "role": "user", "content": parts });
            session::append_message(p.project, &p.session_id, &disk)?;
            let mut model = disk.clone();
            hydrate_images(&mut model, &figure_ws);
            rctx.push_message(&model)?;
            p.channel
                .send(ResearchEvent::Note {
                    round: r,
                    text: format!("自动看图：{} 张新图已附加给模型检查", new_figures.len()),
                })
                .ok();
        }

        // 停滞保护：连续若干轮调用的工具全部失败、返回空结果或只是重复以前的调用 → 停止会话并如实告知
        st.idle_rounds = if round_progress { 0 } else { st.idle_rounds + 1 };
        if st.idle_rounds >= MAX_IDLE_ROUNDS {
            stall_reason = Some(format!(
                "连续 {} 轮调用工具，但调用全部失败、返回空结果或只是重复以前的调用，没有取得任何新信息，已停止，等待你的指示。",
                st.idle_rounds
            ));
            break;
        }
    }

    rctx.finish_step()?;
    let summary = json!({
        "need": st.need,
        "rounds": st.rounds,
        "stats": st.stats(),
        "queries": st.queries,
        "plan": st.plan,
        "library": st.library_json(),
        "wall_secs": started.elapsed().as_secs(),
        "stopped_reason": stall_reason,
        "error": error_exit.as_ref().map(|e| e.to_string()),
    });
    session::append(p.project, &p.session_id, &json!({ "t": "done", "summary": summary }))?;
    session::save_pool(p.project, &p.session_id, &st.snapshot_pool())?;
    session::touch(p.project, &p.session_id)?;
    p.channel.send(ResearchEvent::Done { summary: summary.clone() }).ok();
    match error_exit {
        Some(e) => {
            p.channel.send(ResearchEvent::Error { message: e.to_string() }).ok();
            Err(e)
        }
        None => Ok(summary),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_citations_handles_multi_and_dedup() {
        assert_eq!(parse_citations("如文献[1]与[3, 5]所述，[2]指出"), vec![1, 2, 3, 5]);
        assert_eq!(parse_citations("无引用正文"), Vec::<usize>::new());
        assert_eq!(parse_citations("池外 [0] 与 [9] 都会被查出"), vec![0, 9]);
    }

    #[test]
    fn new_figures_skip_known_and_uploads() {
        let ws = std::env::temp_dir().join(format!("qq_fig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join("uploads")).unwrap();
        std::fs::create_dir_all(ws.join("figs")).unwrap();
        std::fs::write(ws.join("uploads/旧图.png"), b"x").unwrap();
        std::fs::write(ws.join("figs/结果.png"), b"x").unwrap();
        std::fs::write(ws.join("数据.csv"), b"x").unwrap();
        let mut known = HashSet::new();
        let new1 = collect_new_figures(&ws, &mut known);
        assert_eq!(new1, vec!["figs/结果.png".to_string()]);
        // 第二轮同样的图不再报新
        let new2 = collect_new_figures(&ws, &mut known);
        assert!(new2.is_empty());
        // 全部计入已知（包括没附上的），uploads 永不报新
        assert!(known.contains("uploads/旧图.png"));
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn milestones_context_injects_when_present() {
        let root = std::env::temp_dir().join(format!("qq_ms_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("s1")).unwrap();
        assert_eq!(milestones_context(&root, "s1"), "");
        std::fs::write(
            root.join("s1").join("milestones.jsonl"),
            format!("{}\n", json!({ "milestone": "文献综述", "status": "已完成", "note": "覆盖 23 篇", "at": 1 })),
        )
        .unwrap();
        let s = milestones_context(&root, "s1");
        assert!(s.contains("文献综述"));
        assert!(s.contains("已完成"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn user_message_injects_parsed_summary_and_image_ref() {
        let ws = std::env::temp_dir().join(format!("qq_um_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join("uploads/.parsed")).unwrap();
        std::fs::write(ws.join("uploads/.parsed/数据.txt.md"), "这是解析文本").unwrap();
        std::fs::write(ws.join("uploads/图.png"), b"\x89PNG fake").unwrap();
        let files = vec![
            json!({ "rel": "uploads/数据.txt", "kind": "text", "parsed_rel": "uploads/.parsed/数据.txt.md", "chars": 6 }),
            json!({ "rel": "uploads/图.png", "kind": "image" }),
        ];
        let (disk, model) = build_user_message("测试需求", &files, &ws);
        // 落盘版：图片是 image_ref 占位；模型版：占位还原为 image_url
        let parts = disk["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert!(parts[0]["text"].as_str().unwrap().contains("这是解析文本"));
        assert!(parts[0]["text"].as_str().unwrap().contains("uploads/数据.txt"));
        assert_eq!(parts[1]["type"], "image_ref");
        let mparts = model["content"].as_array().unwrap();
        assert_eq!(mparts[1]["type"], "image_url");
        assert!(mparts[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,"));
        // hydrate 对失败路径如实替换为错误文本
        let mut broken = json!({ "role": "user", "content": [{ "type": "image_ref", "rel": "uploads/不存在.png" }] });
        hydrate_images(&mut broken, &ws);
        let bp = broken["content"].as_array().unwrap();
        assert_eq!(bp[0]["type"], "text");
        assert!(bp[0]["text"].as_str().unwrap().contains("读取失败"));
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn user_message_defaults_when_need_empty_with_files() {
        let ws = std::env::temp_dir().join(format!("qq_um_empty_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        let files = vec![json!({ "rel": "uploads/a.pdf", "kind": "pdf" })];
        let (disk, _) = build_user_message("", &files, &ws);
        let text = disk["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("只上传了附件"));
        assert!(text.contains("uploads/a.pdf"));
        // 无文件且无文字的组合不在这里处理（cmd 层拒绝），build 层保持原样
        let (plain, _) = build_user_message("", &[], &ws);
        assert_eq!(plain["content"][0]["text"], "");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn informative_requires_success_and_non_empty_result() {
        // 筛选两步调用：第一步返回提示词是设计内交互（带来候选与标准），算进展；
        // 第二步判定通过落盘当然也算
        assert!(informative("screen_literature", &json!({ "ok": false, "needs_model": true })));
        assert!(informative("screen_literature", &json!({ "ok": true, "counts": { "include": 3 } })));
        // 但判定不合格的拒绝回执（无 needs_model）不算进展——那是格式错误
        assert!(!informative("screen_literature", &json!({ "ok": false, "issues": ["x"] })));
        // 精读：章节目录或原文都算
        assert!(informative("read_paper", &json!({ "ok": true, "sections": [{ "section": "引言" }] })));
        assert!(informative("read_paper", &json!({ "ok": true, "text": "[1] 原文" })));
        assert!(!informative("read_paper", &json!({ "ok": true, "text": "" })));
        // 检索类：零条结果不算
        assert!(!informative("search_fulltext", &json!({ "ok": true, "count": 0, "hits": [] })));
        assert!(informative("search_literature", &json!({ "ok": true, "count": 5, "items": [] })));
        // 引文：解析不到条目不算
        assert!(!informative("cite_fetch", &json!({ "ok": true, "references": [] })));
        // 失败的调用一律不算
        assert!(!informative("apply_patch", &json!({ "ok": false, "error": "x" })));
        // 网页读取：有正文才算进展；网络/pattern 路径包成 content
        assert!(informative("web_read", &json!({ "ok": true, "text": "正文" })));
        assert!(!informative("web_read", &json!({ "ok": true, "text": "" })));
        assert!(informative("web_read", &json!({ "ok": true, "content": "正则命中" })));
        // 公共工具文本回执包成 ok + content
        assert!(informative("read_file", &json!({ "ok": true, "content": "1\ta" })));
    }

    #[test]
    fn toolkit_tools_risk_and_definitions() {
        // 风险分级：只读 0 / 联网与写文件 1 / 命令、下载与页面操作 2（走审批）
        assert_eq!(risk_of("read_file"), 0);
        assert_eq!(risk_of("list_files"), 0);
        assert_eq!(risk_of("web_wait"), 0);
        assert_eq!(risk_of("web_open"), 1);
        assert_eq!(risk_of("web_search"), 1);
        assert_eq!(risk_of("apply_patch"), 1);
        assert_eq!(risk_of("web_click"), 2);
        assert_eq!(risk_of("web_type"), 2);
        assert_eq!(risk_of("web_grab"), 2);
        #[cfg(not(target_os = "android"))]
        assert_eq!(risk_of("shell"), 2);
        // 审批模式：AUTO 下只读自动放行，点击/输入要放行；FULL 全放行
        assert!(!needs_approval("read_file", crate::research::PERM_AUTO));
        assert!(!needs_approval("web_open", crate::research::PERM_AUTO));
        assert!(needs_approval("web_click", crate::research::PERM_AUTO));
        assert!(needs_approval("web_type", crate::research::PERM_AUTO));
        assert!(!needs_approval("web_click", crate::research::PERM_FULL));
        // 严格模式：联网也要放行
        assert!(needs_approval("web_open", crate::research::PERM_MANUAL));
        // 公共工具必须在定义清单里，旧工具不应再出现
        let defs = tool_definitions(None).to_string();
        for name in [
            "read_file",
            "list_files",
            "apply_patch",
            "update_plan",
            "web_open",
            "web_read",
            "web_click",
            "web_type",
            "web_wait",
            "web_search",
            "web_fetch",
            "web_grab",
        ] {
            assert!(defs.contains(&format!("\"{name}\"")), "缺工具定义：{name}");
        }
        #[cfg(not(target_os = "android"))]
        assert!(defs.contains("\"shell\""), "缺工具定义：shell");
        for removed in [
            "write_file",
            "run_command",
            "terminal_session",
            "fetch_dataset",
            "browser_navigate",
            "browser_snapshot",
            "browser_cdp",
        ] {
            assert!(
                !defs.contains(&format!("\"{removed}\"")),
                "旧工具不应再出现：{removed}"
            );
        }
    }

    fn pool_with(paper: Paper) -> State {
        let mut st = State::new("测试");
        st.add(vec![paper]);
        st
    }

    fn arxiv_paper() -> Paper {
        Paper {
            title: "RAG-Enhanced Collaborative LLM Agents".into(),
            doi: "10.1234/abc".into(),
            pub_ref: "2401.12345".into(),
            ..Default::default()
        }
    }

    #[test]
    fn comparison_refs_must_come_from_library() {
        let st = pool_with(arxiv_paper());
        let table = "| 文献 | 问题 | 方法 | 数据 | 指标 | 结果 | 局限 |\n\
                     |---|---|---|---|---|---|---|\n\
                     | 10.1234/abc | a | b | c | d | e | f |\n\
                     | 2401.12345 | a | b | c | d | e | f |";
        assert!(comparison_ref_issues(table, &st).is_empty(), "池内 DOI 与 ref 都应放行");

        let ghost = format!("{table}\n| 10.9999/fake | a | b | c | d | e | f |");
        let issues = comparison_ref_issues(&ghost, &st);
        assert_eq!(issues.len(), 1, "凭记忆的文献要拦下");
        assert!(issues[0].contains("不在文献池中"));
    }

    #[test]
    fn comparison_refs_flags_missing_id_and_skips_header() {
        let st = pool_with(arxiv_paper());
        let table = "| 文献 | 问题 | 方法 | 数据 | 指标 | 结果 | 局限 |\n\
                     |---|---|---|---|---|---|---|\n\
                     |  | a | b | c | d | e | f |";
        let issues = comparison_ref_issues(table, &st);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].contains("缺文献标识"));
    }
}
