//! 阶段 0：模型调用抽象与离线回放
//!
//! 主循环只依赖 [`Solver`]，不直接依赖 `DeepSeekSolver`：
//! - 生产实现 [`RealSolver`] 包装现有 HTTP 层，行为与旧智能体一致；
//! - 评测实现 [`ReplaySolver`] 按脚本回放，不联网、不耗 token，用来做模块回归。
//!
//! 回放是模块考评的前提：没有它，循环里的每个分支都只能靠真机碰运气触发。

// 本模块只用泛型参数调用（不做 `dyn Solver`），auto trait 约束不需要在 trait 上声明
#![allow(async_fn_in_trait)]

use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::{Value, json};

use crate::ai_store::ThinkingLevel;
use crate::api::deepseek::{ChatTurn, DeepSeekSolver, StreamKind, ToolCall};
use crate::error::{AppError, Result};

/// 主循环需要的全部模型能力
pub trait Solver {
    /// 单轮补全（带指定思考档位）
    async fn complete_with(&self, content: Value, level: ThinkingLevel) -> Result<String>;

    /// 一轮对话，可能返回工具调用
    async fn chat_messages_with(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
    ) -> Result<ChatTurn>;

    /// 一轮流式对话：每收到一段正文/思考就回调 `on_delta`
    ///
    /// 与 [`Self::chat_messages_with`] 的返回值完全同构，循环不需要区分两种传输。
    async fn chat_messages_stream_with(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<ChatTurn>;

    /// 短补全：只回一个词或一行
    async fn complete_short(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
        level: ThinkingLevel,
    ) -> Result<String>;

    /// 当前生效的思考档位（主观题循环使用；网关不支持时由 HTTP 层合成为 Off）
    fn thinking_level(&self) -> ThinkingLevel;

    /// 自检回合使用的档位（与主观题主循环分开配置）
    fn review_level(&self) -> ThinkingLevel;
}

/// 生产实现：直接委托给现有 HTTP 层
pub struct RealSolver {
    inner: DeepSeekSolver,
    /// 自检作用域的档位；网关不支持思考时统一按 Off 处理
    review: ThinkingLevel,
}

impl RealSolver {
    pub fn new(
        cfg: &crate::ai_store::ResolvedModel,
        scopes: crate::ai_store::ThinkingScopes,
    ) -> Result<Self> {
        Ok(Self {
            inner: DeepSeekSolver::new(cfg, scopes)?,
            review: scopes.review,
        })
    }

    /// 生产接入：复用 `agent::shared` 单例里按同一份配置构造的 HTTP 层，
    /// 避免同一个进程里为客观题和主观题各建一套连接池
    pub fn from_inner(inner: DeepSeekSolver, review: ThinkingLevel) -> Self {
        Self { inner, review }
    }
}

impl Solver for RealSolver {
    async fn complete_with(&self, content: Value, level: ThinkingLevel) -> Result<String> {
        self.inner.complete_with(content, level).await
    }

    async fn chat_messages_with(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
    ) -> Result<ChatTurn> {
        self.inner.chat_messages_with(messages, tools, level).await
    }

    async fn chat_messages_stream_with(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<ChatTurn> {
        self.inner
            .chat_messages_stream_with(messages, tools, level, on_delta)
            .await
    }

    async fn complete_short(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
        level: ThinkingLevel,
    ) -> Result<String> {
        self.inner
            .complete_short(system, user, max_tokens, level)
            .await
    }

    fn thinking_level(&self) -> ThinkingLevel {
        self.inner.thinking_level()
    }

    fn review_level(&self) -> ThinkingLevel {
        // 自检也是给同一个网关发请求：网关不认思考字段就统一按 Off，
        // 与主循环的口径保持一致，不能一边降级一边又给自检发思考字段。
        if self.inner.thinking_supported() {
            self.review
        } else {
            ThinkingLevel::Off
        }
    }
}

/// 回放脚本里的一轮模型响应
#[derive(Clone, Debug)]
pub enum ReplayTurn {
    /// 要调用工具（或给出正文但带 tool_calls）
    Chat {
        content: String,
        calls: Vec<ReplayCall>,
        truncated: bool,
    },
    /// 纯正文
    Text(String),
    /// 模拟请求失败
    Error(String),
}

/// 回放脚本里的一次工具调用
#[derive(Clone, Debug)]
pub struct ReplayCall {
    pub name: String,
    /// 已解析的参数对象；回放时再序列化成字符串，与真实 `tool_calls[].arguments` 同构
    pub arguments: Value,
}

/// 评测实现：按顺序吐出录制的响应
pub struct ReplaySolver {
    turns: Mutex<VecDeque<ReplayTurn>>,
    level: ThinkingLevel,
}

impl ReplaySolver {
    pub fn new(turns: Vec<ReplayTurn>, level: ThinkingLevel) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            level,
        }
    }

    /// 从 fixture 的 `turns` 数组构造
    ///
    /// 传入的就是数组本身：
    /// ```json
    /// [
    ///   {"kind":"text","text":"最终答案"},
    ///   {"kind":"chat","content":"","tool_calls":[{"name":"apply_patch","arguments":{}}]}
    /// ]
    /// ```
    pub fn from_turns(turns: &Value, level: ThinkingLevel) -> Result<Self> {
        let list = turns
            .as_array()
            .ok_or_else(|| AppError::Api("回放脚本缺少 turns 数组".into()))?;
        let mut parsed = Vec::with_capacity(list.len());
        for item in list {
            parsed.push(parse_turn(item)?);
        }
        Ok(Self::new(parsed, level))
    }

    fn next(&self) -> Result<ReplayTurn> {
        let mut guard = self.turns.lock().map_err(|_| {
            AppError::Api("回放脚本状态被污染（Mutex poisoned）".into())
        })?;
        guard
            .pop_front()
            .ok_or_else(|| AppError::Api("回放脚本已用尽：模型轮次不够，请补 fixture".into()))
    }
}

fn parse_turn(item: &Value) -> Result<ReplayTurn> {
    let kind = item
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::Api("回放轮次缺少 kind".into()))?;
    match kind {
        "text" => Ok(ReplayTurn::Text(
            item.get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        )),
        "error" => Ok(ReplayTurn::Error(
            item.get("message")
                .and_then(Value::as_str)
                .unwrap_or("回放错误")
                .to_string(),
        )),
        "chat" => {
            let calls = item
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .map(|call| ReplayCall {
                            name: call
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            arguments: call.get("arguments").cloned().unwrap_or_else(|| json!({})),
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(ReplayTurn::Chat {
                content: item
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                calls,
                truncated: item
                    .get("truncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        }
        other => Err(AppError::Api(format!("未知的回放轮次 kind: {other}"))),
    }
}

/// 把回放轮次包装成 `ChatTurn`：`raw_message` 必须带 tool_calls 结构
fn as_chat_turn(content: String, calls: Vec<ReplayCall>, truncated: bool) -> ChatTurn {
    let tool_calls: Vec<ToolCall> = calls
        .iter()
        .enumerate()
        .map(|(index, call)| ToolCall {
            id: format!("call_{index}"),
            name: call.name.clone(),
            arguments: call.arguments.to_string(),
        })
        .collect();
    let raw_calls: Vec<Value> = tool_calls
        .iter()
        .map(|call| {
            json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments},
            })
        })
        .collect();
    let raw_message = if raw_calls.is_empty() {
        json!({"role": "assistant", "content": content})
    } else {
        json!({"role": "assistant", "content": content, "tool_calls": raw_calls})
    };
    ChatTurn {
        content,
        tool_calls,
        raw_message,
        truncated,
    }
}

impl Solver for ReplaySolver {
    async fn complete_with(&self, _content: Value, _level: ThinkingLevel) -> Result<String> {
        match self.next()? {
            ReplayTurn::Text(text) => Ok(text),
            ReplayTurn::Chat { content, .. } => Ok(content),
            ReplayTurn::Error(message) => Err(AppError::Api(message)),
        }
    }

    async fn chat_messages_with(
        &self,
        _messages: &[Value],
        _tools: Option<&[Value]>,
        _level: ThinkingLevel,
    ) -> Result<ChatTurn> {
        match self.next()? {
            ReplayTurn::Text(text) => Ok(as_chat_turn(text, Vec::new(), false)),
            ReplayTurn::Chat {
                content,
                calls,
                truncated,
            } => Ok(as_chat_turn(content, calls, truncated)),
            ReplayTurn::Error(message) => Err(AppError::Api(message)),
        }
    }

    /// 回放没有真实分片：整段正文一次性交给回调，行为与真人看到的最终结果一致
    async fn chat_messages_stream_with(
        &self,
        _messages: &[Value],
        _tools: Option<&[Value]>,
        _level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<ChatTurn> {
        match self.next()? {
            ReplayTurn::Text(text) => {
                on_delta(StreamKind::Content, &text);
                Ok(as_chat_turn(text, Vec::new(), false))
            }
            ReplayTurn::Chat {
                content,
                calls,
                truncated,
            } => {
                on_delta(StreamKind::Content, &content);
                Ok(as_chat_turn(content, calls, truncated))
            }
            ReplayTurn::Error(message) => Err(AppError::Api(message)),
        }
    }

    async fn complete_short(
        &self,
        _system: &str,
        _user: &str,
        _max_tokens: u32,
        _level: ThinkingLevel,
    ) -> Result<String> {
        match self.next()? {
            ReplayTurn::Text(text) => Ok(text),
            ReplayTurn::Chat { content, .. } => Ok(content),
            ReplayTurn::Error(message) => Err(AppError::Api(message)),
        }
    }

    fn thinking_level(&self) -> ThinkingLevel {
        self.level
    }

    fn review_level(&self) -> ThinkingLevel {
        // 回放不真实请求模型，档位只用于日志口径
        self.level
    }
}
