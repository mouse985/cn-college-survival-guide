use crate::ai_store::{ResolvedModel, ThinkingLevel};
use crate::api::client::ChaoxingClient;
use crate::api::work::question_prompt;
use crate::error::{AppError, Result, TransientKind};
use crate::models::WorkQuestion;
use base64::Engine;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 图片直传模型前的最大边长 / JPEG 质量
/// 原图动辄几 MB，既拖慢请求又更容易触发网关超时；1280 足够看清题目文字
const IMAGE_MAX_SIDE: u32 = 1280;
const IMAGE_QUALITY: u8 = 85;
/// 单题最多带几张图：题干图 + 选项图 + 附件图一起算
///
/// 多模态的耗时与 token 都随张数线性增长，85 题的整卷里不设上限会被少数
/// 「每项一张图」的题拖垮整轮。
const IMAGE_BUDGET: usize = 8;

/// 题面 Referer（学习通图片 CDN 的防盗链口径）
const IMAGE_REFERER: &str = "https://mooc1.chaoxing.com/";

/// 只允许输出答案本身，杜绝解释与思考过程
///
/// 每次请求的 messages 只有 system + 当前题目，天然不会带上上一题，
/// 这也是「清理上下文」在协议层的落地方式。
///
/// 判断题改成「输出选项字母」：学习通的判断题选项是 `A. 对 / B. 错`，
/// 其提交值来自选项的 `val-param`（true/false）。让模型只回字母，
/// 既不会把「对/错」原样塞进提交字段，也比 `true/false` 更省 token。
fn system_prompt() -> String {
    format!(
        "你是学习通答题器。只输出最终答案，不要解释、不要重复题目。\n\
         题干或选项可能是图片，请先看图再作答。\n\n\
         {}",
        crate::api::work::ANSWER_ENVELOPE_RULES
    )
}

/// 单次作答最多尝试次数（含首次）。DeepSeek 的 500 是服务端瞬时故障，
/// 官方给的处理建议就是重试；4xx 是请求本身不合法，重试只会重复浪费调用。
const MAX_ATTEMPTS: usize = 3;

/// 退避间隔：先短后长，且全程串行——同一时刻只有一个请求在飞，不做并发重试
const RETRY_DELAY_MS: [u64; 2] = [1_500, 4_000];

/// 短补全（审题/自检）content 为空时，放宽到的重发上限
///
/// 有的中转网关无视 `thinking: disabled`，照样先把推理写满 `max_tokens=64`，
/// content 就是空的——审题这一步一失败，整份作业直接判失败（2026-11-17 真机）。
/// 预算放到 1K 足以让推理收尾 + 正文落地，且这类调用每题最多一两次。
const SHORT_RETRY_MAX_TOKENS: u32 = 1_024;

/// 单次 HTTP 超时，按思考档位联动
///
/// 思考档下模型先推理再作答：带图的一道 High 档题实测 40~90s，原来的固定 90s
/// 会把「慢」判成「错」，整卷因此挂掉。反过来 Off 档没有任何理由等 3 分钟——
/// 一道题卡住就是整条队列卡住。
const TIMEOUT_OFF_SECS: u64 = 90;
const TIMEOUT_LOW_SECS: u64 = 120;
/// 必须 ≥ 上层最大单题/单轮预算（cmd_rencaiya 单题 240s、agent::model_timeout(High) 240s），
/// 否则客户端先掐断，上层的「作答超时（240s，思考档位 High）」文案与降级逻辑永远不可达。
const TIMEOUT_THINK_SECS: u64 = 240;

/// 400 响应体里必须点名的思考字段
///
/// 只认字段名，不认 `unknown` / `invalid` 这类泛词：`invalid api key`、
/// `model unknown` 同样是 400，把它们当成「网关不支持思考」会把开关永久关掉，
/// 而且结论会落盘，用户再也开不回来。
const THINKING_FIELD_HINTS: [&str; 3] = ["thinking", "reasoning_effort", "reasoning"];

/// 每道题都要用，队列会克隆一份给智能体，因此这里派生 `Clone`
#[derive(Clone)]
pub struct DeepSeekSolver {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    provider: String,
    pub model: String,
    /// 深度思考档位：构造时固定，配置变化由 `agent::shared` 重建实例
    thinking: ThinkingLevel,
    /// 网关是否接受 `thinking` / `reasoning_effort`：默认乐观，被 400 教育后置 false
    ///
    /// 用 `Arc` 是为了让克隆体共享同一次探测结论——队列每道题都克隆一个 solver，
    /// 各持一份 `AtomicBool` 会让每道题都重新挨一次 400。
    thinking_supported: Arc<AtomicBool>,
    /// `ai.thinking.enabled` 只打一条：否则每道题一行，日志会被刷满
    thinking_logged: Arc<AtomicBool>,
}

/// 模型请求调用某个工具（OpenAI 兼容的 `tool_calls[]` 元素）
#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// 原始 JSON 字符串，不做预解析：模型偶尔给出非法 JSON，交给工具层报错
    pub arguments: String,
}

/// 一次补全的结果：可能是最终答案，也可能是「我要调用工具」
#[derive(Clone, Debug)]
pub struct ChatTurn {
    /// 最终答案文本（调用工具时通常为空）
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    /// 原始 assistant 消息。回填对话历史时必须原样放回，
    /// 否则会丢掉 tool_calls 的结构，下一轮请求 400
    pub raw_message: Value,
    /// `finish_reason == "length"`：输出撞到长度上限，被服务端截断。
    /// 此时 `tool_calls[].arguments` 往往是半截 JSON，直接执行只会报解析错误。
    pub truncated: bool,
}

/// 非 2xx 响应的处置结论
enum FailAction {
    /// 请求体已就地改好（思考降级 / 结论自愈），立刻重发
    Rewrite,
    /// 服务端可恢复错误，退避后重发
    Backoff(String),
    /// 放弃
    Fatal(AppError),
}

/// 流式分片的来源：正文还是思考
///
/// 思考开着时服务端会先下发 reasoning_content 再下发 content。
/// 两者都要能展示，但不能混成一段——上游按这个标记分块。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    /// `delta.content`：模型要交付的正文
    Content,
    /// `delta.reasoning_content`：模型的思考过程
    Reasoning,
}

/// 流式响应的累积器
///
/// 只保留拼装 `ChatTurn` 必需的部分：正文、思考原文、工具调用分片与结束原因。
/// 工具调用的 `arguments` 是按分片下发的，必须原样拼接后再交给工具层解析。
#[derive(Default)]
struct StreamAccum {
    content: String,
    reasoning: String,
    finish_reason: String,
    calls: Vec<StreamCall>,
}

#[derive(Default)]
struct StreamCall {
    index: usize,
    id: String,
    name: String,
    arguments: String,
}

impl DeepSeekSolver {
    pub fn new(cfg: &ResolvedModel, scopes: crate::ai_store::ThinkingScopes) -> Result<Self> {
        let key = cfg.api_key.trim();
        if key.is_empty() {
            return Err(AppError::Api(
                "尚未接入 AI：请在智能体配置 → 模型库中为角色接入模型".into(),
            ));
        }
        // 默认模型名是第三方中转的口径，网关认不认思考字段只能靠试：
        // 盘上已经记过「不认」就直接按关闭处理，连超时也按 Off 档算。
        let provider = cfg.provider.clone();
        let supported = if provider == "openai" {
            true
        } else {
            crate::ai_store::stored_thinking_support(&cfg.base_url).unwrap_or(true)
        };
        // 超时按**配置档位**算，不跟着「网关不支持」的结论走：思考可能仍在服务端开着
        // （它不认字段不代表它不想），而客户端的超时是建连时定死的、后来自愈也改不回来。
        // 按 Off 的 90 秒建客户端，等于给恢复后的思考档套了个 90 秒绞索。
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout_secs(
                scopes.subjective,
            )))
            .build()
            .map_err(|e| AppError::Api(format!("创建 AI 请求客户端失败: {e}")))?;
        Ok(Self {
            http,
            api_key: key.to_string(),
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            provider,
            model: cfg.model_id.clone(),
            thinking: scopes.subjective,
            thinking_supported: Arc::new(AtomicBool::new(supported)),
            thinking_logged: Arc::new(AtomicBool::new(false)),
        })
    }

    fn is_responses(&self) -> bool {
        self.provider == "openai"
    }

    /// 网关是否接受思考字段（探测结论；自适应之后可能由 `true` 变 `false`）
    pub fn thinking_supported(&self) -> bool {
        self.is_responses() || self.thinking_supported.load(Ordering::Relaxed)
    }

    /// 实际会生效的档位：网关不支持时一律 Off
    ///
    /// 公开是为了让上层按时档位联动超时（`agent::mod` 的单轮 `model_timeout`），
    /// 上层不必自己判断网关能力——降级结论在这里已经合过一次。
    pub fn thinking_level(&self) -> ThinkingLevel {
        if self.is_responses() || self.thinking_supported() {
            self.thinking
        } else {
            ThinkingLevel::Off
        }
    }

    /// 把深度思考档位写进请求体
    ///
    /// 接口只有两个字段：`thinking.type` 与 `reasoning_effort`。
    /// 关闭时必须显式发 `disabled`——服务端默认是开启。
    fn apply_thinking(body: &mut Value, level: ThinkingLevel) {
        let (kind, effort) = level.api_fields();
        body["thinking"] = json!({ "type": kind });
        if let Some(effort) = effort {
            body["reasoning_effort"] = json!(effort);
        }
    }

    /// 这个 400 是不是在喊「历史里的 `reasoning_content` 没回传」
    ///
    /// 这类错误是**思考模式开着**的证据：服务端在按 thinking 的规矩校验历史。它与
    /// 「网关不认字段」是两件相反的事，判定必须分开——混在一起就会把思考永久关掉，
    /// 而删掉字段恰恰让服务端继续开着思考却不校验，于是下一轮永远 400。
    fn is_reasoning_missing_error(status: reqwest::StatusCode, body: &str) -> bool {
        if status != reqwest::StatusCode::BAD_REQUEST {
            return false;
        }
        let lower = body.to_ascii_lowercase();
        lower.contains("reasoning")
            && (lower.contains("passed back") || lower.contains("must be passed"))
    }

    /// 这个 400 是不是在抱怨思考字段
    ///
    /// 判定必须便宜且保守：只有响应体点名了 `thinking` / `reasoning_effort` /
    /// `reasoning` 才算，且必须同时是 400。误判的代价是把思考永久关掉（结论会落盘）。
    ///
    /// **必须排除「reasoning_content 没有回传」这类错误**：那是本端多轮回填的缺陷
    /// （见 `parse_turn`），不是网关不认字段。判成「不支持」会落盘把思考永久关掉，
    /// 既掩盖真 bug，又让用户改了档位也开不回来（2026-11-17 真机事故：多轮工具循环
    /// 第 7 轮 400，整份作业直接失败）。
    fn is_thinking_unsupported_error(status: reqwest::StatusCode, body: &str) -> bool {
        if status != reqwest::StatusCode::BAD_REQUEST {
            return false;
        }
        let lower = body.to_ascii_lowercase();
        if lower.contains("passed back") || lower.contains("must be passed") {
            return false;
        }
        THINKING_FIELD_HINTS.iter().any(|hint| lower.contains(hint))
    }

    /// 降级第二步：把请求体里的思考字段整个摘掉
    ///
    /// 只有网关连 `thinking` 这个字段名都不认（unknown field）才需要走到这一步。
    ///
    /// **只摘请求体字段，历史消息里的 `reasoning_content` 一个字都不许动。**
    /// 曾经这里连历史一起摘，理由是「那类网关也不认这条历史字段」——这条理由从来没被
    /// 任何一次响应证实过，可后果很硬：服务端默认开着思考，一旦它按 thinking 的规矩校验
    /// 历史（DeepSeek 就是这么干的），被我们摘掉 `reasoning_content` 的那几轮必然报
    /// `must be passed back`，于是多轮对话第 2 轮就永远失败（2026-11-17 真机事故）。
    /// 反过来，不认识这条消息字段的网关通常只是忽略它，代价远小于把服务端要的东西删掉。
    fn strip_thinking_fields(body: &mut Value) {
        if let Some(map) = body.as_object_mut() {
            map.remove("thinking");
            map.remove("reasoning_effort");
        }
    }

    /// 降级第一步：把思考显式关掉（字段保留）
    ///
    /// 服务端**默认开启**思考，所以「删掉字段」不等于「关掉思考」：删完之后服务端仍按
    /// thinking 模式校验历史，于是继续报「reasoning_content must be passed back」。
    /// 第一步必须是写 `disabled`，只有这一步也被拒，才说明网关不认字段本身。
    fn disable_thinking_fields(body: &mut Value) {
        if let Some(map) = body.as_object_mut() {
            map.remove("reasoning_effort");
            map.insert("thinking".to_string(), json!({ "type": "disabled" }));
        }
    }

    /// 写思考字段的唯一入口：先问网关能力，再写字段
    ///
    /// 网关判过「不支持」时这里**不摘字段**，只留原样：`post` 会拿一份没动过的副本
    /// 来摘再发。摘字段要留原件，否则「历史缺 reasoning_content」的 400 一旦出现，
    /// 就再也没法把那几条消息原文交回去了（见 `post` 里的反向自愈分支）。
    fn thinking_body(&self, body: &mut Value, level: ThinkingLevel) {
        if !self.thinking_supported() {
            return;
        }
        Self::apply_thinking(body, level);
    }

    /// 记录「本实例已按思考档发请求」，只记一条
    fn note_thinking_used(&self) {
        let level = self.thinking_level();
        if level == ThinkingLevel::Off {
            return;
        }
        if self.thinking_logged.swap(true, Ordering::Relaxed) {
            return;
        }
        crate::diag::log(
            "ai",
            &format!("thinking.enabled level={:?} model={}", level, self.model),
        );
    }

    /// 网关拒了思考字段：内存置位 + 落盘 + 一条 fallback 日志
    fn mark_thinking_unsupported(&self, raw: &str) {
        let was_supported = self.thinking_supported.swap(false, Ordering::Relaxed);
        crate::ai_store::record_thinking_support(&self.base_url, false);
        crate::diag::log(
            "ai",
            &format!(
                "thinking.fallback 网关不认思考字段，已降级为 disabled（此前视为{}）base_url={} model={} 响应={}",
                if was_supported { "支持" } else { "不支持" },
                self.base_url,
                self.model,
                truncate(raw, 120)
            ),
        );
    }

    /// 反证成立：网关其实认思考字段，把落盘的「不支持」结论翻回来
    ///
    /// 2026-11-17 真机事故的第二层：09:55 把「历史缺 reasoning_content」的 400 记成了
    /// 「网关不认思考字段」并落盘（`ai_config.json` 的 `thinking_supported: false`），
    /// 此后每一次请求都在摘字段——服务端默认开着思考，摘字段等于「继续校验历史」，
    /// 于是第二轮必 400，重启也没用。这条日志与那一次是对应的。
    fn restore_thinking(&self, raw: &str) {
        self.thinking_supported.store(true, Ordering::Relaxed);
        crate::ai_store::record_thinking_support(&self.base_url, true);
        crate::diag::log(
            "ai",
            &format!(
                "thinking.restore 网关其实接受思考字段，已撤销「不支持」结论并恢复档位 {:?} base_url={} model={} 响应={}",
                self.thinking,
                self.base_url,
                self.model,
                truncate(raw, 120)
            ),
        );
    }

    /// 响应带回 `reasoning_content`：服务端其实就在思考模式，盘上的结论作废
    ///
    /// 比「等一个 400 来反证」更早、更省：思考档的响应一定有这个字段，拿到它就说明
    /// 网关懂思考。不修的话，这盘结论会让档位永远停在「摘字段」这一档——服务端照样
    /// 开着思考（慢了、贵了），我们却不再控制档位、超时也按 Off 算。
    fn heal_from_response(&self, data: &Value) {
        if self.thinking_supported() {
            return;
        }
        let thinking_now = data
            .pointer("/choices/0/message/reasoning_content")
            .and_then(Value::as_str)
            .map(|text| !text.trim().is_empty())
            .unwrap_or(false);
        if thinking_now {
            self.restore_thinking("响应里带 reasoning_content，服务端确实在思考模式");
        }
    }

    /// 单轮补全：content 可以是字符串或多模态数组
    ///
    /// 客观题由队列自己拼好 content（题面 + 题面图片）后走这里，
    /// 与改造前的请求体逐字节一致。
    pub async fn complete(&self, content: Value) -> Result<String> {
        self.complete_with(content, self.thinking_level()).await
    }

    /// 指定档位的单轮补全
    ///
    /// 上层会按题目形状下调档位（见 `agent::thinking_for_question`）：
    /// 代码符号密集的简单题开 high 只会把推理拉长，答案不变。
    pub async fn complete_with(&self, content: Value, level: ThinkingLevel) -> Result<String> {
        if self.is_responses() {
            return self.complete_with_responses(content, level).await;
        }
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": system_prompt()},
                {"role": "user", "content": content},
            ],
            "temperature": 0,
            "stream": false,
        });
        // 档位跟配置走（默认 High）。关闭时与改造前逐字节一致；
        // 联网关不认这两个字段时，post 会摘掉字段重发一次，这里不用兜。
        self.thinking_body(&mut body, level);
        self.note_thinking_used();
        let data = self.post(&mut body).await?;
        self.heal_from_response(&data);
        parse_answer(&data)
    }

    /// 短补全：给「审题 / 批量作答」这类只需要短输出的场景用
    ///
    /// `level` 由调用方按作用域给：审题必须 Off（预算太小），批量作答则跟随
    /// 用户在「客观题批量」里选的档位。
    pub async fn complete_short(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
        level: ThinkingLevel,
    ) -> Result<String> {
        if self.is_responses() {
            return self
                .complete_short_responses(system, user, max_tokens, level)
                .await;
        }
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "temperature": 0,
            "max_tokens": max_tokens,
            "stream": false,
        });
        // 档位按作用域给：审题固定 Off（48~64 token 预算，开了思考正文必空）；
        // 客观题批量可以由用户在「批量客观题」里单独开档。
        // 走 `thinking_body` 而不是 `apply_thinking`：网关不支持时连 disabled 都别发。
        self.thinking_body(&mut body, level);

        // 正文为空时放宽预算重发一次：上限不能低于调用方给的预算，
        // 否则批量开了思考后（预算已抬高）会被 1024 的旧上限卡住、直接判失败。
        let ceiling = max_tokens.max(SHORT_RETRY_MAX_TOKENS);
        let mut budget = max_tokens.max(1);
        loop {
            body["max_tokens"] = json!(budget);
            let data = self.post(&mut body).await?;
            self.heal_from_response(&data);
            if !message_content(&data).trim().is_empty() || budget >= ceiling {
                return parse_answer(&data);
            }
            let widened = budget.saturating_mul(8).min(ceiling);
            crate::diag::log(
                "ai",
                &format!("短补全 content 为空（max_tokens={budget}），放宽到 {widened} 重发一次"),
            );            budget = widened;
        }
    }

    /// 带工具的一轮对话
    ///
    /// 与 `chat` 的区别只在请求体：多了 `tools`（JSON Schema 列表），响应里可能带
    /// `tool_calls`。是否继续下一轮由调用方（agent）决定，这里不做循环。
    pub async fn chat_messages(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
    ) -> Result<ChatTurn> {
        self.chat_messages_with(messages, tools, self.thinking_level())
            .await
    }

    /// 指定档位的一轮对话
    ///
    /// 与 `chat_messages` 的差别只在思考档位：上层对「符号密集的简单题」会下调，
    /// 但同一题的后续轮次沿用同一个档位，不在循环里反复变。
    pub async fn chat_messages_with(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
    ) -> Result<ChatTurn> {
        if self.is_responses() {
            return self.chat_messages_responses(messages, tools, level).await;
        }
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0,
            "stream": false,
            // 工具参数里要放整篇 Word 正文：默认上限（4K）在长报告上必然截断，
            // 截断后 arguments 是半截 JSON，工具只能报「不是合法 JSON」。
            "max_tokens": 8192,
        });
        if let Some(tools) = tools {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        self.thinking_body(&mut body, level);
        let data = self.post(&mut body).await?;
        self.heal_from_response(&data);
        parse_turn(&data)
    }

    /// 带工具的一轮流式对话
    ///
    /// 与 [`Self::chat_messages_with`] 的请求体、工具参数完全一致，只有两处不同：
    /// `stream=true`，以及每收到一段正文就回调 `on_delta`（悬浮窗逐字展示）。
    /// 返回值仍是拼好的 [`ChatTurn`]，多轮循环与回填历史的逻辑不用改。
    pub async fn chat_messages_stream_with(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<ChatTurn> {
        if self.is_responses() {
            return self
                .chat_messages_stream_responses(messages, tools, level, on_delta)
                .await;
        }
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0,
            "stream": true,
            "max_tokens": 8192,
        });
        if let Some(tools) = tools {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        self.thinking_body(&mut body, level);

        let acc = self.stream_body(&mut body, on_delta).await?;
        finish_stream(acc)
    }

    /// 单轮流式补全：与 [`Self::complete_with`] 的请求体一致，只把 `stream` 打开
    ///
    /// 每段正文回调 `on_delta`（悬浮窗逐字展示），返回值仍是完整文本——
    /// 上层照旧做信封解析，与改造前的非流式调用等价。
    pub async fn complete_stream_with(
        &self,
        content: Value,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<String> {
        if self.is_responses() {
            return self
                .complete_stream_responses(content, level, on_delta)
                .await;
        }
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": system_prompt()},
                {"role": "user", "content": content},
            ],
            "temperature": 0,
            "stream": true,
        });
        self.thinking_body(&mut body, level);
        self.note_thinking_used();
        let acc = self.stream_body(&mut body, on_delta).await?;
        let text = acc.content.trim();
        if text.is_empty() {
            // 与非流式的 parse_answer 保持同一契约：正文为空就是失败，
            // 不能让上层把空串当答案写进答题框
            return Err(AppError::Api("DeepSeek 流式补全没有返回正文".into()));
        }
        Ok(text.to_string())
    }

    /// 短补全的流式版：给「批量客观题」用，边流边展示
    ///
    /// 与 [`Self::complete_short`] 同构：正文为空时按倍数放宽 `max_tokens` 重发，
    /// 只是每次重发都走流式，悬浮窗上看到的就是模型真正写出来的字。
    pub async fn complete_short_stream(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<String> {
        if self.is_responses() {
            return self
                .complete_short_stream_responses(system, user, max_tokens, level, on_delta)
                .await;
        }
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "temperature": 0,
            "max_tokens": max_tokens,
            "stream": true,
        });
        self.thinking_body(&mut body, level);

        let ceiling = max_tokens.max(SHORT_RETRY_MAX_TOKENS);
        let mut budget = max_tokens.max(1);
        loop {
            body["max_tokens"] = json!(budget);
            let acc = self.stream_body(&mut body, on_delta).await?;
            let text = acc.content.trim().to_string();
            if !text.is_empty() {
                return Ok(text);
            }
            if budget >= ceiling {
                return Err(AppError::Api("流式短补全没有返回正文".into()));
            }
            let widened = budget.saturating_mul(8).min(ceiling);
            crate::diag::log(
                "ai",
                &format!("短补全流式 content 为空（max_tokens={budget}），放宽到 {widened} 重发一次"),
            );
            budget = widened;
        }
    }

    async fn complete_with_responses(&self, content: Value, level: ThinkingLevel) -> Result<String> {
        let messages = vec![
            json!({"role": "system", "content": system_prompt()}),
            json!({"role": "user", "content": content}),
        ];
        let body =
            crate::ai_responses::build_body(&self.model, &messages, None, level, false, None)?;
        let data = self.post_responses(&body).await?;
        parse_answer_responses(&data)
    }

    async fn complete_short_responses(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
        level: ThinkingLevel,
    ) -> Result<String> {
        let messages = vec![
            json!({"role": "system", "content": system}),
            json!({"role": "user", "content": user}),
        ];
        let mut body = crate::ai_responses::build_body(
            &self.model,
            &messages,
            None,
            level,
            false,
            Some(max_tokens),
        )?;
        let ceiling = max_tokens.max(SHORT_RETRY_MAX_TOKENS);
        let mut budget = max_tokens.max(1);
        loop {
            body["max_output_tokens"] = json!(budget);
            let data = self.post_responses(&body).await?;
            let turn = crate::ai_responses::parse_response(&data)?;
            if !turn.content.trim().is_empty() || budget >= ceiling {
                return parse_answer_responses(&data);
            }
            let widened = budget.saturating_mul(8).min(ceiling);
            crate::diag::log(
                "ai",
                &format!(
                    "OpenAI Responses 短补全 content 为空（max_output_tokens={budget}），放宽到 {widened} 重发一次"
                ),
            );
            budget = widened;
        }
    }

    async fn chat_messages_responses(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
    ) -> Result<ChatTurn> {
        let body = crate::ai_responses::build_body(
            &self.model,
            messages,
            tools,
            level,
            false,
            Some(16384),
        )?;
        let data = self.post_responses(&body).await?;
        parse_responses_turn(&data)
    }

    async fn chat_messages_stream_responses(
        &self,
        messages: &[Value],
        tools: Option<&[Value]>,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<ChatTurn> {
        let body = crate::ai_responses::build_body(
            &self.model,
            messages,
            tools,
            level,
            true,
            Some(16384),
        )?;
        let stream = self
            .stream_responses_body(&body, &mut |kind, text| match kind {
                crate::ai_responses::DeltaKind::Content => on_delta(StreamKind::Content, text),
                crate::ai_responses::DeltaKind::Reasoning => {
                    on_delta(StreamKind::Reasoning, text)
                }
            })
            .await?;
        responses_turn_to_chat_turn(stream.into_turn()?)
    }

    async fn complete_stream_responses(
        &self,
        content: Value,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<String> {
        let messages = vec![
            json!({"role": "system", "content": system_prompt()}),
            json!({"role": "user", "content": content}),
        ];
        let body =
            crate::ai_responses::build_body(&self.model, &messages, None, level, true, None)?;
        let stream = self
            .stream_responses_body(&body, &mut |kind, text| match kind {
                crate::ai_responses::DeltaKind::Content => on_delta(StreamKind::Content, text),
                crate::ai_responses::DeltaKind::Reasoning => {
                    on_delta(StreamKind::Reasoning, text)
                }
            })
            .await?;
        let turn = stream.into_turn()?;
        let text = turn.content.trim();
        if text.is_empty() {
            return Err(AppError::Api("OpenAI Responses 流式补全没有返回正文".into()));
        }
        Ok(text.to_string())
    }

    async fn complete_short_stream_responses(
        &self,
        system: &str,
        user: &str,
        max_tokens: u32,
        level: ThinkingLevel,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<String> {
        let messages = vec![
            json!({"role": "system", "content": system}),
            json!({"role": "user", "content": user}),
        ];
        let mut body = crate::ai_responses::build_body(
            &self.model,
            &messages,
            None,
            level,
            true,
            Some(max_tokens),
        )?;
        let ceiling = max_tokens.max(SHORT_RETRY_MAX_TOKENS);
        let mut budget = max_tokens.max(1);
        loop {
            body["max_output_tokens"] = json!(budget);
            let stream = self
                .stream_responses_body(&body, &mut |kind, text| match kind {
                    crate::ai_responses::DeltaKind::Content => {
                        on_delta(StreamKind::Content, text)
                    }
                    crate::ai_responses::DeltaKind::Reasoning => {
                        on_delta(StreamKind::Reasoning, text)
                    }
                })
                .await?;
            let turn = stream.into_turn()?;
            let text = turn.content.trim().to_string();
            if !text.is_empty() {
                return Ok(text);
            }
            if budget >= ceiling {
                return Err(AppError::Api(
                    "OpenAI Responses 流式短补全没有返回正文".into(),
                ));
            }
            let widened = budget.saturating_mul(8).min(ceiling);
            crate::diag::log(
                "ai",
                &format!(
                    "OpenAI Responses 短补全流式 content 为空（max_output_tokens={budget}），放宽到 {widened} 重发一次"
                ),
            );
            budget = widened;
        }
    }

    async fn post_responses(&self, body: &Value) -> Result<Value> {
        let url = crate::ai_responses::endpoint(&self.base_url);
        let mut attempt = 0usize;
        loop {
            let (status, text) = match self
                .http
                .post(&url)
                .bearer_auth(&self.api_key)
                .json(body)
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.text().await {
                        Ok(text) => (status, text),
                        Err(e) if e.is_timeout() => return Err(timeout_error(&e)),
                        Err(e) if self.can_retry(attempt) => {
                            self.backoff(attempt, &format!("Responses 读取响应失败: {e}"))
                                .await;
                            attempt += 1;
                            continue;
                        }
                        Err(e) => {
                            return Err(AppError::Api(format!(
                                "读取 OpenAI Responses 响应失败: {e}"
                            )));
                        }
                    }
                }
                Err(e) => {
                    if e.is_timeout() {
                        return Err(timeout_error(&e));
                    }
                    if self.can_retry(attempt) && (e.is_connect() || e.is_request()) {
                        self.backoff(attempt, &format!("Responses 请求失败: {e}"))
                            .await;
                        attempt += 1;
                        continue;
                    }
                    return Err(AppError::Api(format!("OpenAI Responses 请求失败: {e}")));
                }
            };
            if status.is_success() {
                let data: Value = serde_json::from_str(&text).map_err(|e| {
                    AppError::Api(format!("OpenAI Responses 响应不是 JSON: {e}"))
                })?;
                if let Some(error) = data.get("error").filter(|v| !v.is_null()) {
                    return Err(AppError::Api(format!(
                        "OpenAI Responses 错误: {}",
                        truncate(&error.to_string(), 300)
                    )));
                }
                return Ok(data);
            }
            if self.can_retry(attempt)
                && (status.is_server_error() || status.as_u16() == 429)
            {
                self.backoff(
                    attempt,
                    &format!("OpenAI Responses HTTP {status} {}", truncate(&text, 120)),
                )
                .await;
                attempt += 1;
                continue;
            }
            return Err(AppError::Api(format!(
                "OpenAI Responses HTTP {status}: {}",
                truncate(&text, 300)
            )));
        }
    }

    async fn post_stream_responses(&self, body: &Value) -> Result<reqwest::Response> {
        let url = crate::ai_responses::endpoint(&self.base_url);
        let mut attempt = 0usize;
        loop {
            match self
                .http
                .post(&url)
                .bearer_auth(&self.api_key)
                .json(body)
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    }
                    let text = resp.text().await.unwrap_or_default();
                    if self.can_retry(attempt)
                        && (status.is_server_error() || status.as_u16() == 429)
                    {
                        self.backoff(
                            attempt,
                            &format!("OpenAI Responses HTTP {status} {}", truncate(&text, 120)),
                        )
                        .await;
                        attempt += 1;
                        continue;
                    }
                    return Err(AppError::Api(format!(
                        "OpenAI Responses HTTP {status}: {}",
                        truncate(&text, 300)
                    )));
                }
                Err(e) => {
                    if e.is_timeout() {
                        return Err(timeout_error(&e));
                    }
                    if self.can_retry(attempt) && (e.is_connect() || e.is_request()) {
                        self.backoff(attempt, &format!("Responses 请求失败: {e}"))
                            .await;
                        attempt += 1;
                        continue;
                    }
                    return Err(AppError::Api(format!("OpenAI Responses 请求失败: {e}")));
                }
            }
        }
    }

    async fn stream_responses_body(
        &self,
        body: &Value,
        on_delta: &mut (dyn FnMut(crate::ai_responses::DeltaKind, &str) + Send),
    ) -> Result<crate::ai_responses::ResponsesStream> {
        let mut response = self.post_stream_responses(body).await?;
        let mut stream = crate::ai_responses::ResponsesStream::default();
        let mut buffer: Vec<u8> = Vec::new();
        let mut done = false;
        while !done {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(e) if e.is_timeout() => return Err(timeout_error(&e)),
                Err(e) => {
                    return Err(AppError::Api(format!(
                        "读取 OpenAI Responses 流式响应失败: {e}"
                    )));
                }
            };
            buffer.extend_from_slice(&chunk);
            while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                let raw: Vec<u8> = buffer.drain(..=position).collect();
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    continue;
                }
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data == "[DONE]" {
                    done = true;
                    break;
                }
                stream.absorb(data, on_delta)?;
            }
        }
        let tail = String::from_utf8_lossy(&buffer).trim().to_string();
        if !tail.is_empty() {
            if let Some(data) = tail.strip_prefix("data:") {
                let data = data.trim();
                if !data.is_empty() && data != "[DONE]" {
                    stream.absorb(data, on_delta)?;
                }
            }
        }
        Ok(stream)
    }

    /// 读完整条 SSE 流并累积；正文分片实时回调
    ///
    /// 三个流式入口共用它：带工具的对话、单轮补全、短补全。
    async fn stream_body(
        &self,
        body: &mut Value,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<StreamAccum> {
        let mut response = self.post_stream(body).await?;
        let mut acc = StreamAccum::default();
        let mut buffer: Vec<u8> = Vec::new();
        let mut done = false;
        while !done {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(e) if e.is_timeout() => return Err(timeout_error(&e)),
                Err(e) => {
                    return Err(AppError::Api(format!("读取 DeepSeek 流式响应失败: {e}")));
                }
            };
            buffer.extend_from_slice(&chunk);
            while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                let raw: Vec<u8> = buffer.drain(..=position).collect();
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    continue;
                }
                // 网关的注释行（`: ping`）不是数据帧
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data == "[DONE]" {
                    done = true;
                    break;
                }
                self.absorb_stream_data(data, &mut acc, on_delta)?;
            }
        }
        // 最后一行可能没有换行符：不能把结尾的正文丢掉
        let tail = String::from_utf8_lossy(&buffer).trim().to_string();
        if let Some(data) = tail.strip_prefix("data:") {
            let data = data.trim();
            if !data.is_empty() && data != "[DONE]" {
                self.absorb_stream_data(data, &mut acc, on_delta)?;
            }
        }
        Ok(acc)
    }

    /// 吸收一个 SSE 数据帧
    fn absorb_stream_data(
        &self,
        data: &str,
        acc: &mut StreamAccum,
        on_delta: &mut (dyn FnMut(StreamKind, &str) + Send),
    ) -> Result<()> {
        let value: Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(e) => {
                // 个别网关会在流里夹非 JSON 的心跳帧；丢掉它比中断整题更合理
                crate::diag::log(
                    "ai",
                    &format!("流式帧不是 JSON，已忽略: {e} {}", truncate(data, 120)),
                );
                return Ok(());
            }
        };
        if let Some(error) = value.get("error") {
            return Err(AppError::Api(format!(
                "DeepSeek 流式错误: {}",
                truncate(&error.to_string(), 300)
            )));
        }
        let Some(choice) = value.pointer("/choices/0") else {
            return Ok(());
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            if !reason.is_empty() {
                acc.finish_reason = reason.to_string();
            }
        }
        let Some(delta) = choice.get("delta") else {
            return Ok(());
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                acc.content.push_str(text);
                on_delta(StreamKind::Content, text);
            }
        }
        if let Some(reasoning) = delta.get("reasoning_content").and_then(Value::as_str) {
            if !reasoning.is_empty() {
                acc.reasoning.push_str(reasoning);
                // 思考同样逐段送出去：这是模型「怎么想」的唯一可见证据
                on_delta(StreamKind::Reasoning, reasoning);
                // 响应里带思考原文 = 服务端其实就在思考模式，盘上的“不支持”结论作废
                if !self.thinking_supported() {
                    self.restore_thinking("流式响应里带 reasoning_content，服务端确实在思考模式");
                }
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let slot = if let Some(slot) = acc.calls.iter_mut().find(|slot| slot.index == index) {
                    slot
                } else {
                    acc.calls.push(StreamCall {
                        index,
                        ..StreamCall::default()
                    });
                    acc.calls.last_mut().expect("刚 push 过")
                };
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    if !id.is_empty() {
                        slot.id = id.to_string();
                    }
                }
                if let Some(function) = call.get("function") {
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        // 少数网关每帧都重复完整工具名，直接追加会拼成两个名字
                        if !name.is_empty() && !slot.name.ends_with(name) {
                            slot.name.push_str(name);
                        }
                    }
                    if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                        slot.arguments.push_str(arguments);
                    }
                }
            }
        }
        Ok(())
    }

    /// 统一的一次 POST：负责超时口径、重试与思考降级，返回解析后的响应 JSON
    ///
    /// 三条硬规则：
    /// 1. 超时只发一次。reqwest 的超时同时满足 `is_timeout()` 与 `is_request()`，
    ///    按旧条件会走进重试，思考档下 240s × 3 = 12 分钟，一道题就能把整卷拖死；
    /// 2. 400 且响应体点名思考字段 → 判定网关不认，摘字段后原地重发一次；
    /// 3. 降级只做一次，结论落盘，之后（含进程重启）不再重复试探。
    async fn post(&self, body: &mut Value) -> Result<Value> {
        let url = format!("{}/chat/completions", self.base_url);

        // 没被降级动过的原件：思考降级会就地改 `body`，但「反向自愈」必须用这份原文重发，
        // 因为被摘掉的 `reasoning_content` 只在这里还留着。
        let pristine = body.clone();
        let mut restored = false;
        let mut attempt = 0usize;
        // 降级分两步，顺序不能反：
        //   0 → 未降级；
        //   1 → 已把思考显式关成 disabled（字段保留），只为让这次请求过关；
        //   2 → 已把思考字段整个摘掉，说明网关连字段名都不认，结论落盘。
        // 先写 disabled 是因为服务端默认开启思考：直接删字段等于「继续开着想但不再
        // 校验历史」，反而会一直报「reasoning_content must be passed back」。
        let mut degrade_stage = 0u8;
        if !self.thinking_supported() {
            // 盘上记过「网关不认思考字段」：开门第一件事就是摘干净再发。
            // 若服务端反过来抱怨历史缺 reasoning_content，下面的自愈分支会纠正这条结论。
            Self::strip_thinking_fields(body);
            degrade_stage = 2;
        }
        loop {
            let (status, text) = match self
                .http
                .post(&url)
                .bearer_auth(&self.api_key)
                .json(&*body)
                .send()
                .await
            {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.text().await {
                        Ok(text) => (status, text),
                        // 状态码到了但响应体没读完：同属超时，不重试
                        Err(e) if e.is_timeout() => return Err(timeout_error(&e)),
                        Err(e) if self.can_retry(attempt) => {
                            self.backoff(attempt, &format!("读取响应失败: {e}")).await;
                            attempt += 1;
                            continue;
                        }
                        Err(e) => {
                            return Err(AppError::Api(format!("读取 DeepSeek 响应失败: {e}")));
                        }
                    }
                }
                Err(e) => {
                    // 超时必须先短路：此刻请求多半已经到达服务端并在推理，重发只是再等一轮
                    if e.is_timeout() {
                        return Err(timeout_error(&e));
                    }
                    // 只有建连/发送阶段的网络错误值得重试：请求可能根本没到服务端
                    if self.can_retry(attempt) && (e.is_connect() || e.is_request()) {
                        self.backoff(attempt, &format!("请求失败: {e}")).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(AppError::Api(format!("DeepSeek 请求失败: {e}")));
                }
            };

            if status.is_success() {
                return serde_json::from_str(&text)
                    .map_err(|e| AppError::Api(format!("DeepSeek 响应不是 JSON: {e}")));
            }

            match self.decide_failure(
                body,
                &pristine,
                &mut restored,
                &mut degrade_stage,
                &mut attempt,
                status,
                &text,
            ) {
                FailAction::Rewrite => continue,
                FailAction::Backoff(reason) => {
                    self.backoff(attempt, &reason).await;
                    attempt += 1;
                    continue;
                }
                FailAction::Fatal(error) => return Err(error),
            }
        }
    }

    /// 非 2xx / 连接失败后的处置结论
    ///
    /// `Rewrite` 表示请求体已经就地改好（思考降级、结论自愈），立刻重发且不计入重试；
    /// `Backoff` 是服务端可恢复错误（5xx / 429），退避后重发；`Fatal` 直接失败。
    fn decide_failure(
        &self,
        body: &mut Value,
        pristine: &Value,
        restored: &mut bool,
        degrade_stage: &mut u8,
        attempt: &mut usize,
        status: reqwest::StatusCode,
        text: &str,
    ) -> FailAction {
        // 反向自愈：盘上「网关不认思考字段」的结论可能本来就是错的——过去把
        // 「历史缺 reasoning_content」的 400 记成了「不支持」（见 m01755 那轮事故），
        // 而摘字段恰恰让服务端继续开着思考却不校验，于是同类请求永远 400。
        // 这个 400 本身就是反证：服务端在按 thinking 的规矩验历史。还原结论、
        // 用没动过的原件重发一次（历史里每条 assistant 的 reasoning_content 都还在）。
        if !*restored && !self.thinking_supported() && Self::is_reasoning_missing_error(status, text)
        {
            *restored = true;
            self.restore_thinking(text);
            *attempt = 0;
            *degrade_stage = 0;
            *body = pristine.clone();
            Self::apply_thinking(body, self.thinking_level());
            return FailAction::Rewrite;
        }

        // 网关不认思考字段：先关、再摘，最多两步。只有请求体里真的还带着字段时才做，
        // 否则会在「已经摘过」的请求上原地打转。
        let carries_thinking =
            body.get("thinking").is_some() || body.get("reasoning_effort").is_some();
        if *degrade_stage < 2 && carries_thinking && Self::is_thinking_unsupported_error(status, text)
        {
            // 换的是请求体，不是同一个请求，配额从头算
            *attempt = 0;
            // 已经是 disabled 还被拒 → 说明网关连字段名都不认，直接进第二步。
            // 这个判断也防了「disable 之后再 disable」原地打转。
            let already_disabled = body
                .pointer("/thinking/type")
                .and_then(Value::as_str)
                .map(|kind| kind == "disabled")
                .unwrap_or(false);
            if *degrade_stage == 0 && !already_disabled {
                *degrade_stage = 1;
                Self::disable_thinking_fields(body);
                crate::diag::log(
                    "ai",
                    &format!(
                        "thinking.fallback 400 点名思考字段，本次改为 disabled 重发（能力标记未动）base_url={} model={} 响应={}",
                        self.base_url,
                        self.model,
                        truncate(text, 120)
                    ),
                );
                return FailAction::Rewrite;
            }
            *degrade_stage = 2;
            self.mark_thinking_unsupported(text);
            Self::strip_thinking_fields(body);
            return FailAction::Rewrite;
        }

        // 500 是 DeepSeek 后端内部错误（响应体带 request_id），429 是限流：
        // 两者都是「过一会儿再问」能解决的，属于可重试
        if self.can_retry(*attempt) && (status.is_server_error() || status.as_u16() == 429) {
            return FailAction::Backoff(format!("HTTP {status} {}", truncate(text, 120)));
        }
        FailAction::Fatal(AppError::Api(format!(
            "DeepSeek HTTP {status}: {}",
            truncate(text, 300)
        )))
    }

    /// 与 [`Self::post`] 同一套失败处置，但成功时把响应原样交给调用方读流
    ///
    /// 只有「建连/发送失败」与「非 2xx」会重发；流一旦开始就不再重试，
    /// 否则会把已经吐给用户的半段正文再吐一遍。
    async fn post_stream(&self, body: &mut Value) -> Result<reqwest::Response> {
        let url = format!("{}/chat/completions", self.base_url);
        let pristine = body.clone();
        let mut restored = false;
        let mut attempt = 0usize;
        let mut degrade_stage = 0u8;
        if !self.thinking_supported() {
            Self::strip_thinking_fields(body);
            degrade_stage = 2;
        }
        loop {
            let response = match self
                .http
                .post(&url)
                .bearer_auth(&self.api_key)
                .json(&*body)
                .send()
                .await
            {
                Ok(response) => response,
                Err(e) => {
                    if e.is_timeout() {
                        return Err(timeout_error(&e));
                    }
                    if self.can_retry(attempt) && (e.is_connect() || e.is_request()) {
                        self.backoff(attempt, &format!("请求失败: {e}")).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(AppError::Api(format!("DeepSeek 请求失败: {e}")));
                }
            };
            let status = response.status();
            if status.is_success() {
                return Ok(response);
            }
            let text = match response.text().await {
                Ok(text) => text,
                Err(e) if e.is_timeout() => return Err(timeout_error(&e)),
                Err(e) => {
                    return Err(AppError::Api(format!("读取 DeepSeek 响应失败: {e}")));
                }
            };
            match self.decide_failure(
                body,
                &pristine,
                &mut restored,
                &mut degrade_stage,
                &mut attempt,
                status,
                &text,
            ) {
                FailAction::Rewrite => continue,
                FailAction::Backoff(reason) => {
                    self.backoff(attempt, &reason).await;
                    attempt += 1;
                    continue;
                }
                FailAction::Fatal(error) => return Err(error),
            }
        }
    }

    fn can_retry(&self, attempt: usize) -> bool {
        attempt + 1 < MAX_ATTEMPTS
    }

    async fn backoff(&self, attempt: usize, reason: &str) {
        let delay = RETRY_DELAY_MS[attempt.min(RETRY_DELAY_MS.len() - 1)];
        crate::diag::log(
            "answer",
            &format!("DeepSeek {reason}，{delay}ms 后第 {} 次重试", attempt + 1),
        );
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }

    /// 余额校验：保存 Key 前先确认它真的可用（余额为 0 也会返回 200，但会给出提示）
    pub async fn balance(&self) -> Result<String> {
        let url = format!("{}/user/balance", self.base_url);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|e| AppError::Api(format!("DeepSeek 余额接口请求失败: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| AppError::Api(format!("读取余额响应失败: {e}")))?;
        if !status.is_success() {
            return Err(AppError::Api(format!(
                "DeepSeek 余额接口 HTTP {status}: {}",
                truncate(&text, 300)
            )));
        }
        let data: Value = serde_json::from_str(&text)
            .map_err(|e| AppError::Api(format!("余额响应不是 JSON: {e}")))?;
        let available = data
            .get("is_available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let total = data
            .pointer("/balance_infos/0/total_balance")
            .and_then(Value::as_str)
            .unwrap_or("0");
        let currency = data
            .pointer("/balance_infos/0/currency")
            .and_then(Value::as_str)
            .unwrap_or("CNY");
        if available {
            Ok(format!("余额可用：{total} {currency}"))
        } else {
            Err(AppError::Api(format!(
                "DeepSeek 账户余额不可用（{total} {currency}），请充值后再接入"
            )))
        }
    }

    /// 构造 user content：纯文本题给字符串，含图片题给多模态数组
    pub async fn content_for(
        &self,
        chaoxing: &ChaoxingClient,
        question: &WorkQuestion,
        task_dir: &std::path::Path,
    ) -> Result<Value> {
        let mut prompt = question_prompt(question);
        // 附件按类型分流：文档拼进题面、图片交给多模态、数据文件只给路径
        let mut attachment_images: Vec<String> = Vec::new();
        let mut data_files: Vec<String> = Vec::new();
        if !question.attachments.is_empty() {
            // 文件形式下发的题目：题面只有文件名，真正的题目在附件里。
            // 读不到附件就整题失败，绝不能拿空题面去让模型编答案。
            let mut blocks = Vec::new();
            for attachment in &question.attachments {
                let extracted =
                    crate::api::doc::attachment_extract(chaoxing, attachment, task_dir).await?;
                if let Some(path) = &extracted.data_path {
                    let file_name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| extracted.name.clone());
                    data_files.push(file_name);
                    continue;
                }
                if !extracted.text.is_empty() {
                    blocks.push(format!(
                        "【题目附件：{}】\n{}",
                        extracted.name, extracted.text
                    ));
                }
                attachment_images.extend(extracted.images);
            }
            if !blocks.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&blocks.join("\n\n"));
            }
            if !data_files.is_empty() {
                // 数据文件不读进 prompt：几万行既塞不下也没意义，
                // 只交代文件名，结论按题面与常识作答，不编具体数值。
                prompt.push_str("\n\n【题目数据文件】");
                prompt.push_str(&data_files.join("、"));
                prompt.push_str("（已放在本次任务的工作目录；无法逐行查看，不要编造其中的具体数值）");
            }
        }
        let has_option_images = question.options.iter().any(|o| !o.images.is_empty());
        if question.images.is_empty() && !has_option_images && attachment_images.is_empty() {
            return Ok(Value::String(prompt));
        }

        let mut parts: Vec<Value> = vec![json!({"type":"text","text":prompt})];
        let mut budget = IMAGE_BUDGET;
        if !question.images.is_empty() {
            parts.push(json!({"type":"text","text":"题干图："}));
            for url in &question.images {
                if budget == 0 {
                    break;
                }
                parts.push(image_part(self.data_url(chaoxing, url).await?));
                budget -= 1;
            }
        }
        if !attachment_images.is_empty() {
            // docx 里内嵌的公式、表格截图：正文抽取拿不到这些内容，必须当图看
            parts.push(json!({"type":"text","text":"题目附件中的图片："}));
            for url in attachment_images {
                if budget == 0 {
                    break;
                }
                parts.push(image_part(url));
                budget -= 1;
            }
        }
        for option in &question.options {
            if option.images.is_empty() || budget == 0 {
                continue;
            }
            // 分隔文案只留「选项 + 字母」：多模态请求里每个字都要计费，
            // 完整句子对模型理解没有额外信息量
            parts.push(json!({"type":"text","text":format!("选项{}图：", option.label)}));
            for url in &option.images {
                if budget == 0 {
                    break;
                }
                parts.push(image_part(self.data_url(chaoxing, url).await?));
                budget -= 1;
            }
        }
        if budget == 0 {
            parts.push(json!({"type":"text","text":"（图片较多，其余图片已省略）"}));
        }
        Ok(Value::Array(parts))
    }

    /// 下载题面图片 → 缩放 → JPEG → base64 data URL
    async fn data_url(&self, chaoxing: &ChaoxingClient, url: &str) -> Result<String> {
        if url.starts_with("data:image/") {
            return Ok(url.to_string());
        }
        let bytes = chaoxing.get_bytes(url, IMAGE_REFERER).await?;
        let image = image::load_from_memory(&bytes)
            .map_err(|e| AppError::Api(format!("题面图片解码失败（{url}）: {e}")))?;
        let thumbnail = image.thumbnail(IMAGE_MAX_SIDE, IMAGE_MAX_SIDE).to_rgb8();
        let mut jpeg = Vec::new();
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, IMAGE_QUALITY);
        encoder
            .encode_image(&thumbnail)
            .map_err(|e| AppError::Api(format!("题面图片转码失败（{url}）: {e}")))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(jpeg);
        Ok(format!("data:image/jpeg;base64,{encoded}"))
    }
}

fn image_part(url: String) -> Value {
    json!({"type": "image_url", "image_url": {"url": url}})
}

/// 取响应里的正文原文（不 trim、不抢救）
///
/// 给「先判断要不要重发」这类决策用：只想问一句「正文是不是空的」，
/// 不想触发 `parse_answer` 的抢救与报错。
fn message_content(data: &Value) -> &str {
    data.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// 解析 200 响应体：取 `choices[0].message.content`，为空时从推理文本抢救
///
/// 打开思考档后多了一种失败形态：模型把预算全用在推理上，`content` 为空、
/// 只剩 `reasoning_content`。这时直接判失败等于把「其实想到了」丢掉，所以补一层
/// 抢救——**只对 content 为空生效**，非空时与改造前逐字节一致。
fn parse_answer_responses(data: &Value) -> Result<String> {
    let turn = crate::ai_responses::parse_response(data)?;
    if !turn.content.is_empty() {
        return Ok(turn.content);
    }
    let reasoning = turn.reasoning.trim();
    if !reasoning.is_empty() {
        if let Some(text) = rescue_from_reasoning(reasoning) {
            crate::diag::log("ai", "OpenAI Responses 正文为空，已从 reasoning 中救援答案");
            return Ok(text);
        }
    }
    Err(AppError::Api(format!(
        "OpenAI Responses 响应没有正文与可用推理内容: {}",
        truncate(&data.to_string(), 300)
    )))
}

fn parse_responses_turn(data: &Value) -> Result<ChatTurn> {
    let turn = crate::ai_responses::parse_response(data)?;
    responses_turn_to_chat_turn(turn)
}

fn responses_turn_to_chat_turn(turn: crate::ai_responses::Turn) -> Result<ChatTurn> {
    let truncated = turn.truncated;
    if turn.content.is_empty() && turn.tool_calls.is_empty() && !truncated {
        return Err(AppError::Api(
            "OpenAI Responses 既没有返回正文也没有请求工具".into(),
        ));
    }
    Ok(ChatTurn {
        content: turn.content,
        tool_calls: turn
            .tool_calls
            .into_iter()
            .map(|call| ToolCall {
                id: call.id,
                name: call.name,
                arguments: call.arguments,
            })
            .collect(),
        raw_message: turn.raw_message,
        truncated,
    })
}

fn parse_answer(data: &Value) -> Result<String> {
    let message = data.pointer("/choices/0/message");
    let content = message
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AppError::Api(format!(
                "DeepSeek 响应缺少 choices[0].message.content: {}",
                truncate(&Value::to_string(data), 300)
            ))
        })?
        .trim();
    if !content.is_empty() {
        return Ok(content.to_string());
    }

    // 键在、值为空：只有这种响应才值得去看推理文本
    let reasoning = message
        .and_then(|m| {
            m.get("reasoning_content")
                .or_else(|| m.get("reasoning"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .trim();
    if reasoning.is_empty() {
        return Err(AppError::Api(format!(
            "DeepSeek 响应的 content 与 reasoning 均为空: {}",
            truncate(&Value::to_string(data), 300)
        )));
    }
    let rescued = rescue_from_reasoning(reasoning).ok_or_else(|| {
        AppError::Api(format!(
            "DeepSeek content 为空，且无法从 reasoning 抢救出答案: {}",
            truncate(reasoning, 300)
        ))
    })?;
    crate::diag::log(
        "answer",
        &format!(
            "low_confidence 客观题 content 为空，已从 reasoning 抢救（kind=complete，rescued={}）",
            truncate(&rescued, 60)
        ),
    );
    Ok(rescued)
}

/// 从推理文本里抢救答案：三级降级，越往后越不可信
///
/// 1. `<answer>…</answer>` 信封——模型被要求过这个格式，命中即最可信；
/// 2. 行尾「答案 / 选 / 答：X」标记——只在最后几行找，避免把中间推理当答案；
/// 3. 全文最后一个大写字母串——仅当整段推理大写字母不超过 3 个，否则 `AB`、
///    `AES`、`CPU` 这类正常词会被当成选项。
fn rescue_from_reasoning(text: &str) -> Option<String> {
    if let Some(inner) = rescue_envelope(text) {
        let inner = inner.trim();
        if !inner.is_empty() {
            return Some(inner.to_string());
        }
    }
    if let Some(marked) = rescue_marker(text) {
        return Some(marked);
    }
    rescue_letters(text)
}

/// 取最后一个 `<answer>…</answer>` 的正文
///
/// 语义与 `api::work::extract_envelope` 对齐（取最后一个闭合对；重复开标签归到
/// 最内层 `<answer><answer>C</answer>`；允许标签带属性与空白），但**故意不调它**：
/// 那边是答案清洗链的写区，跨模块调用会把两边的清洗规则绑死，这里只需要
/// 「信封里写了什么」这一点信息。
fn rescue_envelope(text: &str) -> Option<&str> {
    // 只降 ASCII，汉字原样保留，所以这里的字节下标可以直接切原文
    let lower = text.to_ascii_lowercase();
    match lower.rfind("</answer") {
        Some(close) => {
            let open = lower[..close].rfind("<answer")?;
            let gt = lower[open..close].find('>')?;
            Some(&text[open + gt + 1..close])
        }
        // 没有闭合对：模型被长度上限截断时，开标签之后的尾巴就是它写下的全部
        None => {
            let open = lower.rfind("<answer")?;
            let gt = lower[open..].find('>')?;
            let tail = text[open + gt + 1..].trim();
            if tail.is_empty() { None } else { Some(tail) }
        }
    }
}

/// 行尾标记：「答案：X」「选：X」「答：X」
fn rescue_marker(text: &str) -> Option<String> {
    const MARKERS: [&str; 6] = ["答案：", "答案:", "选：", "选:", "答：", "答:"];
    const TRAILING: [char; 10] = ['。', '．', '.', '，', ',', '；', ';', '、', '）', ')'];
    for line in text.lines().rev() {
        for marker in MARKERS {
            let Some(at) = line.rfind(marker) else {
                continue;
            };
            let cleaned = line[at + marker.len()..]
                .trim()
                .trim_end_matches(TRAILING)
                .trim();
            // 太长的不是答案而是复述；带 `<` 说明是半截标签
            if !cleaned.is_empty() && cleaned.chars().count() <= 40 && !cleaned.contains('<') {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

/// 全文最后一个连续大写字母串
fn rescue_letters(text: &str) -> Option<String> {
    if text.chars().filter(|c| c.is_ascii_uppercase()).count() > 3 {
        return None;
    }
    let mut best: Option<String> = None;
    let mut run = String::new();
    for ch in text.chars() {
        if ch.is_ascii_uppercase() {
            run.push(ch);
        } else if !run.is_empty() {
            best = Some(std::mem::take(&mut run));
        }
    }
    if !run.is_empty() {
        best = Some(run);
    }
    best
}

/// 档位 → 单次 HTTP 超时（秒）
///
/// 只有 Off 档能用 90s：思考档下模型先推理再输出，High 档带图的题实测 40~90s，
/// 用 90s 卡它等于把「慢」判成「错」。
fn timeout_secs(level: ThinkingLevel) -> u64 {
    match level {
        ThinkingLevel::Off => TIMEOUT_OFF_SECS,
        ThinkingLevel::Low => TIMEOUT_LOW_SECS,
        ThinkingLevel::Medium | ThinkingLevel::High => TIMEOUT_THINK_SECS,
    }
}

/// 超时的统一出口：标成 `Transient(Timeout)`，让上层（队列/diag）能认出
/// 「这道题是慢，不是错」，同时保证 `post` 内部不会再重试它。
fn timeout_error(e: &reqwest::Error) -> AppError {
    AppError::Transient(
        TransientKind::Timeout,
        format!("DeepSeek 请求超时（已放弃重试，避免超时叠加）: {e}"),
    )
}

/// 解析 200 响应体：保留整条 assistant 消息，并抽出 tool_calls
fn parse_turn(data: &Value) -> Result<ChatTurn> {
    let message = data.pointer("/choices/0/message").cloned().ok_or_else(|| {
        AppError::Api(format!(
            "DeepSeek 响应缺少 choices[0].message: {}",
            truncate(&Value::to_string(data), 300)
        ))
    })?;
    // `reasoning_content` 必须原样留着回填下一轮。
    //
    // 早前这里 remove 掉它是为了省 256KB 上下文预算，但服务端的思考模式**强制要求**
    // 把上一轮的 reasoning_content 回传，否则下一轮直接 400：
    //   "The `reasoning_content` in the thinking mode must be passed back to the API."
    // 表现为工具循环跑到第 N 轮整份作业失败（2026-11-17 真机事故）。上下文预算
    // 由 context 内核在 prepare 阶段统一投影/截断，这里不再二次裁剪。
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let Some(function) = call.get("function") else {
                continue;
            };
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            tool_calls.push(ToolCall {
                id: call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                name,
                // arguments 是「JSON 文本」而不是 JSON 对象，模型可能给空串
                arguments: function
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string(),
            });
        }
    }

    // 判断是否被长度上限截断要早于「空响应」判定：思考模式里推理也计入
    // max_tokens，复杂任务会把预算全花在 reasoning_content 上，正文和工具调用
    // 都是空的、只有 finish_reason=length。那是「可以重试的截断」，不是坏响应，
    // 交给 agent 决定少想一点再发一次。
    let finish_reason = data
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let truncated = finish_reason == "length";

    if content.is_empty() && tool_calls.is_empty() {
        if truncated {
            return Ok(ChatTurn {
                content,
                tool_calls,
                raw_message: message,
                truncated: true,
            });
        }
        // 把 finish_reason 与原始 message 带出来：只报「没给答案」无法区分
        // 服务端只回了 reasoning_content 还是响应体异常，排查时拿不到依据。
        return Err(AppError::Api(format!(
            "DeepSeek 既没给答案也没请求工具（finish_reason={}）: {}",
            if finish_reason.is_empty() {
                "<缺失>"
            } else {
                finish_reason
            },
            truncate(&message.to_string(), 300)
        )));
    }

    Ok(ChatTurn {
        content,
        tool_calls,
        raw_message: message,
        truncated,
    })
}

/// 把流式累积结果拼成与非流式同构的 `ChatTurn`
///
/// `raw_message` 的结构必须和 `parse_turn` 一致：多轮循环会把它原样放回历史，
/// 少了 `reasoning_content` 或 `tool_calls` 结构，下一轮服务端会直接 400。
fn finish_stream(acc: StreamAccum) -> Result<ChatTurn> {
    let StreamAccum {
        content: raw_content,
        reasoning,
        finish_reason,
        mut calls,
    } = acc;
    calls.sort_by_key(|call| call.index);
    let content = raw_content.trim().to_string();
    let tool_calls: Vec<ToolCall> = calls
        .into_iter()
        .filter(|call| !call.name.is_empty())
        .map(|call| ToolCall {
            id: call.id,
            name: call.name,
            arguments: if call.arguments.trim().is_empty() {
                "{}".to_string()
            } else {
                call.arguments
            },
        })
        .collect();

    let mut message = json!({"role": "assistant", "content": raw_content});
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !tool_calls.is_empty() {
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
        message["tool_calls"] = json!(raw_calls);
    }

    let truncated = finish_reason == "length";
    if content.is_empty() && tool_calls.is_empty() {
        if truncated {
            return Ok(ChatTurn {
                content,
                tool_calls,
                raw_message: message,
                truncated: true,
            });
        }
        return Err(AppError::Api(format!(
            "DeepSeek 流式响应既没给答案也没请求工具（finish_reason={}）",
            if finish_reason.is_empty() {
                "<缺失>"
            } else {
                finish_reason.as_str()
            }
        )));
    }
    Ok(ChatTurn {
        content,
        tool_calls,
        raw_message: message,
        truncated,
    })
}

fn truncate(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 关闭必须显式发 disabled；档位开启时才带 reasoning_effort
    #[test]
    fn thinking_fields_follow_level() {
        assert_eq!(ThinkingLevel::Off.api_fields(), ("disabled", None));
        assert_eq!(ThinkingLevel::Low.api_fields(), ("enabled", Some("low")));
        assert_eq!(
            ThinkingLevel::Medium.api_fields(),
            ("enabled", Some("medium"))
        );
        assert_eq!(ThinkingLevel::High.api_fields(), ("enabled", Some("high")));

        let mut off = json!({});
        DeepSeekSolver::apply_thinking(&mut off, ThinkingLevel::Off);
        assert_eq!(off["thinking"]["type"], "disabled");
        assert!(off.get("reasoning_effort").is_none(), "关闭时不该带强度");

        let mut high = json!({});
        DeepSeekSolver::apply_thinking(&mut high, ThinkingLevel::High);
        assert_eq!(high["thinking"]["type"], "enabled");
        assert_eq!(high["reasoning_effort"], "high");
    }

    #[test]
    fn thinking_level_parses_strictly() {
        assert_eq!(ThinkingLevel::parse("off").unwrap(), ThinkingLevel::Off);
        assert_eq!(ThinkingLevel::parse(" HIGH \n").unwrap(), ThinkingLevel::High);
        assert!(ThinkingLevel::parse("max").is_err());
    }

    /// 超时按档位联动：Off 90s / Low 120s / 思考档 240s（≥ 上层单题预算，见常量注释）
    #[test]
    fn timeout_secs_follows_level() {
        assert_eq!(timeout_secs(ThinkingLevel::Off), 90);
        assert_eq!(timeout_secs(ThinkingLevel::Low), 120);
        assert_eq!(timeout_secs(ThinkingLevel::Medium), 240);
        assert_eq!(timeout_secs(ThinkingLevel::High), 240);
    }

    /// 400 降级判定必须保守：泛词不能下结论，误判会把思考永久关掉
    #[test]
    fn thinking_reject_detection_is_conservative() {
        let bad = reqwest::StatusCode::BAD_REQUEST;
        assert!(DeepSeekSolver::is_thinking_unsupported_error(
            bad,
            r#"{"error":{"message":"unknown field: thinking"}}"#
        ));
        assert!(DeepSeekSolver::is_thinking_unsupported_error(
            bad,
            r#"{"error":{"message":"Invalid parameter: reasoning_effort"}}"#
        ));
        assert!(DeepSeekSolver::is_thinking_unsupported_error(
            bad,
            r#"{"error":{"type":"invalid_request_error","param":"thinking"}}"#
        ));
        // 这两条同样是 400，但与思考字段无关
        assert!(!DeepSeekSolver::is_thinking_unsupported_error(
            bad,
            r#"{"error":{"message":"invalid api key"}}"#
        ));
        assert!(!DeepSeekSolver::is_thinking_unsupported_error(
            bad,
            r#"{"error":{"message":"model unknown"}}"#
        ));
        // 非 400 一律不降级
        assert!(!DeepSeekSolver::is_thinking_unsupported_error(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":{"message":"thinking"}}"#
        ));
        // 「reasoning_content 必须回传」是本端多轮回填的缺陷，不是网关不认字段：
        // 判成不支持会落盘把思考永久关掉，还掩盖真 bug（2026-11-17 真机事故）
        assert!(!DeepSeekSolver::is_thinking_unsupported_error(
            bad,
            r#"{"error":{"message":"The `reasoning_content` in the thinking mode must be passed back to the API.","type":"invalid_request_error"}}"#
        ));
    }

    /// 「历史缺 reasoning_content」必须与「不认字段」分开判
    ///
    /// 前者的含义是**思考模式开着**，是「网关支持思考」的反证；把它判成不支持，
    /// 结论落盘后摘字段，服务端照样按 thinking 校验历史，第二轮必 400（真机事故）。
    #[test]
    fn reasoning_missing_error_is_recognized_as_thinking_on() {
        let bad = reqwest::StatusCode::BAD_REQUEST;
        let real = r#"{"error":{"message":"The `reasoning_content` in the thinking mode must be passed back to the API. (request_id: d088f5a6)","type":"invalid_request_error"}}"#;
        assert!(DeepSeekSolver::is_reasoning_missing_error(bad, real));
        assert!(
            !DeepSeekSolver::is_thinking_unsupported_error(bad, real),
            "同一句话不能同时被判成「网关不认字段」"
        );
        // 字段名不认：反方向
        assert!(!DeepSeekSolver::is_reasoning_missing_error(
            bad,
            r#"{"error":{"message":"unknown field: thinking"}}"#
        ));
        // 与思考无关的 400 两边都不算
        assert!(!DeepSeekSolver::is_reasoning_missing_error(
            bad,
            r#"{"error":{"message":"invalid api key"}}"#
        ));
        assert!(!DeepSeekSolver::is_reasoning_missing_error(
            reqwest::StatusCode::OK,
            real
        ));
    }

    /// assistant 消息里的 reasoning_content 必须留着回填下一轮
    ///
    /// 服务端思考模式强制要求回传，删掉它下一轮直接 400（真机事故的根因）。
    #[test]
    fn assistant_reasoning_content_is_kept_for_next_round() {
        let data = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": "逐项排除：A 不对，B 也不对。",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "web_search", "arguments": "{\"query\":\"青签\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        let turn = parse_turn(&data).unwrap();
        assert_eq!(
            turn.raw_message
                .get("reasoning_content")
                .and_then(Value::as_str),
            Some("逐项排除：A 不对，B 也不对。"),
            "assistant 消息回填时必须带 reasoning_content"
        );
        assert_eq!(turn.tool_calls.len(), 1);
    }

    /// 降级顺序：先写 disabled（字段保留），再整个摘字段
    ///
    /// 服务端默认开启思考，「删字段」不等于「关思考」——删完仍按思考模式校验历史，
    /// 于是继续报「must be passed back」。第一步必须是写 disabled。
    #[test]
    fn degrade_disables_thinking_before_stripping_fields() {
        let mut body = json!({
            "model": "deepseek-flash",
            "thinking": {"type": "enabled"},
            "reasoning_effort": "medium",
            "messages": [
                {"role": "user", "content": "题面"},
                {"role": "assistant", "content": "", "reasoning_content": "想一想"},
            ],
        });

        DeepSeekSolver::disable_thinking_fields(&mut body);
        assert_eq!(
            body.get("thinking").and_then(|v| v.get("type")).and_then(Value::as_str),
            Some("disabled"),
            "第一步必须显式关思考，而不是删字段（服务端默认开启）"
        );
        assert!(body.get("reasoning_effort").is_none(), "顺带摘掉 effort");
        assert!(
            body.pointer("/messages/1/reasoning_content").is_some(),
            "第一步不动历史消息"
        );

        DeepSeekSolver::strip_thinking_fields(&mut body);
        assert!(body.get("thinking").is_none(), "第二步才整个摘字段");
        assert!(
            body.pointer("/messages/1/reasoning_content").is_some(),
            "历史 reasoning_content 一个字都不许删：服务端默认开着思考，删了它第 2 轮必 400"
        );
    }

    fn ok_answer(text: &str) -> String {
        json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":"stop"}]})
            .to_string()
    }

    /// 思考档的典型坏响应：预算全花在 reasoning 上，content 是空串
    fn empty_answer(reasoning: &str) -> String {
        json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": reasoning
                },
                "finish_reason": "stop"
            }]
        })
        .to_string()
    }

    fn solver(base_url: &str, level: ThinkingLevel) -> DeepSeekSolver {
        let cfg = ResolvedModel {
            provider: "deepseek".into(),
            api_key: "sk-test-0123456789abcdef".to_string(),
            base_url: base_url.to_string(),
            model_id: "deepseek-flash".to_string(),
            caps: crate::ai_store::ModelCaps {
                text: true,
                ..Default::default()
            },
            context_window: 1_000_000,
        };
        DeepSeekSolver::new(
            &cfg,
            crate::ai_store::ThinkingScopes::from_legacy(level),
        )
        .unwrap()
    }

    /// 测试专用：换成毫秒级超时，免得真的等 240s
    fn solver_with_timeout(base_url: &str, level: ThinkingLevel, millis: u64) -> DeepSeekSolver {
        let mut solver = solver(base_url, level);
        solver.http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(millis))
            .build()
            .unwrap();
        solver
    }

    /// 档位必须真的写进 `complete` 的请求体（改造前这里写死 disabled）
    #[tokio::test]
    async fn complete_sends_configured_level() {
        let stub = stub::spawn(vec![(200, ok_answer("A"))]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        assert_eq!(solver.complete(json!("题干")).await.unwrap(), "A");

        let body: Value = serde_json::from_str(&stub.bodies()[0]).unwrap();
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["messages"][1]["content"], "题干");
    }

    /// 短补全的档位由调用方按作用域给：审题传 Off，批量可传 High
    #[tokio::test]
    async fn complete_short_follows_given_level() {
        let stub = stub::spawn(vec![(200, ok_answer("single")), (200, ok_answer("AB"))]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        assert_eq!(
            solver
                .complete_short("只输出一个词", "题目", 48, ThinkingLevel::Off)
                .await
                .unwrap(),
            "single"
        );

        let body: Value = serde_json::from_str(&stub.bodies()[0]).unwrap();
        assert_eq!(body["thinking"]["type"], "disabled");
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["max_tokens"], 48);

        // 批量作答允许按用户选择的档位开思考
        assert_eq!(
            solver
                .complete_short("批量作答", "题目", 128, ThinkingLevel::High)
                .await
                .unwrap(),
            "AB"
        );
        let body: Value = serde_json::from_str(&stub.bodies()[1]).unwrap();
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["reasoning_effort"], "high");
    }

    /// P5：content 为空时从 reasoning 抢救答案（思考档最常见的坏响应）
    #[tokio::test]
    async fn rescues_answer_from_reasoning_when_content_is_empty() {
        let stub = stub::spawn(vec![(
            200,
            empty_answer("逐项排除：A 不对，B 也不对。所以选 <answer>C</answer>"),
        )]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        assert_eq!(solver.complete(json!("题干")).await.unwrap(), "C");

        // 三级降级各自成立
        let envelope = empty_answer("先想 A 还是 B，最后 <answer>D</answer> 更稳");
        assert_eq!(
            parse_answer(&serde_json::from_str::<Value>(&envelope).unwrap()).unwrap(),
            "D"
        );
        let marked = empty_answer("比较三个选项的成立条件\n答案：AB。");
        assert_eq!(
            parse_answer(&serde_json::from_str::<Value>(&marked).unwrap()).unwrap(),
            "AB"
        );
        let letters = empty_answer("这段推理里只出现过 C 一个大写字母");
        assert_eq!(
            parse_answer(&serde_json::from_str::<Value>(&letters).unwrap()).unwrap(),
            "C"
        );
    }

    /// P5：两者都空仍然报错，别把空答案当成功交上去
    #[tokio::test]
    async fn empty_content_and_empty_reasoning_still_errors() {
        let stub = stub::spawn(vec![(200, empty_answer(""))]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        let err = solver.complete(json!("题干")).await.unwrap_err();
        match err {
            AppError::Api(msg) => assert!(
                msg.contains("均为空"),
                "应报 content 与 reasoning 均为空，实得: {msg}"
            ),
            other => panic!("应报 AppError::Api，实得 {other}"),
        }
        assert_eq!(stub.hits(), 1, "解析层失败不该触发 HTTP 重试");
    }

    /// 关不掉思考的网关：短补全正文为空 → 放宽预算重发一次，别让审题拖垮整份作业
    ///
    /// 2026-11-17 真机事故：`thinking: disabled` 被中转忽略，64 个 token 全花在推理上，
    /// content 空 → 审题 Err → 整份作业「完成=0/1」。
    #[tokio::test]
    async fn short_completion_widens_budget_when_content_is_empty() {
        let stub = stub::spawn(vec![
            (200, empty_answer("想想这题要不要交文件，再看题干……")),
            (200, ok_answer("text|无提交要求，直接作答|no")),
        ]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        let text = solver
            .complete_short("sys", "题干", 64, ThinkingLevel::Off)
            .await
            .unwrap();
        assert_eq!(text, "text|无提交要求，直接作答|no");

        assert_eq!(stub.hits(), 2, "只在正文为空时放宽一次");
        let bodies = stub.bodies();
        let first: Value = serde_json::from_str(&bodies[0]).unwrap();
        let second: Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(first["max_tokens"], 64, "首发用调用方给的预算");
        assert_eq!(second["max_tokens"], 512, "空正文时预算 ×8 放宽");
        assert_eq!(
            second["thinking"]["type"], "disabled",
            "放宽的同时仍然要求关思考"
        );
        assert_eq!(second["messages"][1]["content"], "题干", "题干不能变");
    }

    /// 400 点名思考字段 → 先把思考**显式关掉**重发，而不是直接删字段
    ///
    /// 服务端默认开启思考，删字段等于「继续开着想但不校验历史」，会一直 400
    /// （`must be passed back`）。第一步必须是写 disabled。
    #[tokio::test]
    async fn thinking_falls_back_to_disabled_before_stripping() {
        let stub = stub::spawn(vec![
            (
                400,
                r#"{"error":{"message":"unknown field: thinking"}}"#.to_string(),
            ),
            (200, ok_answer("B")),
        ]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        assert_eq!(solver.complete(json!("题干")).await.unwrap(), "B");

        assert_eq!(stub.hits(), 2, "第一步降级只多一次请求");
        let bodies = stub.bodies();
        let first: Value = serde_json::from_str(&bodies[0]).unwrap();
        assert_eq!(first["thinking"]["type"], "enabled", "首发应带档位");
        let second: Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(
            second["thinking"]["type"], "disabled",
            "降级第一步是关思考，不是删字段（删字段=服务端默认开启）"
        );
        assert!(second.get("reasoning_effort").is_none());
        // 重发只能改思考字段：题干与模型一个都不能丢
        assert_eq!(second["model"], "deepseek-flash");
        assert_eq!(second["messages"][1]["content"], "题干");
        assert!(
            solver.thinking_supported(),
            "disabled 被接受说明字段名是认的，能力标记不该被动过"
        );
    }

    /// 连 disabled 也被拒 → 这才说明网关不认字段，摘干净并落盘
    #[tokio::test]
    async fn thinking_fields_stripped_when_disabled_also_rejected() {
        let reject = (
            400,
            r#"{"error":{"message":"unknown field: thinking"}}"#.to_string(),
        );
        let stub = stub::spawn(vec![reject.clone(), reject, (200, ok_answer("C"))]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        assert_eq!(solver.complete(json!("题干")).await.unwrap(), "C");

        assert_eq!(stub.hits(), 3, "enabled → disabled → 摘字段，各一次");
        let bodies = stub.bodies();
        let third: Value = serde_json::from_str(&bodies[2]).unwrap();
        assert!(third.get("thinking").is_none(), "第二步才整个摘字段");
        assert!(!solver.thinking_supported(), "字段被拒才是真的不支持");
    }

    /// 响应里带回 reasoning_content → 盘上「网关不支持思考」的结论当场作废
    ///
    /// 比等一个 400 来反证更早：思考档的响应一定带这个字段。不修的话档位永远停在
    /// 「摘字段」那一档——服务端照样开着思考，我们却不再控制它。
    #[tokio::test]
    async fn reasoning_in_response_heals_thinking_support() {
        let stub = stub::spawn(vec![(
            200,
            json!({"choices":[{"message":{"role":"assistant","content":"A","reasoning_content":"想一下再说"},"finish_reason":"stop"}]})
                .to_string(),
        )]);
        let solver = solver(&stub.url, ThinkingLevel::Medium);
        solver
            .thinking_supported
            .store(false, std::sync::atomic::Ordering::Relaxed);

        assert_eq!(solver.complete(json!("题干")).await.unwrap(), "A");
        assert!(
            solver.thinking_supported(),
            "响应带 reasoning_content 就是「网关在思考」的铁证，结论要翻回来"
        );
        let body: Value = serde_json::from_str(&stub.bodies()[0]).unwrap();
        assert!(body.get("thinking").is_none(), "本次请求还是按旧结论摘了字段");
    }

    /// 盘上记着「网关不支持思考」也要能自己纠回来
    ///
    /// 复现 2026-11-17 真机：`ai_config.json` 里 `thinking_supported: false`（当初把
    /// 「历史缺 reasoning_content」的 400 误判成了「不认字段」并落盘），于是每个请求都
    /// 把历史的 `reasoning_content` 摘掉再发；服务端默认开着思考，第二轮必报
    /// `must be passed back`，重启也没用。自愈分支必须：还原结论 → 用原件重发 → 成功，
    /// 且重发那次请求里历史的 `reasoning_content` 还在。
    #[tokio::test]
    async fn reasoning_missing_error_restores_thinking_support() {
        let stub = stub::spawn(vec![
            (
                400,
                r#"{"error":{"message":"The `reasoning_content` in the thinking mode must be passed back to the API.","type":"invalid_request_error"}}"#.to_string(),
            ),
            (200, ok_answer("已改好")),
        ]);
        let solver = solver(&stub.url, ThinkingLevel::Medium);
        // 模拟落盘的错误结论
        solver
            .thinking_supported
            .store(false, std::sync::atomic::Ordering::Relaxed);

        let history = vec![
            json!({"role": "system", "content": "系统"}),
            json!({"role": "user", "content": "题干"}),
            json!({"role": "assistant", "content": "初稿", "reasoning_content": "先排除 B、C。"}),
            json!({"role": "system", "content": "复核上面的答案"}),
        ];
        let turn = solver.chat_messages(&history, None).await.unwrap();
        assert_eq!(turn.content, "已改好");
        assert_eq!(stub.hits(), 2, "自愈只多一次请求");
        assert!(solver.thinking_supported(), "结论必须翻回来");

        let bodies = stub.bodies();
        let first: Value = serde_json::from_str(&bodies[0]).unwrap();
        assert!(first.get("thinking").is_none(), "首发按「不支持」摘字段");
        assert_eq!(
            first
                .pointer("/messages/2/reasoning_content")
                .and_then(Value::as_str),
            Some("先排除 B、C。"),
            "摘思考字段时不许连历史 reasoning_content 一起摘——那正是永久 400 的来源"
        );
        let second: Value = serde_json::from_str(&bodies[1]).unwrap();
        assert_eq!(second["thinking"]["type"], "enabled", "自愈后重新带上档位");
        assert_eq!(
            second
                .pointer("/messages/2/reasoning_content")
                .and_then(Value::as_str),
            Some("先排除 B、C。"),
            "重发必须用原件，历史 reasoning_content 要完整交回去"
        );
        assert_eq!(second["messages"][1]["content"], "题干", "题干不能变");
    }

    /// 超时只发一次：旧实现里超时同时满足 is_request()，会 90s × 3
    #[tokio::test]
    async fn timeout_is_sent_once() {
        let stub = stub::spawn_stalling(std::time::Duration::from_secs(5));
        let solver = solver_with_timeout(&stub.url, ThinkingLevel::High, 300);

        let started = std::time::Instant::now();
        let err = solver.complete(json!("题干")).await.unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(stub.hits(), 1, "超时后不许重试");
        match err {
            AppError::Transient(TransientKind::Timeout, _) => {}
            other => panic!("超时应标成 Transient(Timeout)，实得 {other}"),
        }
    }

    /// 与思考无关的 400：不重试、不降级（Key 错了不能把思考开关关掉）
    #[tokio::test]
    async fn unrelated_400_keeps_thinking_on() {
        let stub = stub::spawn(vec![(
            400,
            r#"{"error":{"message":"invalid api key"}}"#.to_string(),
        )]);
        let solver = solver(&stub.url, ThinkingLevel::High);
        let err = solver.complete(json!("题干")).await.unwrap_err();
        assert_eq!(stub.hits(), 1, "4xx 不属于可重试");
        assert!(solver.thinking_supported(), "Key 错误不能当成网关不支持思考");
        match err {
            AppError::Api(msg) => assert!(msg.contains("400"), "错误信息应带状态码: {msg}"),
            other => panic!("应报 HTTP 错误，实得 {other}"),
        }
    }

    /// 真机接口冒烟：盘上记着「网关不支持思考」时，两轮对话必须能过
    ///
    /// 这就是 2026-11-17 的现场：`ai_config.json` 里 `thinking_supported: false`，
    /// 第 2 轮（检查回合）必报 `reasoning_content must be passed back`。用真 Key 打真接口跑，
    /// 默认 `#[ignore]`（联网 + 花钱），只在排查这类事故时手动跑：
    ///
    /// ```text
    /// cargo test --lib -- --ignored --nocapture --test-threads=1 live_two_rounds
    /// ```
    #[tokio::test]
    #[ignore]
    async fn live_two_rounds_with_poisoned_thinking_flag() {
        let data = std::path::Path::new(r"C:\Users\87832\AppData\Roaming\com.qingqian.app");
        let dir = crate::ai_store::newest_account_models(data, crate::models::AgentKind::Answer)
            .expect("桌面端还没有任何账号的模型配置");
        let cfg = crate::ai_store::AiStore::at(&dir).load().expect("读配置");
        assert!(!cfg.solver_worker.api_key.is_empty(), "盘上没配 Key，跳过前先确认");
        let solver = DeepSeekSolver::new(&cfg.solver_worker, cfg.thinking_scopes)
            .expect("构造 solver");
        println!(
            "base_url={} model={} thinking={:?} stored_supported={}",
            cfg.solver_worker.base_url,
            cfg.solver_worker.model_id,
            cfg.thinking_scopes.subjective,
            solver.thinking_supported()
        );

        let history = vec![
            json!({"role": "system", "content": "你是答题助手，回答要短。"}),
            json!({"role": "user", "content": "用一句话说明什么是动态规划。"}),
        ];
        let first = solver.chat_messages(&history, None).await.expect("第 1 轮");
        println!(
            "第 1 轮: content={} 字，raw 带 reasoning_content={}",
            first.content.chars().count(),
            first.raw_message.get("reasoning_content").is_some()
        );

        let mut second = history.clone();
        second.push(first.raw_message.clone());
        second.push(json!({
            "role": "system",
            "content": "复核上面的答案，需要改就直接输出改好后的正文。"
        }));
        let turn = solver
            .chat_messages(&second, None)
            .await
            .expect("第 2 轮（事故点）");
        println!(
            "第 2 轮: content={} 字，supported={}",
            turn.content.chars().count(),
            solver.thinking_supported()
        );
    }

    /// 本地替身 HTTP 服务：脚本化回应 + 记录请求体
    ///
    /// 用 `std::net` 一线程一连接：Cargo.toml 没有 dev-dependencies，
    /// tokio 也没开 `net`，引不进 wiremock 这类工具。
    mod stub {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::sync::{Arc, Mutex};
        use std::thread;
        use std::time::Duration;

        pub struct Stub {
            pub url: String,
            hits: Arc<Mutex<usize>>,
            bodies: Arc<Mutex<Vec<String>>>,
        }

        impl Stub {
            /// 收到的请求数（每个请求一条连接，`Connection: close`）
            pub fn hits(&self) -> usize {
                *self.hits.lock().unwrap()
            }

            /// 按顺序取每个请求的 body
            pub fn bodies(&self) -> Vec<String> {
                self.bodies.lock().unwrap().clone()
            }
        }

        /// `replies[i]` 回应第 i 个请求；用完后重复最后一条
        pub fn spawn(replies: Vec<(u16, String)>) -> Stub {
            spawn_with(replies, None)
        }

        /// 只收不回：把客户端拖到自己的超时
        pub fn spawn_stalling(hold: Duration) -> Stub {
            spawn_with(Vec::new(), Some(hold))
        }

        fn spawn_with(replies: Vec<(u16, String)>, hold: Option<Duration>) -> Stub {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let hits = Arc::new(Mutex::new(0usize));
            let bodies = Arc::new(Mutex::new(Vec::<String>::new()));
            let (hits_out, bodies_out) = (hits.clone(), bodies.clone());

            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let index = {
                        let mut guard = hits.lock().unwrap();
                        let i = *guard;
                        *guard += 1;
                        i
                    };
                    let replies = replies.clone();
                    let bodies = bodies.clone();
                    thread::spawn(move || {
                        let raw = read_request(&mut stream);
                        if let Some(pos) = raw.find("\r\n\r\n") {
                            bodies.lock().unwrap().push(raw[pos + 4..].to_string());
                        }
                        if let Some(hold) = hold {
                            // 一个字都不回，让 reqwest 自己超时
                            thread::sleep(hold);
                            return;
                        }
                        let (status, body) = replies
                            .get(index)
                            .or_else(|| replies.last())
                            .cloned()
                            .unwrap_or((500, String::new()));
                        let resp = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    });
                }
            });

            Stub {
                url: format!("http://{addr}"),
                hits: hits_out,
                bodies: bodies_out,
            }
        }

        /// 读到「头结束 + Content-Length 指定的 body」为止
        fn read_request(stream: &mut TcpStream) -> String {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(end) = find(&raw, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).to_ascii_lowercase();
                    let need = content_length(&head);
                    if raw.len() >= end + 4 + need {
                        break;
                    }
                }
            }
            String::from_utf8_lossy(&raw).to_string()
        }

        fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
            hay.windows(needle.len()).position(|w| w == needle)
        }

        fn content_length(head: &str) -> usize {
            head.lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0)
        }
    }
}
