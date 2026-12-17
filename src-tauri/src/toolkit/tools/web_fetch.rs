//! 下载白名单域名上的原始文件到工作区：只走网络。

use std::future::Future;
use std::pin::Pin;

use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_fetch";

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
            "description": "联网下载白名单域名上的原始文件（图片、PDF、JSON 等）到本题工作目录，返回保存文件名与字节数。只走匿名网络；需要登录态的资源用 web_grab。",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "文件的 http/https 直链" },
                    "save_as": { "type": "string", "description": "可选：保存文件名（不能带路径）" }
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
