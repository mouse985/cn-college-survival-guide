//! 各服务商多模态/检索接口的协议差异集中在这里：
//! 百炼 gte-rerank-v2 只能走 DashScope 原生 HTTP 接口，其余服务商走 /rerank。

use serde_json::{json, Value};

pub(crate) fn rerank_request(
    provider: &str,
    base_url: &str,
    model_id: &str,
    query: &str,
    documents: &[String],
    top_n: usize,
) -> (String, Value) {
    let base = base_url.trim_end_matches('/');
    if provider == "dashscope" {
        let root = base.strip_suffix("/compatible-mode/v1").unwrap_or(base);
        let url = format!("{root}/api/v1/services/rerank/text-rerank/text-rerank");
        let body = json!({
            "model": model_id,
            "input": { "query": query, "documents": documents },
            "parameters": { "top_n": top_n, "return_documents": false }
        });
        return (url, body);
    }
    let url = format!("{base}/rerank");
    let body = json!({
        "model": model_id,
        "query": query,
        "documents": documents,
        "top_n": top_n
    });
    (url, body)
}

pub(crate) fn rerank_results(body: &Value) -> Option<&Vec<Value>> {
    body.get("results")
        .and_then(Value::as_array)
        .or_else(|| body.pointer("/output/results").and_then(Value::as_array))
        .or_else(|| body.get("data").and_then(Value::as_array))
}
