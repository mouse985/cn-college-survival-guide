//! 按 ref 往当前页面输入控件写文本：必须有可控制的浏览器窗口。

use std::future::Future;
use std::pin::Pin;

use serde_json::json;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_type";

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
            "description": "按 ref 往当前页面输入控件（input/textarea/contenteditable）写文本，并派发 input/change 事件。必须先有可控制的浏览器窗口且 ref 来自最近一次 web_read，没有窗口会报错。",
            "parameters": {
                "type": "object",
                "properties": {
                    "ref": { "type": "string", "description": "输入控件的 ref" },
                    "text": { "type": "string", "description": "要写入的文本" }
                },
                "required": ["ref", "text"]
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
            .ok_or_else(|| AppError::Platform("web_type 需要可控制的浏览器窗口，当前调用方没有窗口".into()))?;
        let r = args
            .get("ref")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::Api("web_type 缺少 ref 参数（先调用 web_read）".into()))?;
        let text = args
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::Api("web_type 缺少 text 参数".into()))?;
        let mut value = crate::webctl::type_text(app, None, r, text)?;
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
    fn definition_requires_ref_and_text() {
        let def = definition();
        assert_eq!(def["function"]["name"], NAME);
        let required = def["function"]["parameters"]["required"]
            .as_array()
            .expect("required");
        assert!(required.contains(&serde_json::json!("ref")));
        assert!(required.contains(&serde_json::json!("text")));
    }
}
