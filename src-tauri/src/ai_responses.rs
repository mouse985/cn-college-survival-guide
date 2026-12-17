//! OpenAI Responses API 转换层：把应用内的对话历史/工具表转成 Responses 请求，
//! 并把非流式与 SSE 流式响应还原成统一的回合结构。

use serde_json::{json, Value};

use crate::ai_store::ThinkingLevel;
use crate::error::{AppError, Result};

#[derive(Clone, Debug)]
pub(crate) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Turn {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub raw_message: Value,
    pub truncated: bool,
    pub output_items: Vec<Value>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum DeltaKind {
    Content,
    Reasoning,
}

pub(crate) fn endpoint(base_url: &str) -> String {
    format!("{}/responses", base_url.trim_end_matches('/'))
}

fn reasoning_effort(level: ThinkingLevel) -> &'static str {
    match level {
        ThinkingLevel::Off | ThinkingLevel::Low => "low",
        ThinkingLevel::Medium => "medium",
        ThinkingLevel::High => "high",
    }
}

fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn convert_user_part(part: &Value) -> Result<Value> {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "text" | "input_text" => Ok(json!({
            "type": "input_text",
            "text": part.get("text").and_then(Value::as_str).unwrap_or_default()
        })),
        "image_url" => {
            let url = part
                .pointer("/image_url/url")
                .and_then(Value::as_str)
                .or_else(|| part.get("image_url").and_then(Value::as_str))
                .unwrap_or_default();
            Ok(json!({ "type": "input_image", "image_url": url }))
        }
        "input_image" => Ok(part.clone()),
        "input_audio" => {
            if let Some(data) = part.pointer("/input_audio/data").and_then(Value::as_str) {
                Ok(json!({ "type": "input_audio", "audio_url": data }))
            } else {
                Ok(part.clone())
            }
        }
        other => Err(AppError::Api(format!(
            "Responses 转换不支持的内容块类型: {other}"
        ))),
    }
}

fn convert_tool(tool: &Value) -> Result<Value> {
    let kind = tool.get("type").and_then(Value::as_str).unwrap_or_default();
    if kind != "function" {
        return Ok(tool.clone());
    }
    if let Some(function) = tool.get("function") {
        let name = function
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if name.is_empty() {
            return Err(AppError::Api("工具定义缺少 function.name".into()));
        }
        let mut out = json!({
            "type": "function",
            "name": name,
            "parameters": function.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))
        });
        if let Some(description) = function.get("description") {
            out["description"] = description.clone();
        }
        if let Some(strict) = function.get("strict") {
            out["strict"] = strict.clone();
        }
        return Ok(out);
    }
    Ok(tool.clone())
}

pub(crate) fn build_body(
    model: &str,
    messages: &[Value],
    tools: Option<&[Value]>,
    level: ThinkingLevel,
    stream: bool,
    max_output_tokens: Option<u32>,
) -> Result<Value> {
    let mut instructions: Vec<String> = Vec::new();
    let mut input: Vec<Value> = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match role {
            "system" | "developer" => {
                let text = text_of(message.get("content"));
                if !text.trim().is_empty() {
                    instructions.push(text);
                }
            }
            "user" => {
                let converted = match message.get("content") {
                    Some(Value::String(text)) => Value::String(text.clone()),
                    Some(Value::Array(parts)) => Value::Array(
                        parts
                            .iter()
                            .map(convert_user_part)
                            .collect::<Result<Vec<_>>>()?,
                    ),
                    Some(Value::Null) | None => Value::String(String::new()),
                    Some(other) => {
                        return Err(AppError::Api(format!(
                            "Responses 不支持的用户消息内容: {}",
                            other
                        )))
                    }
                };
                input.push(json!({ "role": "user", "content": converted }));
            }
            "assistant" => {
                if let Some(items) = message.get("_responses_output").and_then(Value::as_array) {
                    input.extend(items.iter().cloned());
                    continue;
                }
                let content = text_of(message.get("content"));
                if !content.trim().is_empty() {
                    input.push(json!({ "role": "assistant", "content": content }));
                }
                if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                    for call in calls {
                        let function = call.get("function").cloned().unwrap_or(Value::Null);
                        let name = function.get("name").and_then(Value::as_str).unwrap_or_default();
                        if name.is_empty() {
                            continue;
                        }
                        input.push(json!({
                            "type": "function_call",
                            "call_id": call.get("id").and_then(Value::as_str).unwrap_or_default(),
                            "name": name,
                            "arguments": function.get("arguments").and_then(Value::as_str).unwrap_or("{}")
                        }));
                    }
                }
            }
            "tool" => {
                let output = match message.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": message.get("tool_call_id").and_then(Value::as_str).unwrap_or_default(),
                    "output": output
                }));
            }
            "" => return Err(AppError::Api("Responses 转换遇到缺少 role 的消息".into())),
            other => return Err(AppError::Api(format!("Responses 不支持的消息角色: {other}"))),
        }
    }

    let mut body = json!({
        "model": model,
        "input": input,
        "stream": stream,
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "reasoning": { "effort": reasoning_effort(level), "summary": "auto" }
    });
    if !instructions.is_empty() {
        body["instructions"] = json!(instructions.join("\n\n"));
    }
    if let Some(tools) = tools {
        let mut converted = Vec::new();
        for tool in tools {
            converted.push(convert_tool(tool)?);
        }
        if !converted.is_empty() {
            body["tools"] = json!(converted);
        }
    }
    if let Some(max) = max_output_tokens {
        body["max_output_tokens"] = json!(max);
    }
    Ok(body)
}

fn error_text(error: &Value) -> String {
    error
        .get("message")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .unwrap_or_else(|| error.to_string())
}

fn reasoning_text(item: &Value) -> String {
    let mut out = String::new();
    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
        for part in summary {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                out.push_str(text);
            }
        }
    }
    if out.is_empty() {
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for part in content {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
        }
    }
    out
}

pub(crate) fn parse_response(data: &Value) -> Result<Turn> {
    if let Some(error) = data.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Api(format!("Responses 错误: {}", error_text(error))));
    }
    if data.get("status").and_then(Value::as_str) == Some("failed") {
        let detail = data
            .get("error")
            .map(error_text)
            .unwrap_or_else(|| "响应状态为 failed".into());
        return Err(AppError::Api(format!("Responses 失败: {detail}")));
    }

    let output_items: Vec<Value> = data
        .get("output")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut raw_content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    for item in &output_items {
        match item.get("type").and_then(Value::as_str).unwrap_or_default() {
            "message" => {
                if let Some(content) = item.get("content").and_then(Value::as_array) {
                    for part in content {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            raw_content.push_str(text);
                        }
                    }
                }
            }
            "function_call" => {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if name.is_empty() {
                    continue;
                }
                let id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .or_else(|| item.get("id").and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_string();
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string();
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
            "reasoning" => reasoning.push_str(&reasoning_text(item)),
            _ => {}
        }
    }

    let truncated = data.get("status").and_then(Value::as_str) == Some("incomplete")
        && data
            .pointer("/incomplete_details/reason")
            .and_then(Value::as_str)
            .map(|reason| reason.contains("max_output_tokens"))
            .unwrap_or(false);
    let content = raw_content.trim().to_string();
    let mut raw_message = json!({ "role": "assistant", "content": raw_content });
    if !reasoning.is_empty() {
        raw_message["reasoning_content"] = json!(reasoning);
    }
    if !tool_calls.is_empty() {
        raw_message["tool_calls"] = json!(tool_calls
            .iter()
            .map(|call| json!({
                "id": call.id,
                "type": "function",
                "function": { "name": call.name, "arguments": call.arguments }
            }))
            .collect::<Vec<_>>());
    }
    if !output_items.is_empty() {
        raw_message["_responses_output"] = json!(output_items);
    }
    Ok(Turn {
        content,
        reasoning,
        tool_calls,
        raw_message,
        truncated,
        output_items,
    })
}

#[derive(Default)]
struct StreamCall {
    index: usize,
    call_id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub(crate) struct ResponsesStream {
    content: String,
    reasoning: String,
    calls: Vec<StreamCall>,
    final_response: Option<Value>,
}

impl ResponsesStream {
    fn slot(&mut self, index: usize) -> &mut StreamCall {
        if let Some(pos) = self.calls.iter().position(|call| call.index == index) {
            return &mut self.calls[pos];
        }
        self.calls.push(StreamCall {
            index,
            ..StreamCall::default()
        });
        self.calls.last_mut().expect("刚 push 过")
    }

    pub fn absorb(
        &mut self,
        data: &str,
        on_delta: &mut dyn FnMut(DeltaKind, &str),
    ) -> Result<()> {
        let value: Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(e) => {
                crate::diag::log(
                    "ai",
                    &format!("Responses 流式帧不是 JSON，已忽略: {e} {}", data.chars().take(120).collect::<String>()),
                );
                return Ok(());
            }
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    if !delta.is_empty() {
                        self.content.push_str(delta);
                        on_delta(DeltaKind::Content, delta);
                    }
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    if !delta.is_empty() {
                        self.reasoning.push_str(delta);
                        on_delta(DeltaKind::Reasoning, delta);
                    }
                }
            }
            "response.output_item.added" | "response.output_item.done" => {
                let item = value.get("item").cloned().unwrap_or(Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(self.calls.len() as u64) as usize;
                    let slot = self.slot(index);
                    if let Some(id) = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .or_else(|| item.get("id").and_then(Value::as_str))
                    {
                        slot.call_id = id.to_string();
                    }
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        if !name.is_empty() {
                            slot.name = name.to_string();
                        }
                    }
                    if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
                        if !arguments.is_empty() && slot.arguments.is_empty() {
                            slot.arguments = arguments.to_string();
                        }
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    self.slot(index).arguments.push_str(delta);
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(arguments) = value.get("arguments").and_then(Value::as_str) {
                    let index = value
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let slot = self.slot(index);
                    if !arguments.is_empty() {
                        slot.arguments = arguments.to_string();
                    }
                }
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                if let Some(response) = value.get("response") {
                    if kind == "response.failed" {
                        let detail = response
                            .get("error")
                            .map(error_text)
                            .unwrap_or_else(|| "响应失败".into());
                        return Err(AppError::Api(format!("Responses 流式失败: {detail}")));
                    }
                    self.final_response = Some(response.clone());
                }
            }
            "error" => {
                let detail = value
                    .get("error")
                    .map(error_text)
                    .or_else(|| value.get("message").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| value.to_string());
                return Err(AppError::Api(format!("Responses 流式错误: {detail}")));
            }
            _ => {}
        }
        Ok(())
    }

    pub fn into_turn(self) -> Result<Turn> {
        if let Some(response) = self.final_response {
            return parse_response(&response);
        }
        let mut calls = self.calls;
        calls.sort_by_key(|call| call.index);
        let tool_calls: Vec<ToolCall> = calls
            .into_iter()
            .filter(|call| !call.name.is_empty())
            .map(|call| ToolCall {
                id: call.call_id,
                name: call.name,
                arguments: if call.arguments.trim().is_empty() {
                    "{}".to_string()
                } else {
                    call.arguments
                },
            })
            .collect();
        let content = self.content.trim().to_string();
        let mut raw_message = json!({ "role": "assistant", "content": self.content });
        if !self.reasoning.is_empty() {
            raw_message["reasoning_content"] = json!(self.reasoning);
        }
        if !tool_calls.is_empty() {
            raw_message["tool_calls"] = json!(tool_calls
                .iter()
                .map(|call| json!({
                    "id": call.id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": call.arguments }
                }))
                .collect::<Vec<_>>());
        }
        Ok(Turn {
            content,
            reasoning: self.reasoning,
            tool_calls,
            raw_message,
            truncated: false,
            output_items: Vec::new(),
        })
    }
}
