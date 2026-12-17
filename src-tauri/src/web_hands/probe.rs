//! 页面资源扫描：一次注入拿回图片、附件、视频、外链清单

use super::{Resource, ResourceDigest, ResourceKind};

/// 生成扫描脚本；结果是一段 JSON 文本
pub fn probe_js() -> String {
    r#"(() => {
  const out = [];
  const seen = new Set();
  const push = (url, name, kind) => {
    if (!url || seen.has(url)) return;
    if (url.startsWith('data:')) return;
    if (!/^https?:/i.test(url)) return;
    seen.add(url);
    out.push({ url, name: (name || '').slice(0, 120), kind });
  };
  document.querySelectorAll('img[src]').forEach((el) => {
    push(el.currentSrc || el.src, el.alt || '', 'image');
  });
  document.querySelectorAll('video[src], video source[src]').forEach((el) => {
    push(el.src, '', 'video');
  });
  document.querySelectorAll('a[href]').forEach((el) => {
    const href = el.href || '';
    const name = (el.textContent || '').trim();
    const lower = href.split('?')[0].toLowerCase();
    const m = lower.match(/\.([a-z0-9]{1,8})$/);
    const ext = m ? m[1] : '';
    let kind = 'link';
    if (['png','jpg','jpeg','gif','bmp','webp'].includes(ext)) kind = 'image';
    else if (['doc','docx','pdf','ppt','pptx','xls','xlsx','zip','txt','md'].includes(ext)) kind = 'document';
    else if (['csv','tsv','json'].includes(ext)) kind = 'data';
    else if (['mp4','flv','m3u8','webm','avi','mov'].includes(ext)) kind = 'video';
    push(href, name, kind);
  });
  return JSON.stringify({ title: document.title || '', resources: out.slice(0, 120) });
})()"#
        .to_string()
}

fn kind_of(label: &str) -> ResourceKind {
    match label {
        "image" => ResourceKind::Image,
        "document" => ResourceKind::Document,
        "data" => ResourceKind::Data,
        "video" => ResourceKind::Video,
        _ => ResourceKind::Link,
    }
}

/// 解析页面返回的 JSON；WebView2 会把字符串结果再包一层引号，这里两种都接
pub fn parse(raw: &str) -> crate::error::Result<ResourceDigest> {
    let value: serde_json::Value = serde_json::from_str(raw.trim()).map_err(|e| {
        crate::error::AppError::Platform(format!("资源清单不是合法 JSON：{e}"))
    })?;
    let value = match value {
        serde_json::Value::String(inner) => {
            serde_json::from_str(&inner).unwrap_or(serde_json::Value::Null)
        }
        other => other,
    };
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let mut resources = Vec::new();
    if let Some(items) = value.get("resources").and_then(|v| v.as_array()) {
        for item in items {
            let Some(url) = item.get("url").and_then(|v| v.as_str()) else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let kind = kind_of(
                item.get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("link"),
            );
            resources.push(Resource {
                url: url.to_string(),
                name,
                kind,
            });
        }
    }
    Ok(ResourceDigest { title, resources })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wrapped_and_plain_json() {
        let body = r#"{"title":"t","resources":[{"url":"https://a/b.docx","name":"b","kind":"document"}]}"#;
        let plain = parse(body).expect("普通 JSON");
        assert_eq!(plain.resources.len(), 1);
        assert_eq!(plain.resources[0].kind, ResourceKind::Document);
        let wrapped = parse(&format!("{body:?}")).expect("被引号包一层");
        assert_eq!(wrapped.title, "t");
    }
}
