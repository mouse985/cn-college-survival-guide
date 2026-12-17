//! 打开网页：有窗口走页面导航，无窗口走网络抓正文。

use std::future::Future;
use std::pin::Pin;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_open";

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
            "description": "打开网页。有内置浏览器窗口时在窗口里导航并返回页面状态（随后用 web_read 读正文与元素）；无窗口时直接联网抓正文并按 max_chars 截断（仅白名单域名）。",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "完整网址（http/https）" },
                    "selector": { "type": "string", "description": "可选：CSS 选择器，只抓某一块（无窗口网络路径）" },
                    "max_chars": { "type": "integer", "description": "正文最多字符数，默认 6000" }
                },
                "required": ["url"]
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
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Api("web_open 缺少 url 参数".into()))?;
        if let Some(app) = host.app {
            let state = crate::webctl::navigate(app, url)?;
            let mut value = state;
            if let Some(obj) = value.as_object_mut() {
                obj.insert("ok".into(), serde_json::json!(true));
            }
            return Ok(Outcome::text(value.to_string()));
        }
        let dir = host.work_dir()?;
        let text = crate::agent::web::exec(NAME, args, dir).await?;
        Ok(Outcome::text(text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_requires_url() {
        let def = definition();
        assert_eq!(def["function"]["name"], NAME);
        assert!(def["function"]["parameters"]["required"]
            .as_array()
            .expect("required")
            .contains(&serde_json::json!("url")));
    }
}
