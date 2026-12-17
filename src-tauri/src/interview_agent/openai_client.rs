//! 通用多模态客户端。
//!
//! OpenAI 走 `/responses`，其余厂商走 OpenAI 兼容的 `/chat/completions`；
//! 消息体支持文本、图像（data URL）、音频三种内容块。
//! 面试助手的两个智能体（主控/面试者）各自持有自己的模型配置，
//! 可指向任意厂商的任意模型——「模型接口共通」。

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};
use serde::{Deserialize, Serialize};

use super::config::AgentModelConfig;
use crate::error::{AppError, Result};

/// 全进程复用一个连接池。
///
/// 每轮问答至少两次 POST（主控判定 + 面试者作答），原来每次都
/// `Client::new()`，等于每次都重新做 DNS + TCP + TLS 握手
/// （国内 HTTPS 约 100–300ms），也拿不到 HTTP/2 连接复用。
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);

/// 单轮请求超时：主控意图分析要求快，但首次调用可能遇冷启动
const CHAT_TIMEOUT: Duration = Duration::from_secs(60);

/// 消息内容块：多模态消息的 content 数组元素。
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageUrl { image_url: ImageUrl },
    InputAudio { input_audio: InputAudio },
}

#[derive(Serialize, Clone, Debug)]
pub struct ImageUrl {
    pub url: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct InputAudio {
    /// Data URI 格式的 WAV：`data:audio/wav;base64,<...>`。
    /// DashScope 把该字段当 URL/URI 解析，裸 base64 会报 400 InvalidURL。
    pub data: String,
    pub format: &'static str,
}

#[derive(Serialize, Clone, Debug)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: Vec<ContentPart>,
}

impl ChatMessage {
    pub fn text(role: &'static str, text: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![ContentPart::Text { text: text.into() }],
        }
    }
}

#[derive(Deserialize, Debug)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize, Debug)]
struct ChatChoice {
    message: ChatResponseMessage,
}

#[derive(Deserialize, Debug)]
struct ChatResponseMessage {
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
}

/// 模型返回的一次工具调用（OpenAI 兼容格式）
#[derive(Deserialize, Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    #[serde(default)]
    pub function: ToolCallFunction,
}

#[derive(Deserialize, Clone, Debug, Default)]
pub struct ToolCallFunction {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub arguments: String,
}

/// 工具轮的非流式回执：正文（可能为空）与模型要调用的工具
#[derive(Debug, Default)]
pub struct ToolReply {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub responses_output: Vec<Value>,
}

#[derive(Deserialize, Debug)]
struct ChatErrorBody {
    error: Option<ChatErrorDetail>,
    message: Option<String>,
}

#[derive(Deserialize, Debug)]
struct ChatErrorDetail {
    message: Option<String>,
}

/// 发起一次非流式对话，返回首条回复文本。
/// 每次调用写 `[interview]` 诊断日志：模型、耗时、回复长度。
pub async fn chat(
    cfg: &AgentModelConfig,
    messages: Vec<ChatMessage>,
    max_tokens: u32,
    temperature: f32,
) -> Result<String> {
    if cfg.provider == "openai" {
        return chat_responses(cfg, messages, max_tokens).await;
    }
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let started = Instant::now();
    let client = HTTP.clone();
    let body = json!({
        "model": cfg.model_id,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": temperature,
        "stream": false,
        // qwen 系思考模式默认开启，实测约 90% 的输出 token 花在思考上；
        // 意图分析与作答都要快，统一关闭。其他厂商若不认此参数，
        // 换模型时如实报 400，再按厂商协议调整。
        "enable_thinking": false,
    });
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .timeout(CHAT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Platform(format!("请求模型失败（{}）: {e}", cfg.model_id)))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Platform(format!("读取模型响应失败: {e}")))?;
    if !status.is_success() {
        return Err(model_error(status, &text, &cfg.model_id));
    }
    let parsed: ChatResponse = serde_json::from_str(&text).map_err(|e| {
        AppError::Platform(format!(
            "模型响应不是 OpenAI 兼容格式（{}）: {e}",
            cfg.model_id
        ))
    })?;
    let content = parsed
        .choices
        .first()
        .and_then(|c| c.message.content.clone())
        .unwrap_or_default();
    crate::diag::log(
        "interview",
        &format!(
            "模型={} 耗时={}ms 回复长度={}",
            cfg.model_id,
            started.elapsed().as_millis(),
            content.chars().count()
        ),
    );
    Ok(content)
}

/// 非流式工具决策请求：带工具表发出，返回正文与模型要调用的工具列表。
///
/// 只用于工具轮（默认工具全关时不会走到这里）；正文由最后一轮流式请求产出。
pub async fn chat_with_tools(
    cfg: &AgentModelConfig,
    messages: Vec<Value>,
    tools: &[Value],
    max_tokens: u32,
    temperature: f32,
) -> Result<ToolReply> {
    if cfg.provider == "openai" {
        return chat_with_tools_responses(cfg, messages, tools, max_tokens).await;
    }
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let started = Instant::now();
    let client = HTTP.clone();
    let body = json!({
        "model": cfg.model_id,
        "messages": messages,
        "tools": tools,
        "max_tokens": max_tokens,
        "temperature": temperature,
        "stream": false,
        "enable_thinking": false,
    });
    let resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .timeout(CHAT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Platform(format!("请求模型失败（{}）: {e}", cfg.model_id)))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Platform(format!("读取模型响应失败: {e}")))?;
    if !status.is_success() {
        return Err(model_error(status, &text, &cfg.model_id));
    }
    let parsed: ChatResponse = serde_json::from_str(&text).map_err(|e| {
        AppError::Platform(format!(
            "模型响应不是 OpenAI 兼容格式（{}）: {e}",
            cfg.model_id
        ))
    })?;
    let Some(message) = parsed.choices.into_iter().next().map(|c| c.message) else {
        return Ok(ToolReply::default());
    };
    let content = message.content.unwrap_or_default();
    let tool_calls = message.tool_calls.unwrap_or_default();
    crate::diag::log(
        "interview",
        &format!(
            "模型={} 工具轮耗时={}ms 正文长度={} 工具调用={}",
            cfg.model_id,
            started.elapsed().as_millis(),
            content.chars().count(),
            tool_calls.len()
        ),
    );
    Ok(ToolReply {
        content,
        tool_calls,
        responses_output: Vec::new(),
    })
}

async fn chat_responses(
    cfg: &AgentModelConfig,
    messages: Vec<ChatMessage>,
    max_tokens: u32,
) -> Result<String> {
    let started = Instant::now();
    let values = serde_json::to_value(&messages)
        .map_err(|e| AppError::Platform(format!("消息序列化失败: {e}")))?;
    let values = values.as_array().cloned().unwrap_or_default();
    let body = crate::ai_responses::build_body(
        &cfg.model_id,
        &values,
        None,
        crate::ai_store::ThinkingLevel::Off,
        false,
        Some(max_tokens),
    )?;
    let url = crate::ai_responses::endpoint(&cfg.base_url);
    let resp = HTTP
        .clone()
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .timeout(CHAT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Platform(format!("请求模型失败（{}）: {e}", cfg.model_id)))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Platform(format!("读取模型响应失败: {e}")))?;
    if !status.is_success() {
        return Err(model_error(status, &text, &cfg.model_id));
    }
    let data: Value = serde_json::from_str(&text).map_err(|e| {
        AppError::Platform(format!(
            "模型响应不是 Responses 格式（{}）: {e}",
            cfg.model_id
        ))
    })?;
    let turn = crate::ai_responses::parse_response(&data)
        .map_err(|e| AppError::Platform(format!("模型响应解析失败（{}）: {e}", cfg.model_id)))?;
    crate::diag::log(
        "interview",
        &format!(
            "模型={} 耗时={}ms 回复长度={}",
            cfg.model_id,
            started.elapsed().as_millis(),
            turn.content.chars().count()
        ),
    );
    Ok(turn.content)
}

async fn chat_with_tools_responses(
    cfg: &AgentModelConfig,
    messages: Vec<Value>,
    tools: &[Value],
    max_tokens: u32,
) -> Result<ToolReply> {
    let started = Instant::now();
    let body = crate::ai_responses::build_body(
        &cfg.model_id,
        &messages,
        Some(tools),
        crate::ai_store::ThinkingLevel::Off,
        false,
        Some(max_tokens),
    )?;
    let url = crate::ai_responses::endpoint(&cfg.base_url);
    let resp = HTTP
        .clone()
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .timeout(CHAT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Platform(format!("请求模型失败（{}）: {e}", cfg.model_id)))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Platform(format!("读取模型响应失败: {e}")))?;
    if !status.is_success() {
        return Err(model_error(status, &text, &cfg.model_id));
    }
    let data: Value = serde_json::from_str(&text).map_err(|e| {
        AppError::Platform(format!(
            "模型响应不是 Responses 格式（{}）: {e}",
            cfg.model_id
        ))
    })?;
    let turn = crate::ai_responses::parse_response(&data)
        .map_err(|e| AppError::Platform(format!("模型响应解析失败（{}）: {e}", cfg.model_id)))?;
    let tool_calls = turn
        .tool_calls
        .iter()
        .map(|call| ToolCall {
            id: call.id.clone(),
            function: ToolCallFunction {
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            },
        })
        .collect::<Vec<_>>();
    crate::diag::log(
        "interview",
        &format!(
            "模型={} 工具轮耗时={}ms 正文长度={} 工具调用={}",
            cfg.model_id,
            started.elapsed().as_millis(),
            turn.content.chars().count(),
            tool_calls.len()
        ),
    );
    Ok(ToolReply {
        content: turn.content,
        tool_calls,
        responses_output: turn.output_items,
    })
}

/// 把服务端错误响应整理成可读的 AppError（chat / chat_stream 共用）。
fn model_error(status: reqwest::StatusCode, text: &str, model: &str) -> AppError {
    let detail = serde_json::from_str::<ChatErrorBody>(text)
        .ok()
        .and_then(|b| b.error.and_then(|e| e.message).or_else(|| b.message))
        .unwrap_or_else(|| text.chars().take(300).collect());
    AppError::Platform(format!("模型返回 {status}（{model}）: {detail}"))
}

/// 流式对话：每收到一段正文增量就回调 `on_delta`，返回完整回复文本。
///
/// 消息是 OpenAI 兼容的 JSON 数组（工具轮里含 assistant/tool 消息）。
/// SSE 逐行解析 `data: {...}`，只取 `delta.content`，思考增量与用法帧忽略
/// （请求已带 enable_thinking=false，这里是防御：端点不认该参数时
/// 思考内容也不会混进正文）。
pub async fn chat_stream_values(
    cfg: &AgentModelConfig,
    messages: Vec<Value>,
    max_tokens: u32,
    temperature: f32,
    mut on_delta: impl FnMut(&str),
) -> Result<String> {
    if cfg.provider == "openai" {
        return chat_stream_responses(cfg, messages, max_tokens, on_delta).await;
    }
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let started = Instant::now();
    let client = HTTP.clone();
    let body = json!({
        "model": cfg.model_id,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": temperature,
        "stream": true,
        "enable_thinking": false,
    });
    let mut resp = client
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .timeout(CHAT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Platform(format!("请求模型失败（{}）: {e}", cfg.model_id)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| AppError::Platform(format!("读取模型响应失败: {e}")))?;
        return Err(model_error(status, &text, &cfg.model_id));
    }

    let mut full = String::new();
    let mut buf: Vec<u8> = Vec::new();
    // 首个正文增量到达的时刻：区分「真流式」与「服务端一次性吐完」
    let mut first_at: Option<std::time::Duration> = None;
    loop {
        let chunk = resp
            .chunk()
            .await
            .map_err(|e| AppError::Platform(format!("读取模型流式响应失败: {e}")))?;
        let Some(bytes) = chunk else {
            break; // 流结束
        };
        buf.extend_from_slice(&bytes);
        // 只消费完整行，半行留给下一轮
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&buf[..pos]).trim().to_string();
            buf.drain(..=pos);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" || data.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(data) else {
                continue;
            };
            let piece = value["choices"][0]["delta"]["content"]
                .as_str()
                .unwrap_or_default();
            if !piece.is_empty() {
                if first_at.is_none() {
                    first_at = Some(started.elapsed());
                }
                full.push_str(piece);
                on_delta(piece);
            }
        }
    }
    crate::diag::log(
        "interview",
        &format!(
            "模型={} 首字={}ms 总耗时={}ms 回复长度={}",
            cfg.model_id,
            first_at.map(|d| d.as_millis()).unwrap_or(0),
            started.elapsed().as_millis(),
            full.chars().count()
        ),
    );
    Ok(full)
}

async fn chat_stream_responses(
    cfg: &AgentModelConfig,
    messages: Vec<Value>,
    max_tokens: u32,
    mut on_delta: impl FnMut(&str),
) -> Result<String> {
    let url = crate::ai_responses::endpoint(&cfg.base_url);
    let started = Instant::now();
    let body = crate::ai_responses::build_body(
        &cfg.model_id,
        &messages,
        None,
        crate::ai_store::ThinkingLevel::Off,
        true,
        Some(max_tokens),
    )?;
    let mut resp = HTTP
        .clone()
        .post(&url)
        .header("Authorization", format!("Bearer {}", cfg.api_key))
        .timeout(CHAT_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Platform(format!("请求模型失败（{}）: {e}", cfg.model_id)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| AppError::Platform(format!("读取模型响应失败: {e}")))?;
        return Err(model_error(status, &text, &cfg.model_id));
    }
    let mut stream = crate::ai_responses::ResponsesStream::default();
    let mut first_at: Option<std::time::Duration> = None;
    let mut buf: Vec<u8> = Vec::new();
    let mut consume = |data: &str,
                       stream: &mut crate::ai_responses::ResponsesStream|
     -> Result<()> {
        let mut emit = |kind: crate::ai_responses::DeltaKind, text: &str| {
            if matches!(kind, crate::ai_responses::DeltaKind::Content) {
                if first_at.is_none() {
                    first_at = Some(started.elapsed());
                }
                on_delta(text);
            }
        };
        stream
            .absorb(data, &mut emit)
            .map_err(|e| AppError::Platform(format!("模型流式响应解析失败（{}）: {e}", cfg.model_id)))
    };
    loop {
        let chunk = resp
            .chunk()
            .await
            .map_err(|e| AppError::Platform(format!("读取模型流式响应失败: {e}")))?;
        let Some(bytes) = chunk else {
            break;
        };
        buf.extend_from_slice(&bytes);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&buf[..pos]).trim().to_string();
            buf.drain(..=pos);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            consume(data, &mut stream)?;
        }
    }
    let tail = String::from_utf8_lossy(&buf).trim().to_string();
    if let Some(data) = tail.strip_prefix("data:") {
        let data = data.trim();
        if !data.is_empty() && data != "[DONE]" {
            consume(data, &mut stream)?;
        }
    }
    let turn = stream.into_turn().map_err(|e| {
        AppError::Platform(format!("模型流式响应解析失败（{}）: {e}", cfg.model_id))
    })?;
    crate::diag::log(
        "interview",
        &format!(
            "模型={} 首字={}ms 总耗时={}ms 回复长度={}",
            cfg.model_id,
            first_at.map(|d| d.as_millis()).unwrap_or(0),
            started.elapsed().as_millis(),
            turn.content.chars().count()
        ),
    );
    Ok(turn.content)
}

/// 把 base64 的 WAV 音频和文本提示组合成一条 user 消息。
///
/// 主控只收音频，所以这里不接受图片：屏幕帧只由面试者按主控的判定结果附带。
pub fn user_audio_message(prompt: &str, wav_base64: &str) -> ChatMessage {
    ChatMessage {
        role: "user",
        content: vec![
            ContentPart::Text {
                text: prompt.to_string(),
            },
            ContentPart::InputAudio {
                input_audio: InputAudio {
                    data: format!("data:audio/wav;base64,{wav_base64}"),
                    format: "wav",
                },
            },
        ],
    }
}

pub fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}
