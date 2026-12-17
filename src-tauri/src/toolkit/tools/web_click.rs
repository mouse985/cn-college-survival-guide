//! 按 ref 点击当前页面元素：必须有可控制的浏览器窗口。

use std::future::Future;
use std::pin::Pin;

use serde_json::json;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_click";

pub const DESC: ToolDesc = ToolDesc {
    name: NAME,
    group: "web",
    definition,
    run: None,
    run_async: Some(run_async),
    needs: Needs::PAGE,
};

pub fn definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": NAME,
            "description": "按 ref 点击当前页面元素（链接、按钮、选项、翻页）。点击后建议用 web_read 回读验证。必须先有可控制的浏览器窗口（web_open 打开页面），没有窗口会报错。",
            "parameters": {
                "type": "object",
                "properties": {
                    "ref": { "type": "string", "description": "最近一次 web_read 返回的元素 ref" }
                },
                "required": ["ref"]
            }
        }
    })
}

pub fn run_async<'a, 'b>(
    host: &'a ToolHost<'b>,
    args: &'a serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::error::Result<Outcome>> + Send + 'a>> {
    Box::pin(async move {
        let app = host
            .app
            .ok_or_else(|| AppError::Platform("web_click 需要可控制的浏览器窗口，当前调用方没有窗口".into()))?;
        let r = args
            .get("ref")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Api("web_click 缺少 ref 参数（先调用 web_read）".into()))?;
        let mut value = crate::webctl::click(app, None, r)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("ok".into(), json!(true));
        }
        Ok(Outcome::text(value.to_string()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definition_requires_ref() {
        let def = definition();
        assert_eq!(def["function"]["name"], NAME);
        assert!(def["function"]["parameters"]["required"]
            .as_array()
            .expect("required")
            .contains(&serde_json::json!("ref")));
    }
}
