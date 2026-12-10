//! 面试者智能体：接收主控下发的输入（问题转写 + 当前屏幕帧 + 主上下文），
//! 调自己的模型作答，输出文字。

use super::coordinator::Intent;
use super::config::AgentModelConfig;
use super::context;
use super::openai_client::{self, ChatMessage, ContentPart, ImageUrl};
use crate::error::Result;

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
    on_delta: &mut (dyn FnMut(&str) + Send),
) -> Result<String> {
    let mut messages = vec![ChatMessage {
        role: "system",
        content: vec![ContentPart::Text {
            text: ANSWER_SYSTEM.to_string(),
        }],
    }];

    // 主上下文：把之前的问答历史拼成一段情景（用户自己管内容，这里原样带给模型）
    let history = context::transcript_for_model();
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

    openai_client::chat_stream(cfg, messages, 1024, 0.6, |piece| on_delta(piece)).await
}
