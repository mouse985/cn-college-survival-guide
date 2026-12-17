//! 资源下载：把页面清单里的条目落成题目工作区里的文件

use std::path::Path;

use super::{write_limited, Grabbed, ResourceKind};

/// 用学习通登录态下载。图片/视频走 image Accept，其余走附件 Accept：
/// 学习通附件节点看到 `image/*` 会直接拒绝，图片 CDN 又要求同源 Referer。
pub async fn grab_via_client(
    client: &crate::api::client::ChaoxingClient,
    url: &str,
    referer: &str,
    dest_dir: &Path,
    total_used: &mut u64,
) -> crate::error::Result<Grabbed> {
    let kind = ResourceKind::from_url(url);
    let bytes = match kind {
        ResourceKind::Image | ResourceKind::Video => client.get_bytes(url, referer).await?,
        _ => client.get_file(url, referer).await?,
    };
    write_limited(bytes, url, kind, dest_dir, total_used)
}

/// 匿名下载（外部网页）：只带 Referer，不带账号 Cookie
pub async fn grab_via_http(
    http: &reqwest::Client,
    url: &str,
    referer: &str,
    dest_dir: &Path,
    total_used: &mut u64,
) -> crate::error::Result<Grabbed> {
    let kind = ResourceKind::from_url(url);
    let resp = http
        .get(url)
        .header("Referer", referer)
        .header("Accept", "*/*")
        .send()
        .await
        .map_err(|e| crate::error::AppError::Http(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(crate::error::AppError::Http(format!(
            "{url} → HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| crate::error::AppError::Http(e.to_string()))?
        .to_vec();
    write_limited(bytes, url, kind, dest_dir, total_used)
}
