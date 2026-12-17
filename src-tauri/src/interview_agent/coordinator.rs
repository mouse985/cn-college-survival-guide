//! 主控智能体：拿全局信息（考官语音段 + 屏幕帧），做快速意图分析，
//! 自主决定「这段话说完了吗、是不是题」，说完了就把整理好的输入下发给
//! 面试者智能体，并把结果显示到悬浮窗。
//!
//! 意图分析约定：主控模型必须支持音频输入，输出严格 JSON：
//! `{"complete": bool, "is_question": bool, "summary": string, "transcript": string}`
//! 解析失败视为该段无效（记日志），不降级、不重试文本兜底。

use serde::Deserialize;

use crate::context_adapters::interview::{self, Role};
use super::{openai_client, screen, SessionStatus};
use crate::error::{AppError, Result};

/// 一轮完整问答：主控判定的问题摘要 + 面试者的回答
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answered {
    pub summary: String,
    pub answer: String,
}

/// 主控对一段语音的判定结果。
///
/// 只反序列化模型输出，字段名必须与 INTENT_PROMPT 约定的 snake_case
/// 完全一致——曾经标成 camelCase，模型给的 `is_question` 对不上
/// `isQuestion`，整段被当垃圾丢弃，表现为长时间无反馈。
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "snake_case")]
pub struct Intent {
    /// 这段话说完了吗（没说完继续听）
    pub complete: bool,
    /// 是不是一道需要回答的问题/题目
    pub is_question: bool,
    /// 一句话概括这段话（悬浮窗与上下文用）
    pub summary: String,
    /// 尽量完整的转写文本（作答与上下文用）
    pub transcript: String,
    /// 作答所需的题目是否在面试者屏幕上。
    ///
    /// 这一项**完全由主控主观判断**，代码里没有任何关键词匹配或二次修正：
    /// 它说 true 就截屏附给面试者，说 false 就不截。判错了就调提示词，
    /// 不用代码逻辑去推翻模型的决定。
    pub need_screen: bool,
    /// 判定的依据，只写诊断日志用于事后归因，不参与任何分支
    #[serde(default)]
    pub screen_reason: String,
}

/// 题目来源接口：面试官屏幕上提供的题目 API 稍后接入。
/// 本期 `NoopProvider` 恒返回 None；用户提供 API 后实现一个新 Provider 挂进来。
pub trait QuestionProvider: Send + Sync {
    fn fetch(&self) -> Result<Option<String>>;
}

pub struct NoopProvider;

impl QuestionProvider for NoopProvider {
    fn fetch(&self) -> Result<Option<String>> {
        Ok(None)
    }
}

/// 主控的判定规则。
///
/// 注意：主控**只收音频、看不到屏幕**。所以「题目在不在屏幕上」只能靠
/// 语义推断——面试官要求作答，但题目内容没有在语音里交代，缺口就落在屏幕上。
/// 保守倾向写在提示词里（拿不准判 true），而不是靠代码关键词兜底。
const INTENT_PROMPT: &str = r#"你是远程面试中的主控智能体。你只能听到面试官说的话，看不到面试者的屏幕。
你不负责回答问题，只负责判断三件事：这段话说完了没有、是不是在要求面试者作答、作答所需的题目在不在屏幕上。

判定规则：
1. complete：这段话说完了吗？话没说完、明显还在组织语言，就是 false。
2. is_question：这是不是在要求面试者回答或动手做题？打招呼、评价、闲聊、自言自语都是 false。
3. need_screen：作答所需的题目内容，是否只可能在面试者的电脑屏幕上？
   - 面试官发出作答指令（「来做一下这道题」「你看下这个」「第三题」），但没有把题目内容说出来 → true
   - 面试官已经把题目完整说出来了（「谈谈你对分布式锁的理解」「请做一下自我介绍」）→ false
   - 只是打招呼、评价、闲聊 → false
   - 拿不准时一律判 true：多发一张截图只多花几百毫秒，漏发会让面试者手里没有题目。
4. summary：用不超过 30 字概括这段话。
5. transcript：这段话的完整转写。只转写听到的内容，不要补全题目，也不要作答。
6. screen_reason：一句话说明 need_screen 的判断依据。

示例：
「请做一个自我介绍」→ complete=true is_question=true need_screen=false
「来做一下这道题」→ complete=true is_question=true need_screen=true（没说题目是什么）
「你看下这个函数有什么问题」→ complete=true is_question=true need_screen=true（「这个函数」不在语音里）
「谈谈你对缓存击穿的理解」→ complete=true is_question=true need_screen=false
「好，我们看下一题」→ complete=true is_question=true need_screen=true
「嗯，不错」→ complete=true is_question=false need_screen=false
「那个，我们继续吧」→ complete=true is_question=false need_screen=false

只输出一个 JSON 对象，不要输出任何其他文字：
{"complete": bool, "is_question": bool, "need_screen": bool, "summary": string, "transcript": string, "screen_reason": string}"#;

/// 对一段考官语音做意图分析。返回 None = 这段不用处理（没说完/不是题/解析失败）。
pub async fn analyze(
    cfg: &super::config::AgentModelConfig,
    wav_bytes: &[u8],
    provider: &dyn QuestionProvider,
) -> Result<Option<Intent>> {
    // 主控只听音频：屏幕要不要看由它自己判断，代码不预先塞图进来
    let audio_b64 = openai_client::b64(wav_bytes);
    let message = openai_client::user_audio_message(INTENT_PROMPT, &audio_b64);
    let intent_t0 = crate::diag::now_ms();
    let raw = match openai_client::chat(cfg, vec![message], 512, 0.0).await {
        Ok(raw) => raw,
        Err(error) => {
            crate::diag::log(
                "interview",
                &format!("[lat] 意图判定失败 {}ms：{error}", crate::diag::now_ms() - intent_t0),
            );
            return Err(error);
        }
    };
    crate::diag::log(
        "interview",
        &format!("[lat] 意图判定 {}ms", crate::diag::now_ms() - intent_t0),
    );
    let intent = match parse_intent(&raw) {
        Some(intent) => intent,
        None => {
            crate::diag::log(
                "interview",
                &format!(
                    "[主控] 意图分析输出不是约定 JSON，本段忽略：{}",
                    raw.chars().take(200).collect::<String>()
                ),
            );
            return Ok(None);
        }
    };
    crate::diag::log(
        "interview",
        &format!(
            "[主控] complete={} is_question={} need_screen={} 理由={}",
            intent.complete, intent.is_question, intent.need_screen, intent.screen_reason
        ),
    );
    if !intent.complete {
        // 没说完：把半句写进上下文，主控继续听，下一段一起判
        interview::push_new(Role::Interviewer, "partial", intent.transcript.clone());
        return Ok(None);
    }
    // 题目 API：屏幕上贴着结构化题目时，以 API 文本优先补充
    let extra = provider.fetch()?.unwrap_or_default();
    if !intent.is_question {
        // 说完了但不是题：记入上下文（可能是背景交代），不下发作答
        interview::push_new(Role::Interviewer, "chat", intent.transcript.clone());
        return Ok(None);
    }
    let mut transcript = intent.transcript.clone();
    if !extra.is_empty() {
        transcript.push_str("\n[屏幕题目]\n");
        transcript.push_str(&extra);
    }
    Ok(Some(Intent {
        complete: intent.complete,
        is_question: intent.is_question,
        summary: intent.summary,
        transcript,
        need_screen: intent.need_screen,
        screen_reason: intent.screen_reason,
    }))
}

/// 解析模型输出里的 JSON（容忍 ```json 围栏与前后杂文字）。
fn parse_intent(raw: &str) -> Option<Intent> {
    let text = raw.trim();
    let candidate = if let Some(start) = text.find('{') {
        let end = text.rfind('}')?;
        if end < start {
            return None;
        }
        &text[start..=end]
    } else {
        text
    };
    serde_json::from_str::<Intent>(candidate).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_json() {
        let intent = parse_intent(
            r#"{"complete": true, "is_question": true, "summary": "自我介绍", "transcript": "请介绍一下你自己", "need_screen": false, "screen_reason": "题目已经在语音里"}"#,
        );
        let intent = intent.expect("应解析成功");
        assert!(intent.complete && intent.is_question);
        assert!(!intent.need_screen);
        assert_eq!(intent.transcript, "请介绍一下你自己");
    }

    #[test]
    fn parses_fenced_json() {
        let intent = parse_intent("```json\n{\"complete\": false, \"is_question\": false, \"summary\": \"没说完\", \"transcript\": \"那个\", \"need_screen\": true, \"screen_reason\": \"指代不在语音里\"}\n```");
        let intent = intent.expect("围栏 JSON 应解析成功");
        assert!(!intent.complete);
        assert!(intent.need_screen);
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_intent("抱歉，我听不清").is_none());
    }

    #[test]
    fn screen_reason_is_optional() {
        // 理由只用于日志归因，模型漏给不该让整段判定失效
        let intent = parse_intent(
            r#"{"complete": true, "is_question": true, "summary": "题在屏幕", "transcript": "来做一下这道题", "need_screen": true}"#,
        )
        .expect("缺 screen_reason 也应解析成功");
        assert!(intent.need_screen);
        assert_eq!(intent.screen_reason, "");
    }

    #[test]
    fn missing_need_screen_is_rejected() {
        // need_screen 决定要不要截屏，绝不能给默认值静默通过——
        // 缺字段就让本段无效并记日志，这样能从日志里看到模型的输出问题
        assert!(parse_intent(
            r#"{"complete": true, "is_question": true, "summary": "x", "transcript": "y"}"#
        )
        .is_none());
    }
}

/// 把一段 PCM 走完「意图分析 → 决定是否下发 → 面试者作答」的流程。
///
/// `partial` 在作答过程中被多次回调：`(问题摘要, 已生成的部分回答)`。
/// 首次回调发生在模型开跑前（text 为空串），调用方借此把问题先亮到悬浮窗；
/// 之后每收到一段流式增量回调一次。返回 Some(Answered) = 本轮产生了新回答。
pub async fn process_segment(
    coordinator_cfg: &super::config::AgentModelConfig,
    answerer_cfg: &super::config::AgentModelConfig,
    pcm: &[i16],
    provider: &dyn QuestionProvider,
    status: &SessionStatus,
    app: &tauri::AppHandle,
    tools: &super::tools::ToolSetup,
    partial: &mut (dyn FnMut(&str, &str) + Send),
) -> Result<Option<Answered>> {
    use super::capture::pcm_to_wav;

    let wav = pcm_to_wav(pcm);
    status.set_coordinator("analyzing");
    let res = analyze(coordinator_cfg, &wav, provider).await;
    status.set_coordinator("listening");
    let intent = match res {
        Ok(Some(intent)) => intent,
        Ok(None) => return Ok(None),
        Err(e) => return Err(e),
    };
    // 完整的题：写入主上下文，下发给面试者智能体
    interview::push_new(Role::Interviewer, "question", intent.transcript.clone());
    let summary = intent.summary.clone();

    // 主控说题目在屏幕上才去截；它说不用就不截。
    // 这里没有任何"补一刀"的逻辑：模型判错就是判错，修的是提示词。
    //
    // 截屏是同步 GDI 调用（全屏 BitBlt + 缩放 + JPEG），丢进 blocking 线程池，
    // 否则会占住 tokio 的 worker，连带拖慢同 runtime 上的状态轮询。
    let frame = if intent.need_screen {
        let url = tauri::async_runtime::spawn_blocking(screen::grab_frame)
            .await
            .map_err(|e| AppError::Platform(format!("截屏任务失败: {e}")))?
            .map_err(|e| AppError::Platform(format!("主控要求读取屏幕，但截屏失败: {e}")))?;
        Some(url)
    } else {
        None
    };
    crate::diag::log(
        "interview",
        &format!(
            "[主控] 下发面试者 need_screen={} 实际附帧={}",
            intent.need_screen,
            frame.is_some()
        ),
    );

    status.set_answerer("answering");
    // 先把问题亮出去：答案还在生成时用户就知道考官问了什么
    partial(&summary, "");
    let mut acc = String::new();
    let summary_for_stream = summary.clone();
    let answered = super::answerer::answer_stream(
        answerer_cfg,
        &intent,
        frame.as_deref(),
        app,
        tools,
        &mut |delta| {
            acc.push_str(delta);
            partial(&summary_for_stream, &acc);
        },
    )
    .await;
    status.set_answerer("idle");
    let answer = answered?;
    Ok(Some(Answered { summary, answer }))
}
