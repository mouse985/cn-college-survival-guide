//! PubScholar（中科院公益学术平台）：中文文献聚合检索
//!
//! 接口已实测（七轮 CDP 抓包验证）：
//! - POST https://pubscholar.cn/hky/open/resources/api/v1/articles
//! - 必需头：nonce（6 位大写字母数字）/ timestamp（毫秒）/
//!   signature = SHA-1([SECRET, ts, nonce] 字典序排序后拼接的 40 hex）/
//!   x-finger（32 位 hex 指纹，必须与 body.user_id 同值且是真实注册过的指纹）/
//!   X-XSRF-TOKEN + Cookie XSRF-TOKEN（同值，缺失即 403）
//! - 响应 {"total":..., "content":[{title, author[], abstracts, doi, source, ...}]}
//!
//! 引导凭证的来源是内置浏览器：PubScholar 页面加载时自己的 JS 会生成指纹
//! （localStorage `client_finger`，base64(JSON{value:32hex,...})）并种下
//! XSRF-TOKEN cookie。随机伪造的指纹会被拒（403），所以这里经进程内
//! webview（page_eval）从真实页面取，取到后缓存；403 时清缓存重新引导一次。

use super::{strip_tags, UA};
use crate::error::{AppError, Result};
use crate::research::paper::Paper;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

const ENDPOINT: &str = "https://pubscholar.cn/hky/open/resources/api/v1/articles";
/// /hky/open 前缀接口的签名密钥（/app/ 前缀用另一个，实测确认）
const SECRET: &str = "6m6pingbinwaktg227gngifoocrfbo95";
/// 引导时在内置浏览器里找的标签 URL 片段
const TAB_MATCH: &str = "pubscholar.cn";

/// 引导凭证：真实浏览器指纹 + XSRF 令牌（两者缺一 403）
#[derive(Clone, Debug)]
pub struct Cred {
    pub finger: String,
    pub xsrf: String,
}

static CRED: OnceLock<Mutex<Option<Cred>>> = OnceLock::new();

fn cred_slot() -> &'static Mutex<Option<Cred>> {
    CRED.get_or_init(|| Mutex::new(None))
}

fn cached_cred() -> Option<Cred> {
    cred_slot().lock().ok()?.clone()
}

fn store_cred(c: &Cred) {
    if let Ok(mut g) = cred_slot().lock() {
        *g = Some(c.clone());
    }
}

fn clear_cred() {
    if let Ok(mut g) = cred_slot().lock() {
        *g = None;
    }
}

// ---------- 签名与凭证解析（纯函数，带单测） ----------

/// SHA-1([SECRET, ts, nonce] 按字符串字典序排序后拼接) → 40 位 hex
pub fn sign(secret: &str, timestamp: &str, nonce: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut parts = [secret, timestamp, nonce];
    parts.sort();
    let joined = parts.concat();
    let digest = Sha1::digest(joined.as_bytes());
    to_hex(&digest)
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// 6 位大写字母数字随机 nonce（与官网 axios 拦截器一致）
fn nonce6() -> String {
    use rand_core::{OsRng, RngCore};
    const CHARS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut bytes = [0u8; 6];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| CHARS[(b % 36) as usize] as char).collect()
}

/// 解码 localStorage `client_finger`：base64(JSON{"value":"32位hex",...})
pub fn decode_client_finger(raw: &str) -> Option<String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(raw.trim()).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v["value"].as_str().map(String::from)
}

/// 从 document.cookie 里抠 XSRF-TOKEN
pub fn extract_xsrf(cookie: &str) -> Option<String> {
    cookie
        .split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == "XSRF-TOKEN")
        .and_then(|(_, v)| {
            let v = v.trim();
            if v.is_empty() { None } else { Some(v.to_string()) }
        })
}

/// page_eval 返回的是 JSON 字面量（字符串带引号 / null）→ 拆出原始字符串
fn eval_str(raw: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    v.as_str().map(String::from)
}

/// 请求体：与官网一致的形状（order/默认排序，中文检索）
pub fn build_body(query: &str, page: usize, size: usize, finger: &str) -> Value {
    json!({
        "page": page,
        "size": size,
        "order_field": "default",
        "order_direction": "desc",
        "user_id": finger,
        "query": query,
        "lang": "zh",
    })
}

// ---------- 引导：经内置浏览器取凭证 ----------

/// 取可用凭证：先看缓存，缺了就引导（找到或拉起 PubScholar 标签，等页面生成指纹）
async fn ensure_cred(app: &tauri::AppHandle) -> Result<Cred> {
    if let Some(c) = cached_cred() {
        return Ok(c);
    }
    let c = bootstrap(app).await?;
    store_cred(&c);
    Ok(c)
}

async fn bootstrap(app: &tauri::AppHandle) -> Result<Cred> {
    // 标签不在就经标签管理拉起（窗口不在会自动整窗拉起）
    let mut label = crate::browser::tab_label_for(TAB_MATCH);
    if label.is_none() {
        crate::browser::open(app, "https://pubscholar.cn/")?;
        for _ in 0..20 {
            if let Some(l) = crate::browser::tab_label_for(TAB_MATCH) {
                label = Some(l);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    let label = label
        .ok_or_else(|| AppError::Platform("PubScholar 标签未能打开".into()))?;

    // 等页面自己的 JS 生成指纹（client_finger），最多 30s
    let mut finger = String::new();
    for _ in 0..60 {
        if let Ok(raw) = crate::platform::page_eval(app, &label, "localStorage.getItem('client_finger')") {
            if let Some(f) = eval_str(&raw).as_deref().and_then(decode_client_finger) {
                finger = f;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    if finger.is_empty() {
        return Err(AppError::Platform(
            "PubScholar 页面未生成指纹（client_finger），引导失败".into(),
        ));
    }

    // XSRF-TOKEN 从 cookie 取；拿不到（比如被 HttpOnly 挡住）直接报错，不伪造
    let cookie_raw = crate::platform::page_eval(app, &label, "document.cookie")?;
    let cookie = eval_str(&cookie_raw).unwrap_or_default();
    let xsrf = extract_xsrf(&cookie)
        .ok_or_else(|| AppError::Platform("PubScholar 页面未找到 XSRF-TOKEN cookie，引导失败".into()))?;

    Ok(Cred { finger, xsrf })
}

// ---------- 检索 ----------

pub async fn search(
    app: Option<&tauri::AppHandle>,
    client: &reqwest::Client,
    keyword: &str,
    limit: usize,
    page: usize,
    snap_dir: Option<&std::path::Path>,
) -> Result<Vec<Paper>> {
    // 凭证引导依赖内置浏览器（进程内 webview 取真实指纹与 XSRF），
    // 没有应用句柄的环境（独立评测进程）明确报错，不做降级实现。
    let app = app.ok_or_else(|| {
        AppError::Api("PubScholar 需要经内置浏览器引导凭证，当前环境没有应用句柄".into())
    })?;
    let query = keyword.trim();
    if query.is_empty() {
        return Err(AppError::Api("PubScholar 检索词不能为空".into()));
    }
    let mut cred = ensure_cred(app).await?;
    let body = match fetch(client, &cred, query, page, limit, snap_dir).await {
        Ok(b) => b,
        // 凭证失效（指纹过期/cookie 轮换）：清缓存重新引导一次再试
        Err(e) if e.to_string().contains("403") => {
            clear_cred();
            cred = bootstrap(app).await?;
            fetch(client, &cred, query, page, limit, snap_dir).await?
        }
        Err(e) => return Err(e),
    };
    let v: Value = serde_json::from_str(&body).map_err(|e| AppError::Api(format!("PubScholar 响应不是合法 JSON：{e}")))?;
    let items = v["content"].as_array().cloned().unwrap_or_default();
    Ok(items.iter().map(map_item).collect())
}

/// 发一次检索；HTTP 非 2xx 报错（带状态码，403 由调用方识别重试）
async fn fetch(
    client: &reqwest::Client,
    cred: &Cred,
    query: &str,
    page: usize,
    size: usize,
    snap_dir: Option<&std::path::Path>,
) -> Result<String> {
    let nonce = nonce6();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string();
    let resp = client
        .post(ENDPOINT)
        .header("User-Agent", UA)
        .header("nonce", &nonce)
        .header("timestamp", &ts)
        .header("signature", sign(SECRET, &ts, &nonce))
        .header("x-finger", &cred.finger)
        .header("X-XSRF-TOKEN", &cred.xsrf)
        .header("Cookie", format!("XSRF-TOKEN={}", cred.xsrf))
        .json(&build_body(query, page, size, &cred.finger))
        .send()
        .await
        .map_err(|e| AppError::Http(e.to_string()))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| AppError::Http(e.to_string()))?;
    if !status.is_success() {
        return Err(AppError::Http(format!(
            "{ENDPOINT} → HTTP {status}: {}",
            text.chars().take(200).collect::<String>()
        )));
    }
    super::snapshot(snap_dir, "pubscholar", "json", &text);
    Ok(text)
}

// ---------- 响应条目 → 统一 Paper ----------

/// 检索词高亮是 `<span class="Highlight">…</span>`，title/abstract/keywords 都要清
fn map_item(w: &Value) -> Paper {
    let mut p = Paper { source: "pubscholar".into(), citations: -1, ..Default::default() };
    p.title = strip_tags(w["title"].as_str().unwrap_or(""));
    p.abstract_text = strip_tags(w["abstracts"].as_str().unwrap_or(""));
    p.doi = w["doi"].as_str().unwrap_or("").trim().to_string();
    p.pub_ref = w["id"].as_str().unwrap_or("").to_string();
    p.journal = w["source"].as_str().unwrap_or("").to_string();
    p.volume = w["volume"].as_str().unwrap_or("").to_string();
    p.issue = w["issue"].as_str().unwrap_or("").to_string();
    p.year = year_of(w);
    p.pages = pages_of(w);
    // citation-ts 文档类型：期刊论文映射为 article-journal，其余留空（不猜）
    p.doc_type = if w["type"].as_str() == Some("article") { "article-journal".into() } else { String::new() };
    if let Some(arr) = w["author"].as_array() {
        for a in arr {
            if let Some(name) = a.as_str() {
                if !name.is_empty() {
                    p.authors.push(name.to_string());
                }
            }
        }
    }
    p
}

fn year_of(w: &Value) -> String {
    if let Some(y) = w["year"].as_u64() {
        return y.to_string();
    }
    let date = w["date"].as_str().unwrap_or("");
    if date.len() >= 4 && date[..4].chars().all(|c| c.is_ascii_digit()) {
        return date[..4].to_string();
    }
    String::new()
}

fn pages_of(w: &Value) -> String {
    let f = w["first_page"].as_str().unwrap_or("").trim();
    let l = w["last_page"].as_str().unwrap_or("").trim();
    if f.is_empty() {
        return String::new();
    }
    if f == l { f.to_string() } else { format!("{f}-{l}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_is_sha1_sorted_join() {
        // 与实测通过的外部请求同构：SHA-1(secret+nonce+ts) 的 40 位 hex
        // parts = [SECRET, ts, nonce] 字典序：secret < nonce（数字在前）< ts? 实际排序按字符串
        let sig = sign("6m6pingbinwaktg227gngifoocrfbo95", "1797087381489", "A1B2C3");
        assert_eq!(sig.len(), 40);
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()));
        // 手工核对：排序后是 [secret, "1797087381489", "A1B2C3"] 中字典序……
        // 直接用等价实现复核一遍
        let mut parts = ["6m6pingbinwaktg227gngifoocrfbo95", "1797087381489", "A1B2C3"];
        parts.sort();
        use sha1::Digest;
        let expect = to_hex(&sha1::Sha1::digest(parts.concat().as_bytes()));
        assert_eq!(sig, expect);
    }

    #[test]
    fn decodes_client_finger() {
        // 真实浏览器里的值（2026-12-12 实测）
        let raw = "eyJ2YWx1ZSI6ImMzYjEwNzUwYjZmMzliYzU5NmE2MjUyMWM4ODA3MWJlIiwiZXhwaXJlIjoyNTkyMDAwMDAsInRpbWVzdGFtcCI6MTc5NzA4NzM4MTQ4OX0=";
        assert_eq!(
            decode_client_finger(raw),
            Some("c3b10750b6f39bc596a62521c88071be".into())
        );
        assert_eq!(decode_client_finger("not-base64!!"), None);
    }

    #[test]
    fn extracts_xsrf_from_cookie() {
        assert_eq!(
            extract_xsrf("foo=1; XSRF-TOKEN=def3fab2-9fae-48bc-8702-4cc646e437d4; bar=2"),
            Some("def3fab2-9fae-48bc-8702-4cc646e437d4".into())
        );
        assert_eq!(extract_xsrf("foo=1"), None);
        assert_eq!(extract_xsrf("XSRF-TOKEN="), None);
    }

    #[test]
    fn body_matches_official_shape() {
        let b = build_body("quantum computing", 1, 10, "c3b10750b6f39bc596a62521c88071be");
        assert_eq!(b["page"], 1);
        assert_eq!(b["size"], 10);
        assert_eq!(b["order_field"], "default");
        assert_eq!(b["order_direction"], "desc");
        assert_eq!(b["user_id"], "c3b10750b6f39bc596a62521c88071be");
        assert_eq!(b["query"], "quantum computing");
        assert_eq!(b["lang"], "zh");
    }

    #[test]
    fn maps_recorded_item() {
        // 2026-12-12 实测响应条目（截取参与映射的字段）
        let v: Value = serde_json::from_str(
            r#"{
                "id": "42aa60d9451cbe788b3fb796ca8fde83",
                "title": "Introduction: <span class=\"Highlight\">Quantum Computing</span>",
                "abstracts": "Quantum <span class=\"Highlight\">computing</span> improves substantially.",
                "author": ["Prineha Narang", "Sabre Kais", "", "Victor S Batista"],
                "doi": "10.1021/acs.chemrev.5c00989",
                "source": "Chemical Reviews",
                "volume": "126",
                "issue": "1",
                "first_page": "",
                "last_page": "",
                "year": 2026,
                "date": "2026-01-14",
                "type": "article"
            }"#,
        )
        .unwrap();
        let p = map_item(&v);
        assert_eq!(p.title, "Introduction: Quantum Computing");
        assert_eq!(p.abstract_text, "Quantum computing improves substantially.");
        assert_eq!(p.authors, vec!["Prineha Narang", "Sabre Kais", "Victor S Batista"]);
        assert_eq!(p.doi, "10.1021/acs.chemrev.5c00989");
        assert_eq!(p.journal, "Chemical Reviews");
        assert_eq!(p.year, "2026");
        assert_eq!(p.volume, "126");
        assert_eq!(p.issue, "1");
        assert_eq!(p.pages, "");
        assert_eq!(p.pub_ref, "42aa60d9451cbe788b3fb796ca8fde83");
        assert_eq!(p.doc_type, "article-journal");
        assert_eq!(p.citations, -1);
        assert_eq!(p.source, "pubscholar");
    }

    #[test]
    fn maps_chinese_item_with_year_in_date() {
        // 中文文献 year 可能缺、只有 date（"2026"）
        let v: Value = serde_json::from_str(
            r#"{
                "id": "40ca9214dfe616fd5f529602ac205b53",
                "title": "<span class=\"Highlight\">大模型幻觉</span>的规制进路",
                "abstracts": "目的随着ChatGPT向DeepSeek的技术跃迁。",
                "author": ["郑煌杰"],
                "doi": "10.3969/j.issn.1002-1965.2026.03.010",
                "source": "情报科学与实践",
                "volume": "",
                "issue": "3",
                "first_page": "70",
                "last_page": "77",
                "date": "2026",
                "type": "article"
            }"#,
        )
        .unwrap();
        let p = map_item(&v);
        assert_eq!(p.title, "大模型幻觉的规制进路");
        assert_eq!(p.year, "2026");
        assert_eq!(p.pages, "70-77");
        assert_eq!(p.authors, vec!["郑煌杰"]);
    }

    #[test]
    fn eval_str_unwraps_json_literal() {
        assert_eq!(eval_str(r#""complete""#), Some("complete".into()));
        assert_eq!(eval_str("null"), None);
        assert_eq!(eval_str("not json"), None);
    }
}
