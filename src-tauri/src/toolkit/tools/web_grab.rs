//! 下载数据/资源到工作区 data/ 并留痕：有登录态走账号，否则匿名走网络。

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use serde_json::json;

use crate::error::AppError;
use crate::toolkit::host::ToolHost;
use crate::toolkit::outcome::Outcome;
use crate::toolkit::registry::Needs;
use crate::toolkit::registry::ToolDesc;

pub const NAME: &str = "web_grab";

const GRAB_MAX_BYTES: u64 = 200 * 1024 * 1024;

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
            "description": "下载数据或资源文件到工作区 data/ 目录，并在旁边写 .source.json 记录来源地址、大小与 sha256 留痕。有登录态时用当前账号下载（如学习通附件），否则匿名走网络；未登录、付费或需要权限的资源取不到会如实报错，不要伪造数据。",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "资源的 http/https 直链" },
                    "name": { "type": "string", "description": "可选：相对 data/ 的保存文件名；省略则用地址里的文件名" }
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
            .ok_or_else(|| AppError::Api("web_grab 缺少 url 参数".into()))?
            .to_string();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(AppError::Api("web_grab 的 url 必须是 http/https 直链".into()));
        }
        let dir = host.work_dir()?.clone();
        let raw_name = args
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_name(&url));
        let rel_in_data = crate::tools::safe_relative_path(&raw_name)
            .map_err(|e| AppError::Api(format!("web_grab 的 name 不合法：{e}")))?;
        let data_dir = dir.join("data");
        let dest = data_dir.join(&rel_in_data);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Api(format!("创建目录失败：{e}")))?;
        }

        let bytes = match host.client {
            Some(client) => client.get_file(&url, &url).await?,
            None => fetch_anonymous(&url).await?,
        };
        if bytes.len() as u64 > GRAB_MAX_BYTES {
            return Err(AppError::Api(format!(
                "文件 {} 字节超过上限 {GRAB_MAX_BYTES}，未保存",
                bytes.len()
            )));
        }
        std::fs::write(&dest, &bytes)
            .map_err(|e| AppError::Api(format!("保存 data/{raw_name} 失败：{e}")))?;

        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(&bytes);
        let sha256: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let rel = format!("data/{raw_name}");
        let source = json!({
            "url": url,
            "path": rel,
            "bytes": bytes.len(),
            "sha256": sha256,
            "fetched_at": crate::store::now_unix(),
        });
        let source_path = source_path_for(&dest);
        std::fs::write(
            &source_path,
            serde_json::to_string_pretty(&source).unwrap_or_default(),
        )
        .map_err(|e| AppError::Api(format!("写数据留痕失败：{e}")))?;
        let source_rel = source_path
            .strip_prefix(&dir)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        Ok(Outcome::text(
            json!({
                "ok": true,
                "path": rel.replace('\\', "/"),
                "bytes": bytes.len(),
                "sha256": sha256,
                "source_file": source_rel,
                "note": "已保存到 data/ 并留下 .source.json；结论引用这份数据时写明文件名与 sha256",
            })
            .to_string(),
        ))
    })
}

async fn fetch_anonymous(url: &str) -> crate::error::Result<Vec<u8>> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| AppError::Api(format!("创建下载客户端失败：{e}")))?;
    let response = http
        .get(url)
        .header("Accept", "*/*")
        .send()
        .await
        .map_err(|e| AppError::Api(format!("下载失败：{e}")))?;
    if !response.status().is_success() {
        return Err(AppError::Api(format!(
            "下载失败：HTTP {}（付费或需登录的数据取不到，如实说明，不要伪造）",
            response.status().as_u16()
        )));
    }
    if let Some(len) = response.content_length() {
        if len > GRAB_MAX_BYTES {
            return Err(AppError::Api(format!(
                "文件 {len} 字节超过上限 {GRAB_MAX_BYTES}，未下载"
            )));
        }
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| AppError::Api(format!("读取响应失败：{e}")))?;
    Ok(bytes.to_vec())
}

fn default_name(url: &str) -> String {
    let tail = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|s| s.last().map(str::to_string))
        })
        .unwrap_or_default();
    let cleaned: String = tail
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim_matches(['.', '_']).is_empty() {
        "dataset.bin".into()
    } else {
        cleaned
    }
}

fn source_path_for(dest: &Path) -> std::path::PathBuf {
    dest.with_extension(format!(
        "{}source.json",
        dest.extension()
            .map(|ext| format!("{}.", ext.to_string_lossy()))
            .unwrap_or_default()
    ))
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

    #[test]
    fn default_name_strips_query_and_unsafe_chars() {
        assert_eq!(default_name("https://x.com/a/data.csv?token=1"), "data.csv");
        assert_eq!(default_name("https://x.com/"), "dataset.bin");
    }
}
