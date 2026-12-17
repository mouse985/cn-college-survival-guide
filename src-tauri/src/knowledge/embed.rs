use std::time::Duration;

use serde_json::json;

use crate::ai_store::ResolvedModel;
use crate::error::{AppError, Result};

pub const BATCH_SIZE: usize = 32;
const RETRIES: u32 = 3;
const TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Debug)]
pub struct RerankHit {
    pub index: usize,
    pub score: f64,
}

pub fn embedding_config() -> Result<ResolvedModel> {
    crate::research::config::ResearchStore::new().load_embedding()
}

pub fn ensure_embedding_config(cfg: &ResolvedModel) -> Result<()> {
    if cfg.api_key.trim().is_empty() {
        return Err(AppError::Config {
            agent: crate::error::AGENT_RESEARCH,
            message: "还没有配置嵌入模型 API key：知识库检索与建索引需要它（设置页 → 模型设置 → 嵌入模型）".into(),
        });
    }
    if cfg.base_url.trim().is_empty() || cfg.model_id.trim().is_empty() {
        return Err(AppError::Config {
            agent: crate::error::AGENT_RESEARCH,
            message: "嵌入模型配置不完整：缺少服务地址或模型名（设置页 → 模型设置 → 嵌入模型）".into(),
        });
    }
    Ok(())
}

async fn post_with_retry(
    http: &reqwest::Client,
    url: &str,
    key: &str,
    payload: &serde_json::Value,
    what: &str,
) -> Result<serde_json::Value> {
    let mut last = String::new();
    for attempt in 1..=RETRIES {
        let resp = http
            .post(url)
            .bearer_auth(key)
            .json(payload)
            .timeout(TIMEOUT)
            .send()
            .await;
        match resp {
            Ok(r) => {
                let status = r.status();
                let text = r.text().await.unwrap_or_default();
                if status.is_success() {
                    return serde_json::from_str(&text)
                        .map_err(|e| AppError::Api(format!("{what} 响应解析失败: {e}")));
                }
                last = format!("HTTP {status}: {}", text.chars().take(300).collect::<String>());
                if status.is_client_error() {
                    break;
                }
            }
            Err(e) => last = e.to_string(),
        }
        if attempt < RETRIES {
            tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
        }
    }
    Err(AppError::Http(format!("{what} 失败（{url}）：{last}")))
}

pub async fn embed_batch(
    http: &reqwest::Client,
    base_url: &str,
    key: &str,
    model: &str,
    texts: &[String],
) -> Result<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    if key.trim().is_empty() {
        return Err(AppError::Config {
            agent: crate::error::AGENT_RESEARCH,
            message: "还没有配置嵌入模型 API key：知识库检索与建索引需要它（设置页 → 模型设置 → 嵌入模型）".into(),
        });
    }
    let url = format!("{}/embeddings", base_url.trim_end_matches('/'));
    let data = post_with_retry(
        http,
        &url,
        key,
        &json!({ "model": model, "input": texts }),
        "嵌入 API",
    )
    .await?;
    let mut out: Vec<(usize, Vec<f32>)> = data["data"]
        .as_array()
        .ok_or_else(|| AppError::Api("嵌入 API 响应缺少 data 数组".into()))?
        .iter()
        .filter_map(|d| {
            let idx = d["index"].as_u64()? as usize;
            let emb = d["embedding"].as_array()?;
            Some((
                idx,
                emb.iter()
                    .filter_map(|v| v.as_f64())
                    .map(|v| v as f32)
                    .collect(),
            ))
        })
        .collect();
    out.sort_by_key(|(i, _)| *i);
    if out.len() != texts.len() {
        return Err(AppError::Api(format!(
            "嵌入 API 返回 {} 条，期望 {} 条",
            out.len(),
            texts.len()
        )));
    }
    Ok(out.into_iter().map(|(_, v)| v).collect())
}

pub async fn embed_texts(
    http: &reqwest::Client,
    cfg: &ResolvedModel,
    texts: &[String],
) -> Result<Vec<Vec<f32>>> {
    ensure_embedding_config(cfg)?;
    let mut vectors = Vec::with_capacity(texts.len());
    for batch in texts.chunks(BATCH_SIZE) {
        let mut part = embed_batch(
            http,
            &cfg.base_url,
            &cfg.api_key,
            &cfg.model_id,
            batch,
        )
        .await?;
        for vector in part.iter_mut() {
            normalize(vector);
        }
        vectors.extend(part);
    }
    Ok(vectors)
}

pub fn normalize(vector: &mut [f32]) {
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 1e-12 {
        for value in vector.iter_mut() {
            *value /= norm;
        }
    }
}

pub async fn rerank(
    http: &reqwest::Client,
    provider: &str,
    base_url: &str,
    key: &str,
    model: &str,
    query: &str,
    documents: &[String],
    top_n: usize,
) -> Result<Vec<RerankHit>> {
    if documents.is_empty() {
        return Ok(Vec::new());
    }
    if key.trim().is_empty() {
        return Err(AppError::Config {
            agent: crate::error::AGENT_RESEARCH,
            message: "还没有配置嵌入/重排 API key：全文检索精排需要它（设置页 → 模型设置）".into(),
        });
    }
    let (url, body) = crate::ai_wire::rerank_request(provider, base_url, model, query, documents, top_n);
    let data = post_with_retry(http, &url, key, &body, "重排 API").await?;
    let results = crate::ai_wire::rerank_results(&data)
        .ok_or_else(|| AppError::Api("重排 API 响应缺少 results 数组".into()))?;
    Ok(results
        .iter()
        .filter_map(|hit| {
            Some(RerankHit {
                index: hit["index"].as_u64()? as usize,
                score: hit["relevance_score"].as_f64()?,
            })
        })
        .collect())
}
