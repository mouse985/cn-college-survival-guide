//! 模型能力自检：发真实的最小请求确认接口连通与模态能力。
//!
//! 探测结果带一次性凭证 `probe_id`（10 分钟内有效），添加入库 / 填入 Key 时必须
//! 携带该凭证，后端据此核对「确实刚测过且全部参数一致」，不信任前端传来的能力表。

use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::ai_store::{ModelCaps, ModelKind};
use crate::ai_wire::{rerank_request, rerank_results};
use crate::error::{AppError, Result};

#[derive(Serialize, Clone, Debug)]
pub struct ProbeCheck {
    pub cap: String,
    pub label: String,
    pub ok: bool,
    pub ms: u64,
    pub message: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct ProbeOutcome {
    pub probe_id: String,
    pub caps: ModelCaps,
    pub checks: Vec<ProbeCheck>,
    pub duration_ms: u64,
    /// 主能力是否通过（对话/嵌入/重排都看 text 位）
    pub ok: bool,
    pub summary: String,
}

#[derive(Clone, Debug)]
struct CachedProbe {
    kind: ModelKind,
    base_url: String,
    model_id: String,
    api_key: String,
    caps: ModelCaps,
    created: Instant,
}

static CACHE: OnceLock<Mutex<HashMap<String, CachedProbe>>> = OnceLock::new();
static SEQ: AtomicU64 = AtomicU64::new(1);
const PROBE_TTL: Duration = Duration::from_secs(600);

fn cache() -> &'static Mutex<HashMap<String, CachedProbe>> {
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_probe_id() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("probe-{ms}-{}", SEQ.fetch_add(1, Ordering::Relaxed))
}

fn normalize_base(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn remember(
    probe_id: &str,
    kind: ModelKind,
    base_url: &str,
    model_id: &str,
    api_key: &str,
    caps: ModelCaps,
) {
    let mut map = cache().lock().unwrap();
    map.retain(|_, v| v.created.elapsed() < PROBE_TTL);
    map.insert(
        probe_id.to_string(),
        CachedProbe {
            kind,
            base_url: normalize_base(base_url),
            model_id: model_id.trim().to_string(),
            api_key: api_key.trim().to_string(),
            caps,
            created: Instant::now(),
        },
    );
}

/// 校验前端带回的探测凭证：参数必须与服务端当时探测时完全一致
pub fn verify_token(
    probe_id: &str,
    kind: ModelKind,
    base_url: &str,
    model_id: &str,
    api_key: &str,
) -> Result<ModelCaps> {
    let id = probe_id.trim();
    if id.is_empty() {
        return Err(AppError::Api("缺少能力自检凭证，请先完成能力自检".into()));
    }
    let map = cache().lock().unwrap();
    let Some(item) = map.get(id) else {
        return Err(AppError::Api("能力自检已过期，请重新自检".into()));
    };
    if item.created.elapsed() > PROBE_TTL {
        return Err(AppError::Api("能力自检已过期，请重新自检".into()));
    }
    if item.kind != kind
        || item.base_url != normalize_base(base_url)
        || item.model_id != model_id.trim()
        || item.api_key != api_key.trim()
    {
        return Err(AppError::Api("自检参数与当前提交不一致，请重新自检".into()));
    }
    Ok(item.caps)
}

const PROBE_PNG_SIZE: u32 = 256;
const PROBE_VIDEO_MP4: &[u8] = include_bytes!("../assets/probe.mp4");

fn video_data_url() -> String {
    format!(
        "data:video/mp4;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(PROBE_VIDEO_MP4)
    )
}

fn set_token_limit(body: &mut Value, provider: &str, max: u32) {
    let key = if provider == "openai" {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    body[key] = json!(max);
}

fn png_data_url(rgb: [u8; 3]) -> Result<String> {
    let img = image::RgbImage::from_pixel(PROBE_PNG_SIZE, PROBE_PNG_SIZE, image::Rgb(rgb));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| AppError::Api(format!("生成自检图片失败: {e}")))?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(buf.get_ref())
    ))
}

fn wav_data_base64() -> String {
    let sample_rate: u32 = 16000;
    let samples: Vec<i16> = vec![0; 16000];
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(&out)
}

/// 百炼的 input_audio.data 要求 Base64 Data URL，OpenAI 兼容系（OpenAI / Gemini / 火山方舟）要求裸 Base64。
fn audio_payload(provider: &str, base64: String) -> String {
    if provider == "dashscope" {
        format!("data:;base64,{base64}")
    } else {
        base64
    }
}

fn excerpt(body: &Value) -> String {
    let raw = match body {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let flat: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(160).collect()
}

fn failure_message(status: u16, body: &Value) -> String {
    if let Some(msg) = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| body.pointer("/error").and_then(Value::as_str))
        .or_else(|| body.get("message").and_then(Value::as_str))
    {
        return format!("HTTP {status}：{}", msg.chars().take(160).collect::<String>());
    }
    format!("HTTP {status}：{}", excerpt(body))
}

async fn post_json(
    client: &reqwest::Client,
    url: &str,
    api_key: &str,
    body: Value,
) -> std::result::Result<(u16, Value), String> {
    let resp = client
        .post(url)
        .header("Authorization", format!("Bearer {}", api_key.trim()))
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("请求失败：{e}"))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.map_err(|e| format!("读取响应失败：{e}"))?;
    let parsed = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
}

fn llm_ok(status: u16, body: &Value) -> std::result::Result<(), String> {
    if !(200..300).contains(&status) {
        return Err(failure_message(status, body));
    }
    if body.pointer("/choices/0").is_some() {
        return Ok(());
    }
    if body.get("error").is_some() {
        return Err(failure_message(status, body));
    }
    Err(format!("响应缺少 choices：{}", excerpt(body)))
}

fn embedding_ok(status: u16, body: &Value) -> std::result::Result<(), String> {
    if !(200..300).contains(&status) {
        return Err(failure_message(status, body));
    }
    let Some(first) = body.pointer("/data/0") else {
        return Err(format!("响应缺少 data[0]：{}", excerpt(body)));
    };
    if first.get("embedding").is_some_and(|v| !v.is_null()) {
        return Ok(());
    }
    Err(format!("响应缺少向量结果：{}", excerpt(body)))
}

fn rerank_ok(status: u16, body: &Value) -> std::result::Result<(), String> {
    if !(200..300).contains(&status) {
        return Err(failure_message(status, body));
    }
    match rerank_results(body) {
        Some(items) if !items.is_empty() => Ok(()),
        _ => Err(format!("响应缺少排序结果：{}", excerpt(body))),
    }
}

fn skipped(cap: &str, label: &str, ms: u64, message: &str) -> ProbeCheck {
    ProbeCheck {
        cap: cap.to_string(),
        label: label.to_string(),
        ok: false,
        ms,
        message: message.to_string(),
    }
}

async fn check_llm(
    client: &reqwest::Client,
    provider: &str,
    base_url: &str,
    model_id: &str,
    api_key: &str,
    declared_video: bool,
) -> (ModelCaps, Vec<ProbeCheck>) {
    if provider == "openai" {
        return check_llm_responses(client, base_url, model_id, api_key, declared_video).await;
    }
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let mut caps = ModelCaps::default();
    let mut checks = Vec::new();

    let t0 = Instant::now();
    let mut text_body = json!({
        "model": model_id,
        "messages": [{ "role": "user", "content": "请回复「好的」" }]
    });
    set_token_limit(&mut text_body, provider, 16);
    let text_res = post_json(client, &url, api_key, text_body)
        .await
        .and_then(|(s, b)| llm_ok(s, &b).map_err(|e| e));
    let ms = t0.elapsed().as_millis() as u64;
    match text_res {
        Ok(()) => {
            caps.text = true;
            checks.push(ProbeCheck {
                cap: "text".into(),
                label: "文字".into(),
                ok: true,
                ms,
                message: "对话接口连通，文字能力通过".into(),
            });
        }
        Err(e) => {
            checks.push(ProbeCheck {
                cap: "text".into(),
                label: "文字".into(),
                ok: false,
                ms,
                message: e,
            });
            for (cap, label) in [("image", "图片"), ("audio", "语音"), ("video", "视频")] {
                checks.push(skipped(cap, label, 0, "文字探测未通过，已跳过"));
            }
            return (caps, checks);
        }
    }

    let image_url = match png_data_url([255, 0, 0]) {
        Ok(u) => u,
        Err(e) => {
            checks.push(skipped("image", "图片", 0, &e.to_string()));
            String::new()
        }
    };
    if !image_url.is_empty() {
        let t0 = Instant::now();
        let mut body = json!({
            "model": model_id,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "这张图片主要是什么颜色？只回答颜色。" },
                    { "type": "image_url", "image_url": { "url": image_url } }
                ]
            }]
        });
        set_token_limit(&mut body, provider, 16);
        let res = post_json(client, &url, api_key, body)
            .await
            .and_then(|(s, b)| llm_ok(s, &b));
        let ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(()) => {
                caps.image = true;
                checks.push(ProbeCheck {
                    cap: "image".into(),
                    label: "图片".into(),
                    ok: true,
                    ms,
                    message: "256×256 PNG 图片输入通过".into(),
                });
            }
            Err(e) => checks.push(ProbeCheck {
                cap: "image".into(),
                label: "图片".into(),
                ok: false,
                ms,
                message: e,
            }),
        }
    }

    let t0 = Instant::now();
    let mut audio_body = json!({
        "model": model_id,
        "messages": [{
            "role": "user",
            "content": [
                { "type": "text", "text": "这段语音说了什么？" },
                { "type": "input_audio", "input_audio": { "data": audio_payload(provider, wav_data_base64()), "format": "wav" } }
            ]
        }]
    });
    set_token_limit(&mut audio_body, provider, 16);
    let res = post_json(client, &url, api_key, audio_body)
        .await
        .and_then(|(s, b)| llm_ok(s, &b));
    let ms = t0.elapsed().as_millis() as u64;
    match res {
        Ok(()) => {
            caps.audio = true;
            checks.push(ProbeCheck {
                cap: "audio".into(),
                label: "语音".into(),
                ok: true,
                ms,
                message: "短 WAV（input_audio）输入通过".into(),
            });
        }
        Err(e) => checks.push(ProbeCheck {
            cap: "audio".into(),
            label: "语音".into(),
            ok: false,
            ms,
            message: e,
        }),
    }

    if declared_video {
        let t0 = Instant::now();
        let build_content = || -> Result<Value> {
            if provider == "dashscope" {
                let mut videos = Vec::with_capacity(4);
                for rgb in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]] {
                    videos.push(png_data_url(rgb)?);
                }
                Ok(json!([
                    { "type": "text", "text": "这是同一段视频的连续帧，请用一句话描述变化。" },
                    { "type": "video", "video": videos }
                ]))
            } else {
                Ok(json!([
                    { "type": "text", "text": "这段短视频的画面如何变化？" },
                    { "type": "video_url", "video_url": { "url": video_data_url() } }
                ]))
            }
        };
        let content = match build_content() {
            Ok(v) => v,
            Err(e) => {
                checks.push(skipped("video", "视频", 0, &e.to_string()));
                return (caps, checks);
            }
        };
        let mut body = json!({
            "model": model_id,
            "messages": [{ "role": "user", "content": content }]
        });
        set_token_limit(&mut body, provider, 24);
        let res = post_json(client, &url, api_key, body)
            .await
            .and_then(|(s, b)| llm_ok(s, &b));
        let ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(()) => {
                caps.video = true;
                checks.push(ProbeCheck {
                    cap: "video".into(),
                    label: "视频".into(),
                    ok: true,
                    ms,
                    message: if provider == "dashscope" {
                        "视频帧序列输入通过".into()
                    } else {
                        "MP4 视频输入通过".into()
                    },
                });
            }
            Err(e) => checks.push(ProbeCheck {
                cap: "video".into(),
                label: "视频".into(),
                ok: false,
                ms,
                message: e,
            }),
        }
    } else {
        checks.push(skipped("video", "视频", 0, "官方未声明视频能力，不探测"));
    }

    (caps, checks)
}

fn responses_ok(status: u16, body: &Value) -> std::result::Result<(), String> {
    if !(200..300).contains(&status) {
        return Err(failure_message(status, body));
    }
    if body.get("error").is_some_and(|v| !v.is_null()) {
        return Err(failure_message(status, body));
    }
    if body.get("status").and_then(Value::as_str) == Some("failed") {
        return Err(failure_message(status, body));
    }
    if body.get("output").and_then(Value::as_array).is_some()
        || body.get("output_text").is_some()
    {
        return Ok(());
    }
    Err(format!("响应缺少 output：{}", excerpt(body)))
}

fn responses_probe_body(model_id: &str, content: Value, max_output_tokens: u32) -> Value {
    json!({
        "model": model_id,
        "input": [{ "role": "user", "content": content }],
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "reasoning": { "effort": "low", "summary": "auto" },
        "max_output_tokens": max_output_tokens
    })
}

async fn probe_openai_video(
    client: &reqwest::Client,
    base_url: &str,
    model_id: &str,
    api_key: &str,
) -> std::result::Result<(), String> {
    let files_url = format!("{}/files", base_url.trim_end_matches('/'));
    let part = reqwest::multipart::Part::bytes(PROBE_VIDEO_MP4)
        .file_name("probe.mp4")
        .mime_str("video/mp4")
        .map_err(|e| format!("构造视频上传失败：{e}"))?;
    let form = reqwest::multipart::Form::new()
        .text("purpose", "user_data")
        .part("file", part);
    let resp = client
        .post(&files_url)
        .header("Authorization", format!("Bearer {}", api_key.trim()))
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("上传探测视频失败：{e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取视频上传响应失败：{e}"))?;
    let body = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
    if !(200..300).contains(&status) {
        return Err(format!("视频文件上传 {}", failure_message(status, &body)));
    }
    let file_id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("视频上传响应缺少 id：{}", excerpt(&body)))?
        .to_string();
    let body_req = json!({
        "model": model_id,
        "tools": [{ "type": "video_read", "execution": "server" }],
        "input": [{
            "role": "user",
            "content": [
                { "type": "input_video_reference", "execution": "server", "file_id": file_id },
                { "type": "input_text", "text": "这段短视频的画面如何变化？" }
            ]
        }],
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "reasoning": { "effort": "low", "summary": "auto" },
        "max_output_tokens": 256
    });
    let result = post_json(
        client,
        &format!("{}/responses", base_url.trim_end_matches('/')),
        api_key,
        body_req,
    )
    .await
    .and_then(|(s, b)| responses_ok(s, &b));
    let _ = client
        .delete(format!("{files_url}/{file_id}"))
        .header("Authorization", format!("Bearer {}", api_key.trim()))
        .send()
        .await;
    result
}

async fn check_llm_responses(
    client: &reqwest::Client,
    base_url: &str,
    model_id: &str,
    api_key: &str,
    declared_video: bool,
) -> (ModelCaps, Vec<ProbeCheck>) {
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/responses");
    let mut caps = ModelCaps::default();
    let mut checks = Vec::new();

    let t0 = Instant::now();
    let text_body = responses_probe_body(
        model_id,
        json!([{ "type": "input_text", "text": "请回复「好的」" }]),
        32,
    );
    let text_res = post_json(client, &url, api_key, text_body)
        .await
        .and_then(|(s, b)| responses_ok(s, &b));
    let ms = t0.elapsed().as_millis() as u64;
    match text_res {
        Ok(()) => {
            caps.text = true;
            checks.push(ProbeCheck {
                cap: "text".into(),
                label: "文字".into(),
                ok: true,
                ms,
                message: "Responses 接口连通，文字能力通过".into(),
            });
        }
        Err(e) => {
            checks.push(ProbeCheck {
                cap: "text".into(),
                label: "文字".into(),
                ok: false,
                ms,
                message: e,
            });
            for (cap, label) in [("image", "图片"), ("audio", "语音"), ("video", "视频")] {
                checks.push(skipped(cap, label, 0, "文字探测未通过，已跳过"));
            }
            return (caps, checks);
        }
    }

    let image_url = match png_data_url([255, 0, 0]) {
        Ok(u) => u,
        Err(e) => {
            checks.push(skipped("image", "图片", 0, &e.to_string()));
            String::new()
        }
    };
    if !image_url.is_empty() {
        let t0 = Instant::now();
        let body = responses_probe_body(
            model_id,
            json!([
                { "type": "input_text", "text": "这张图片主要是什么颜色？只回答颜色。" },
                { "type": "input_image", "image_url": image_url }
            ]),
            32,
        );
        let res = post_json(client, &url, api_key, body)
            .await
            .and_then(|(s, b)| responses_ok(s, &b));
        let ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(()) => {
                caps.image = true;
                checks.push(ProbeCheck {
                    cap: "image".into(),
                    label: "图片".into(),
                    ok: true,
                    ms,
                    message: "256×256 PNG 图片输入通过".into(),
                });
            }
            Err(e) => checks.push(skipped("image", "图片", ms, &e)),
        }
    }

    let t0 = Instant::now();
    let audio_body = responses_probe_body(
        model_id,
        json!([
            { "type": "input_text", "text": "这段语音说了什么？" },
            {
                "type": "input_audio",
                "audio_url": format!("data:audio/wav;base64,{}", wav_data_base64())
            }
        ]),
        32,
    );
    let res = post_json(client, &url, api_key, audio_body)
        .await
        .and_then(|(s, b)| responses_ok(s, &b));
    let ms = t0.elapsed().as_millis() as u64;
    match res {
        Ok(()) => {
            caps.audio = true;
            checks.push(ProbeCheck {
                cap: "audio".into(),
                label: "语音".into(),
                ok: true,
                ms,
                message: "1 秒 WAV 音频输入通过".into(),
            });
        }
        Err(e) => checks.push(skipped("audio", "语音", ms, &e)),
    }

    if declared_video {
        let t0 = Instant::now();
        let res = probe_openai_video(client, base, model_id, api_key).await;
        let ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(()) => {
                caps.video = true;
                checks.push(ProbeCheck {
                    cap: "video".into(),
                    label: "视频".into(),
                    ok: true,
                    ms,
                    message: "Responses video_read 视频输入通过".into(),
                });
            }
            Err(e) => checks.push(skipped("video", "视频", ms, &e)),
        }
    }

    (caps, checks)
}

async fn check_embedding(
    client: &reqwest::Client,
    base_url: &str,
    model_id: &str,
    api_key: &str,
) -> (ModelCaps, Vec<ProbeCheck>) {
    let url = format!("{}/embeddings", base_url.trim_end_matches('/'));
    let t0 = Instant::now();
    let body = json!({
        "model": model_id,
        "input": "青签模型能力自检"
    });
    let res = post_json(client, &url, api_key, body)
        .await
        .and_then(|(s, b)| embedding_ok(s, &b));
    let ms = t0.elapsed().as_millis() as u64;
    let mut caps = ModelCaps::default();
    let mut checks = Vec::new();
    match res {
        Ok(()) => {
            caps.text = true;
            checks.push(ProbeCheck {
                cap: "text".into(),
                label: "向量化".into(),
                ok: true,
                ms,
                message: "最小文本向量化请求通过".into(),
            });
        }
        Err(e) => checks.push(ProbeCheck {
            cap: "text".into(),
            label: "向量化".into(),
            ok: false,
            ms,
            message: e,
        }),
    }
    (caps, checks)
}

async fn check_rerank(
    client: &reqwest::Client,
    provider: &str,
    base_url: &str,
    model_id: &str,
    api_key: &str,
) -> (ModelCaps, Vec<ProbeCheck>) {
    let documents = vec![
        "人工智能是研究机器智能的学科".to_string(),
        "今天天气晴朗适合散步".to_string(),
    ];
    let (url, body) = rerank_request(provider, base_url, model_id, "人工智能", &documents, 1);
    let t0 = Instant::now();
    let res = post_json(client, &url, api_key, body)
        .await
        .and_then(|(s, b)| rerank_ok(s, &b));
    let ms = t0.elapsed().as_millis() as u64;
    let mut caps = ModelCaps::default();
    let mut checks = Vec::new();
    match res {
        Ok(()) => {
            caps.text = true;
            checks.push(ProbeCheck {
                cap: "text".into(),
                label: "重排".into(),
                ok: true,
                ms,
                message: "query + 文档相关性排序通过".into(),
            });
        }
        Err(e) => checks.push(ProbeCheck {
            cap: "text".into(),
            label: "重排".into(),
            ok: false,
            ms,
            message: e,
        }),
    }
    (caps, checks)
}

pub async fn probe(
    kind: ModelKind,
    provider: &str,
    base_url: &str,
    model_id: &str,
    api_key: &str,
    declared_video: bool,
) -> Result<ProbeOutcome> {
    let model_id = model_id.trim();
    let api_key = api_key.trim();
    if model_id.is_empty() {
        return Err(AppError::Api("模型 ID 不能为空".into()));
    }
    if api_key.is_empty() {
        return Err(AppError::Api("API Key 不能为空".into()));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|e| AppError::Api(format!("创建自检客户端失败: {e}")))?;
    let started = Instant::now();
    let (caps, checks) = match kind {
        ModelKind::Llm => check_llm(&client, provider, base_url, model_id, api_key, declared_video).await,
        ModelKind::Embedding => check_embedding(&client, base_url, model_id, api_key).await,
        ModelKind::Rerank => check_rerank(&client, provider, base_url, model_id, api_key).await,
    };
    let ok = caps.text;
    let summary = if ok {
        let passed: Vec<&str> = checks
            .iter()
            .filter(|c| c.ok)
            .map(|c| c.label.as_str())
            .collect();
        format!("能力自检通过：{}", passed.join(" / "))
    } else {
        let failed = checks
            .iter()
            .find(|c| !c.ok)
            .map(|c| c.message.clone())
            .unwrap_or_else(|| "能力自检失败".into());
        failed
    };
    let probe_id = next_probe_id();
    remember(&probe_id, kind, base_url, model_id, api_key, caps);
    Ok(ProbeOutcome {
        probe_id,
        caps,
        checks,
        duration_ms: started.elapsed().as_millis() as u64,
        ok,
        summary,
    })
}
