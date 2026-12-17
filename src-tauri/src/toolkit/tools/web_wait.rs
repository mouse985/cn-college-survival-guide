//! 等待当前页面就绪：必须有可控制的浏览器窗口。

use std::future::Future;
use std::pin::Pin;

use serde_json::json;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_wait";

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
            "description": "等待当前页面就绪：加载完成，可选同时等某段文本出现或某个 ref 元素存在。默认 5 秒、上限 30 秒，超时报错。必须先有可控制的浏览器窗口。",
            "parameters": {
                "type": "object",
                "properties": {
                    "seconds": { "type": "integer", "description": "最长等待秒数，默认 5，上限 30" },
                    "text": { "type": "string", "description": "可选：等到页面出现这段文本" },
                    "ref": { "type": "string", "description": "可选：等到这个 ref 的元素存在" }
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
        let app = host
            .app
            .ok_or_else(|| AppError::Platform("web_wait 需要可控制的浏览器窗口，当前调用方没有窗口".into()))?;
        let secs = args.get("seconds").and_then(|v| v.as_u64()).unwrap_or(5);
        let text = args
            .get("text")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let r = args
            .get("ref")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut value = crate::webctl::wait_for(app, None, secs, text, r)?;
        if value.get("ok").and_then(|v| v.as_bool()) == Some(false) {
            let why = value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("条件未满足");
            return Err(AppError::Platform(format!("等待超时：{why}")));
        }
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
    fn definition_has_no_required_args() {
        let def = definition();
        assert_eq!(def["function"]["name"], NAME);
        assert!(def["function"]["parameters"]["required"]
            .as_array()
            .expect("required")
            .is_empty());
    }
}
