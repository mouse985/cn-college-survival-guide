//! 服务商预设：模型库「添加模型」与「默认模型」共用的一份静态数据。
//!
//! Base URL 由预设固定，前端不提供高级地址配置；密钥获取地址也是官方页面完整链接。

use crate::ai_store::ModelKind;
use serde::Serialize;

#[derive(Serialize, Clone, Debug)]
pub struct PresetModel {
    pub label: String,
    pub id: String,
    pub kind: ModelKind,
    pub image: bool,
    pub audio: bool,
    pub video: bool,
    pub context_window: usize,
    pub hint: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct PresetProvider {
    pub id: String,
    pub name: String,
    pub short: String,
    pub note: String,
    pub base_url: String,
    pub key_url: String,
    pub models: Vec<PresetModel>,
}

fn model(
    label: &str,
    id: &str,
    kind: ModelKind,
    image: bool,
    audio: bool,
    video: bool,
    hint: &str,
) -> PresetModel {
    PresetModel {
        label: label.to_string(),
        id: id.to_string(),
        kind,
        image,
        audio,
        video,
        context_window: preset_context_window(kind, id, hint),
        hint: hint.to_string(),
    }
}

fn parse_context_window(hint: &str) -> Option<usize> {
    let chars: Vec<char> = hint.chars().collect();
    for (index, ch) in chars.iter().enumerate() {
        if *ch != 'M' && *ch != 'K' {
            continue;
        }
        let mut start = index;
        while start > 0 && (chars[start - 1].is_ascii_digit() || chars[start - 1] == '.') {
            start -= 1;
        }
        if start == index {
            continue;
        }
        let number: String = chars[start..index].iter().collect();
        let Ok(value) = number.parse::<f64>() else {
            continue;
        };
        let scale = if *ch == 'M' { 1_000_000.0 } else { 1_000.0 };
        let tokens = (value * scale).round() as usize;
        if tokens >= 16_000 {
            return Some(tokens);
        }
    }
    None
}

fn preset_context_window(kind: ModelKind, id: &str, hint: &str) -> usize {
    if kind != ModelKind::Llm {
        return 0;
    }
    if let Some(tokens) = parse_context_window(hint) {
        return tokens;
    }
    let lower = id.to_ascii_lowercase();
    if lower.contains("grok-4") {
        500_000
    } else if lower.contains("hy3") {
        256_000
    } else if lower.contains("deepseek-v4")
        || lower.contains("gpt-6")
        || lower.contains("gemini")
        || lower.contains("qwen4-max")
        || lower.contains("qwen3.7-plus")
        || lower.contains("qwen3.8-flash")
        || lower.contains("qwen4-35b")
        || lower.contains("minimax-m")
        || lower.contains("glm-5.4")
        || lower.contains("glm-5.3")
        || lower.contains("kimi-k3")
    {
        1_000_000
    } else {
        128_000
    }
}

pub fn context_window(provider_id: &str, model_id: &str) -> Option<usize> {
    provider(provider_id)
        .and_then(|p| p.models.into_iter().find(|m| m.id == model_id))
        .map(|m| m.context_window)
        .filter(|window| *window > 0)
}

fn llm(label: &str, id: &str, image: bool, audio: bool, video: bool, hint: &str) -> PresetModel {
    model(label, id, ModelKind::Llm, image, audio, video, hint)
}

fn embedding(label: &str, id: &str, hint: &str) -> PresetModel {
    model(label, id, ModelKind::Embedding, false, false, false, hint)
}

fn rerank(label: &str, id: &str, hint: &str) -> PresetModel {
    model(label, id, ModelKind::Rerank, false, false, false, hint)
}

pub fn providers() -> Vec<PresetProvider> {
    vec![
        PresetProvider {
            id: "deepseek".into(),
            name: "DeepSeek".into(),
            short: "DS".into(),
            note: "V4.1-Flash / V4-Pro".into(),
            base_url: "https://api.deepseek.com".into(),
            key_url: "https://platform.deepseek.com/api_keys".into(),
            models: vec![
                llm("DeepSeek-V4.1-Flash", "deepseek-flash", true, false, false, "官方主推 · 1M 上下文"),
                llm("DeepSeek-V4-Pro", "deepseek-v4-pro", false, false, false, "旗舰推理 · 不支持视觉"),
            ],
        },
        PresetProvider {
            id: "openai".into(),
            name: "OpenAI".into(),
            short: "GPT".into(),
            note: "GPT-6.3 Astra · 四模态".into(),
            base_url: "https://api.openai.com/v1".into(),
            key_url: "https://platform.openai.com/api-keys".into(),
            models: vec![
                llm("GPT-6.3 Astra", "gpt-6.3-astra", true, true, true, "1.05M 上下文 · 2026-12-11 发布"),
                llm("GPT-6.2 Astra", "gpt-6.2-astra", true, false, false, "上一代视觉旗舰 · 1.05M 上下文"),
                embedding("text-embedding-3-large", "text-embedding-3-large", "嵌入 · 3072 维"),
                embedding("text-embedding-3-small", "text-embedding-3-small", "嵌入 · 1536 维 · 低成本"),
            ],
        },
        PresetProvider {
            id: "gemini".into(),
            name: "Google Gemini".into(),
            short: "G".into(),
            note: "Gemini 4 Carbon / 3.8 Flash".into(),
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            key_url: "https://aistudio.google.com/api-keys".into(),
            models: vec![
                llm("Gemini 4 Carbon", "gemini-4-carbon", true, true, false, "旗舰推理 · 1M · 长解码"),
                llm("Gemini 3.8 Flash", "gemini-3.8-flash", true, true, false, "新稳定 Flash · 1M 上下文"),
                llm("Gemini 3.6 Flash", "gemini-3.6-flash", true, true, false, "上一代 Flash · 稳定"),
                llm("Gemini 3.5 Flash-Lite", "gemini-3.5-flash-lite", true, true, false, "最快 / 最省"),
            ],
        },
        PresetProvider {
            id: "volc".into(),
            name: "火山引擎方舟".into(),
            short: "火".into(),
            note: "豆包 Seed 2.2 / Evolving".into(),
            base_url: "https://ark.cn-beijing.volces.com/api/v3".into(),
            key_url: "https://ark.volcengine.com/region:cn-beijing/apiKey".into(),
            models: vec![
                llm("Doubao-Seed-Evolving", "doubao-seed-evolving", true, true, true, "快速迭代 · 1M 上下文"),
                llm("Doubao-Seed-2.2-Turbo", "doubao-seed-2-2-turbo-261215", true, false, false, "新一代 Turbo · 1M"),
                llm("Doubao-Seed-2.1-Pro", "doubao-seed-2-1-pro-260915", true, false, false, "深度思考 · 1M"),
                llm("Doubao-Seed-2.1-Lite", "doubao-seed-2-1-lite-260915", true, false, false, "轻量低成本 · 1M"),
                llm("Doubao-Seed-2.1-Turbo", "doubao-seed-2-1-turbo-260628", true, false, false, "高吞吐 · 256K"),
            ],
        },
        PresetProvider {
            id: "moonshot".into(),
            name: "月之暗面 Kimi".into(),
            short: "K".into(),
            note: "Kimi K3.1 Pro / K3".into(),
            base_url: "https://api.moonshot.cn/v1".into(),
            key_url: "https://platform.kimi.com/console/api-keys".into(),
            models: vec![
                llm("Kimi-K3.1-Pro", "kimi-k3.1-pro", true, false, true, "旗舰 · 原生视觉/视频 · 1M"),
                llm("Kimi-K3.1-Pro 高速版", "kimi-k3.1-pro-highspeed", true, false, true, "2~3 倍速度 · 1M"),
                llm("Kimi-K3", "kimi-k3", true, false, true, "上一代旗舰 · 原生视觉/视频 · 1M"),
            ],
        },
        PresetProvider {
            id: "zhipu".into(),
            name: "智谱 BigModel".into(),
            short: "智".into(),
            note: "GLM-5.4 / GLM-5.3-Flash".into(),
            base_url: "https://open.bigmodel.cn/api/paas/v4".into(),
            key_url: "https://bigmodel.cn/usercenter/proj-mgmt/apikeys".into(),
            models: vec![
                llm("GLM-5.4", "glm-5.4", true, false, false, "新一代旗舰 · 视觉理解 · 1M"),
                llm("GLM-5.3-Flash", "glm-5.3-flash", true, false, false, "原生多模态 · 极低成本"),
                llm("GLM-5.3", "glm-5.3", false, false, false, "旗舰编程 · 1M"),
                llm("GLM-5V-Turbo", "glm-5v-turbo", true, false, false, "多模态 Coding 基座"),
                llm("GLM-4.7-Flash", "glm-4.7-flash", false, false, false, "免费高频"),
            ],
        },
        PresetProvider {
            id: "xai".into(),
            name: "xAI Grok".into(),
            short: "X".into(),
            note: "Grok 4.7".into(),
            base_url: "https://api.x.ai/v1".into(),
            key_url: "https://console.x.ai/team/default/api-keys".into(),
            models: vec![
                llm("Grok-4.7", "grok-4.7", true, false, false, "最新旗舰 · 500K · 可调推理强度"),
                llm("Grok-4.6", "grok-4.6", true, false, false, "上一代 · 500K"),
            ],
        },
        PresetProvider {
            id: "dashscope".into(),
            name: "阿里云百炼".into(),
            short: "Q".into(),
            note: "Qwen4-Max / Qwen3.8-Omni".into(),
            base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            key_url: "https://bailian.console.aliyun.com/?apiKey=1#/api-key".into(),
            models: vec![
                llm("Qwen4-Max", "qwen4-max", true, false, false, "效果优先 · 1M 上下文"),
                llm("Qwen3.7-Plus", "qwen3.7-plus", true, false, false, "均衡之选 · 1M"),
                llm("Qwen3.8-Flash", "qwen3.8-flash", true, false, false, "成本优先 · 1M"),
                llm("Qwen3.8-Omni-Flash", "qwen3.8-omni-flash", true, true, true, "全模态 · 轻量高速"),
                llm("Qwen4-35B-A3B", "qwen4-35b-a3b", true, false, false, "小尺寸 MoE · 1M"),
                embedding("text-embedding-v4", "text-embedding-v4", "嵌入 · 多语言 · 1024 维"),
                rerank("gte-rerank-v2", "gte-rerank-v2", "重排 · 精排 Top-K"),
            ],
        },
        PresetProvider {
            id: "siliconflow".into(),
            name: "硅基流动".into(),
            short: "硅".into(),
            note: "托管模型 · 含嵌入/重排".into(),
            base_url: "https://api.siliconflow.cn/v1".into(),
            key_url: "https://cloud.siliconflow.cn/account/ak".into(),
            models: vec![
                llm("DeepSeek-V4.1-Flash", "deepseek-ai/DeepSeek-V4.1-Flash", true, false, false, "托管版 V4.1-Flash"),
                llm("DeepSeek-V4-Pro", "deepseek-ai/DeepSeek-V4-Pro", false, false, false, "托管版 V4-Pro"),
                embedding("BAAI/bge-m3", "BAAI/bge-m3", "嵌入 · 多语言 · 1024 维"),
                rerank("BAAI/bge-reranker-v2-m3", "BAAI/bge-reranker-v2-m3", "重排 · 多语言精排"),
            ],
        },
        PresetProvider {
            id: "openrouter".into(),
            name: "OpenRouter".into(),
            short: "OR".into(),
            note: "多厂聚合网关".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            key_url: "https://openrouter.ai/keys".into(),
            models: vec![
                llm("GPT-6.3 Astra", "openai/gpt-6.3-astra", true, true, true, "聚合：OpenAI 四模态旗舰"),
                llm("Gemini 3.8 Flash", "google/gemini-3.8-flash", true, true, false, "聚合：Google"),
                llm("Grok-4.7", "x-ai/grok-4.7", true, false, false, "聚合：xAI"),
                llm("MiniMax-M4", "minimax/minimax-m4", true, false, false, "聚合：MiniMax"),
            ],
        },
        PresetProvider {
            id: "minimax".into(),
            name: "MiniMax".into(),
            short: "M".into(),
            note: "MiniMax-M4 / M3.1-Flash".into(),
            base_url: "https://api.minimax.cn/v1".into(),
            key_url: "https://platform.minimaxi.com/user-center/basic-information/interface-key".into(),
            models: vec![
                llm("MiniMax-M4", "MiniMax-M4", true, false, true, "最新旗舰 · 1M 上下文 · 256K 输出"),
                llm("MiniMax-M3.1-Flash", "MiniMax-M3.1-Flash", true, false, false, "1M · 图像输入 · 需 M Plan Key"),
                llm("MiniMax-M3", "MiniMax-M3", true, false, false, "上一代多模态编程 · 1M"),
                llm("MiniMax-M2.7-highspeed", "MiniMax-M2.7-highspeed", false, false, false, "高速 · 低延迟"),
            ],
        },
        PresetProvider {
            id: "tencent".into(),
            name: "腾讯云 TokenHub".into(),
            short: "T".into(),
            note: "混元 Hy4 / Hy4-Flash".into(),
            base_url: "https://tokenhub.tencentmaas.com/v1".into(),
            key_url: "https://console.cloud.tencent.com/tokenhub/apikey".into(),
            models: vec![
                llm("混元 Hy4", "hy4", true, false, false, "正式版 · 首次视觉理解 · 1M"),
                llm("混元 Hy4-Flash", "hy4-flash", false, false, false, "轻量日常主力 · 1M"),
                llm("混元 Hy4-Preview", "hy4-preview", false, false, false, "生产力预览 · 1M"),
                llm("混元 Hy3", "hy3", false, false, false, "上一代 · 256K"),
            ],
        },
    ]
}

pub fn provider(id: &str) -> Option<PresetProvider> {
    providers().into_iter().find(|p| p.id == id)
}

pub fn provider_name(id: &str) -> String {
    provider(id).map(|p| p.name).unwrap_or_else(|| id.to_string())
}

pub fn key_url(id: &str) -> String {
    provider(id).map(|p| p.key_url).unwrap_or_default()
}

/// 预设里该模型是否官方声明支持视频（自定义模型一律不声明）
pub fn declares_video(provider_id: &str, model_id: &str) -> bool {
    provider(provider_id)
        .and_then(|p| p.models.into_iter().find(|m| m.id == model_id))
        .map(|m| m.video)
        .unwrap_or(false)
}
