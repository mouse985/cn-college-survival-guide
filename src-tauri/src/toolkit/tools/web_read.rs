//! 读取网页：有窗口读当前页（含元素快照），无窗口按 url 走网络。

use std::future::Future;
use std::pin::Pin;

use serde_json::json;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_read";

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "web",
    definition,
    run: None,
    run_async: Some(run_async),
    needs: Needs::DESKTOP_ONLY,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "读取网页内容。有窗口时读当前页面：可传 url 先导航再读；可传 ref 只读该元素；都省略时读整页正文并附可交互元素/链接 ref（点击/输入前先看 ref，导航或重渲染后 ref 失效需重读）。无窗口时要求传 url，走网络抓正文。传 pattern 时改为按正则抽取匹配片段（每条最多 300 字、总量 2KB，有捕获组取第 1 组）。",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "可选：要打开的网址（窗口模式会先导航；无窗口模式必填）" },
                    "ref": { "type": "string", "description": "可选：元素 ref，只读该元素文本/值" },
                    "max_chars": { "type": "integer", "description": "正文最多字符数，默认 6000" },
                    "pattern": { "type": "string", "description": "可选：正则表达式，从正文抽取匹配片段" },
                    "max_matches": { "type": "integer", "description": "可选：pattern 最多返回几条，默认 20，上限 50" }
                },
                "required": []
            }
        }
    })
}

pub fn run_async<'a, 'b>(
    host: &'a ToolHost<'b>,
    args: &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>> {
    Box::pin(async move {
        let url = args
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ref_ = args
            .get("ref")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let pattern = args
            .get("pattern")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let max_matches = args
            .get("max_matches")
            .and_then(|v| v.as_u64())
            .unwrap_or(20)
            .clamp(1, 50) as usize;

        if let Some(app) = host.app {
            if let Some(url) = url {
                crate::webctl::navigate(app, url)?;
            }
            let mut value = if let Some(r) = ref_ {
                crate::webctl::read(app, None, Some(r))?
            } else {
                if crate::webctl::resolve_target(app).is_err() {
                    return Err(AppError::Platform(
                        "web_read 没有可读取的页面：先 web_open(url) 或传 url".into(),
                    ));
                }
                let mut value = crate::webctl::read(app, None, None)?;
                let snap = crate::webctl::snapshot(app)?;
                if let Some(obj) = value.as_object_mut() {
                    for key in ["url", "title", "elements", "blocks", "links", "warnings", "note"] {
                        if let Some(v) = snap.get(key) {
                            obj.insert(key.to_string(), v.clone());
                        }
                    }
                }
                value
            };
            if let Some(pattern) = pattern {
                let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let (matches, truncated) = extract_matches(pattern, max_matches, text)?;
                return Ok(Outcome::text(format_matches(pattern, &matches, truncated)));
            }
            if let Some(obj) = value.as_object_mut() {
                obj.insert("ok".into(), json!(true));
            }
            return Ok(Outcome::text(value.to_string()));
        }

        let Some(url) = url else {
            return Err(AppError::Api(
                "web_read 没有可用的浏览器窗口时需要传 url".into(),
            ));
        };
        let dir = host.work_dir()?;
        if let Some(pattern) = pattern {
            let text =
                crate::agent::web::extract_url(url, pattern, max_matches, dir).await?;
            return Ok(Outcome::text(text));
        }
        let mut call = json!({ "url": url });
        if let Some(max_chars) = args.get("max_chars").and_then(|v| v.as_u64()) {
            call["max_chars"] = json!(max_chars);
        }
        let text = crate::agent::web::exec("web_open", &call, dir).await?;
        Ok(Outcome::text(text))
    })
}

const EXTRACT_MATCH_CHARS: usize = 300;
const EXTRACT_MAX_BYTES: usize = 2048;

fn extract_matches(
    pattern: &str,
    max_matches: usize,
    text: &str,
) -> crate::error::Result<(Vec<String>, bool)> {
    let re = regex::Regex::new(pattern)
        .map_err(|e| AppError::Api(format!("web_read 的 pattern 不是合法正则: {e}")))?;
    let mut out: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    for m in re.captures_iter(text) {
        if out.len() >= max_matches {
            truncated = true;
            break;
        }
        let raw = m
            .get(1)
            .or_else(|| m.get(0))
            .map(|g| g.as_str())
            .unwrap_or("")
            .trim();
        let piece: String = raw.chars().take(EXTRACT_MATCH_CHARS).collect();
        if piece.is_empty() {
            continue;
        }
        if used + piece.len() > EXTRACT_MAX_BYTES {
            truncated = true;
            break;
        }
        used += piece.len();
        if raw.chars().count() > EXTRACT_MATCH_CHARS {
            truncated = true;
        }
        out.push(piece);
    }
    Ok((out, truncated))
}

fn format_matches(pattern: &str, matches: &[String], truncated: bool) -> String {
    let mut body = format!("正则 `{pattern}` 命中 {} 条", matches.len());
    if truncated {
        body.push_str("（已按 2KB 上限截断）");
    }
    for (i, m) in matches.iter().enumerate() {
        body.push_str(&format!("\n[{}] {m}", i + 1));
    }
    if matches.is_empty() {
        body.push_str("\n没有命中。可以放宽正则，或改用 web_read 直接看正文。");
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_allows_optional_url() {
        let def = definition();
        assert_eq!(def["function"]["name"], NAME);
        let required = def["function"]["parameters"]["required"]
            .as_array()
            .expect("required");
        assert!(required.is_empty());
    }
}
