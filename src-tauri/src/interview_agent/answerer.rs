//! 面试者智能体：接收主控下发的输入（问题转写 + 当前屏幕帧 + 主上下文），
//! 调自己的模型作答，输出文字。工具开启时先做最多 2 次工具调用，最后一轮仍流式出答案。

use std::time::Duration;

use serde_json::{json, Value};

use super::coordinator::Intent;
use super::config::AgentModelConfig;
use super::openai_client::{self, ChatMessage, ContentPart, ImageUrl};
use super::tools::ToolSetup;
use crate::error::{AppError, Result};

/// 面试者侧日志统一走这个 tag：路由层按它标 `(面试者)`
fn log(msg: &str) {
    crate::diag::log("interview.answerer", msg);
}

/// 工具阶段总预算：超时不再调工具，直接按已有上下文作答
const TOOL_TOTAL_BUDGET: Duration = Duration::from_secs(20);
/// 单轮问答最多执行的工具调用次数
const MAX_TOOL_CALLS: usize = 2;
/// 单条工具结果回填上限
const TOOL_RESULT_LIMIT: usize = 20_000;

/// 面试者智能体的角色设定
const ANSWER_SYSTEM: &str = r#"你是远程面试中的面试者本人。面试官的问题会以文字提供给你（必要时附带面试者屏幕截图）。要求：
1. 直接给出可口头说出的回答：简洁、口语化、有条理；
2. 技术题先给结论再给要点，控制在 200 字以内；
3. 不要复述问题，不要输出「作为 AI」之类的字眼；
4. 屏幕截图里有代码或题目细节时以截图内容为准。"#;

/// 调面试者模型作答，流式返回：每生成一段就回调 `on_delta`，
/// 全部生成完后返回完整回答文字。
///
/// `frame` 是**主控判定需要时才截的那一帧屏幕**（本函数不自己截屏）。
/// 主控说不用，这里就是 None，请求里不会出现任何图片。
pub async fn answer_stream(
    cfg: &AgentModelConfig,
    intent: &Intent,
    frame: Option<&str>,
    app: &tauri::AppHandle,
    tools: &ToolSetup,
    on_delta: &mut (dyn FnMut(&str) + Send),
) -> Result<String> {
    let mut messages = vec![ChatMessage {
        role: "system",
        content: vec![ContentPart::Text {
            text: ANSWER_SYSTEM.to_string(),
        }],
    }];

    // 主上下文：把之前的问答历史拼成一段情景（用户自己管内容，这里原样带给模型）
    let history = crate::context_adapters::interview::transcript_for_model();
    if !history.is_empty() {
        messages.push(ChatMessage::text(
            "user",
            format!("以下是之前对话的整理记录，供参考：\n{history}"),
        ));
        messages.push(ChatMessage::text("assistant", "明白，我会结合以上背景回答。"));
    }

    // 当前问题：题目在屏幕上时提示以截图为准，否则纯文字作答
    let prompt = if frame.is_some() {
        format!(
            "面试官说：{}\n（原话：{}）\n题目内容在附带的屏幕截图里，请以截图为准作答。",
            intent.summary, intent.transcript
        )
    } else {
        format!(
            "面试官刚问：{}\n（原话：{}）\n请直接给出你的口头回答。",
            intent.summary, intent.transcript
        )
    };
    let mut parts = vec![ContentPart::Text { text: prompt }];
    if let Some(url) = frame {
        parts.push(ContentPart::ImageUrl {
            image_url: ImageUrl {
                url: url.to_string(),
            },
        });
    }
    messages.push(ChatMessage { role: "user", content: parts });

    log(&format!(
        "开始作答：摘要 {} 字，屏幕帧 {}",
        intent.summary.chars().count(),
        if frame.is_some() { "有" } else { "无" }
    ));
    let mut json_messages = messages
        .iter()
        .map(serde_json::to_value)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| AppError::Platform(format!("序列化作答消息失败: {e}")))?;
    let tool_defs = tools.definitions();
    if !tool_defs.is_empty() {
        json_messages = run_tool_rounds(cfg, json_messages, &tool_defs, app, tools).await;
    }
    stream_answer(cfg, json_messages, on_delta).await
}

/// 工具轮：非流式请求让模型决定是否调工具，最多执行 2 次调用，总预算 20 秒。
async fn run_tool_rounds(
    cfg: &AgentModelConfig,
    mut messages: Vec<Value>,
    tool_defs: &[Value],
    app: &tauri::AppHandle,
    tools: &ToolSetup,
) -> Vec<Value> {
    let host = tools.host(app);
    let deadline = tokio::time::Instant::now() + TOOL_TOTAL_BUDGET;
    let mut executed = 0usize;
    while executed < MAX_TOOL_CALLS {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            log("工具阶段总时长已到，直接按已有上下文作答");
            break;
        }
        let reply = match tokio::time::timeout(
            remaining,
            openai_client::chat_with_tools(cfg, messages.clone(), tool_defs, 1024, 0.6),
        )
        .await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                log(&format!(
                    "工具轮请求失败，按已有上下文作答：{error}"
                ));
                break;
            }
            Err(_) => {
                log("工具轮超过总时长预算，按已有上下文作答");
                break;
            }
        };
        let openai_client::ToolReply {
            content,
            tool_calls,
            responses_output,
        } = reply;
        if tool_calls.is_empty() {
            break;
        }
        let budget = MAX_TOOL_CALLS - executed;
        let accepted: Vec<_> = tool_calls.into_iter().take(budget).collect();
        let mut assistant = json!({
            "role": "assistant",
            "content": if content.trim().is_empty() {
                Value::Null
            } else {
                Value::String(content)
            },
            "tool_calls": accepted
                .iter()
                .map(|tc| json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.function.name,
                        "arguments": tc.function.arguments,
                    }
                }))
                .collect::<Vec<_>>(),
        });
        if !responses_output.is_empty() {
            assistant["_responses_output"] = json!(responses_output);
        }
        messages.push(assistant);
        for tc in &accepted {
            executed += 1;
            let result = if tokio::time::Instant::now() >= deadline {
                log(&format!("工具阶段超时，未执行 {}", tc.function.name));
                json!({ "ok": false, "error": "工具阶段总时长超过 20 秒，本次调用未执行" })
                    .to_string()
            } else {
                let started = crate::diag::now_ms();
                let text =
                    super::tools::execute(&host, &tc.function.name, &tc.function.arguments).await;
                log(&format!(
                    "[工具] {} {}ms 结果 {} 字",
                    tc.function.name,
                    crate::diag::now_ms() - started,
                    text.chars().count()
                ));
                text
            };
            let truncated: String = result.chars().take(TOOL_RESULT_LIMIT).collect();
            messages.push(json!({
                "role": "tool",
                "tool_call_id": tc.id,
                "content": truncated,
            }));
        }
    }
    messages
}

/// 最后一轮流式作答（工具结果作为上下文带入）
async fn stream_answer(
    cfg: &AgentModelConfig,
    messages: Vec<Value>,
    on_delta: &mut (dyn FnMut(&str) + Send),
) -> Result<String> {
    let answer_t0 = crate::diag::now_ms();
    let mut first_piece_ms = 0i64;
    let answer = match openai_client::chat_stream_values(cfg, messages, 1024, 0.6, |piece| {
        if first_piece_ms == 0 {
            first_piece_ms = crate::diag::now_ms();
        }
        on_delta(piece)
    })
    .await
    {
        Ok(answer) => answer,
        Err(error) => {
            log(&format!(
                "[lat] 作答失败 {}ms：{error}",
                crate::diag::now_ms() - answer_t0
            ));
            return Err(error);
        }
    };
    log(&format!(
        "[lat] 作答 首片{}ms 总{}ms",
        if first_piece_ms == 0 {
            -1
        } else {
            first_piece_ms - answer_t0
        },
        crate::diag::now_ms() - answer_t0
    ));
    log(&format!("作答完成：{} 字", answer.chars().count()));
    Ok(answer)
}
