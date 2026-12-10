//! 广告与统计域名拦截。
//!
//! 只拦文档/样式/图片/字体/脚本/杂项；MEDIA 与 XHR/FETCH 不经过这里，
//! 视频分片与直播长连接不会被宿主回调拖慢。

use tauri::WebviewWindow;

use crate::error::{AppError, Result};

const AD_HOSTS: &[&str] = &[
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "adservice.google.com",
    "google-analytics.com",
    "googletagmanager.com",
    "hm.baidu.com",
    "pos.baidu.com",
    "cpro.baidu.com",
    "cbjs.baidu.com",
    "cnzz.com",
    "umeng.com",
    "umengcloud.com",
    "growingio.com",
    "sensorsdata.cn",
    "adsmind.gdt.qq.com",
    "gdt.qq.com",
    "cpro.baidustatic.com",
    "tanx.com",
    "adnxs.com",
    "criteo.com",
    "moatads.com",
    "scorecardresearch.com",
    "quantserve.com",
];

fn is_ad_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    AD_HOSTS.iter().any(|host| lower.contains(host))
}

pub(crate) fn install_ad_block(window: &WebviewWindow) -> Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_2,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
    };
    use webview2_com::WebResourceRequestedEventHandler;
    use windows::core::{Interface, HSTRING, PWSTR};
    use windows::Win32::System::Com::{CoTaskMemFree, IStream};

    let (tx, rx) = std::sync::mpsc::channel();
    window
        .with_webview(move |wv| {
            let result = (|| -> std::result::Result<(), String> {
                let core = unsafe { wv.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
                let core2 = core.cast::<ICoreWebView2_2>().map_err(|e| e.to_string())?;
                let env = unsafe { core2.Environment() }.map_err(|e| e.to_string())?;

                // 只给广告域名注册过滤器，不要用 "*" 把全部文档/样式/图片/字体/
                // 脚本/杂项都拉进宿主回调：每个资源都要同步过一次 UI 线程，
                // 视频站成百上千个请求会被这层拖住首帧。过滤器先按域名筛一遍，
                // 处理器里的 is_ad_url 仍是第二道确认。
                for host in AD_HOSTS {
                    let pattern = HSTRING::from(format!("*{host}*").as_str());
                    // MEDIA 与 XHR/FETCH 不注册：视频分片、MSE 流、直播长连接
                    // 交给引擎自己处理，不经过同步 IPC。
                    for context in [
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT,
                        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_OTHER,
                    ] {
                        unsafe { core.AddWebResourceRequestedFilter(&pattern, context) }
                            .map_err(|e| e.to_string())?;
                    }
                }

                let env2 = env.clone();
                let handler = WebResourceRequestedEventHandler::create(Box::new(
                    move |_sender, args| {
                        let Some(args) = args else { return Ok(()) };
                        let request = unsafe { args.Request()? };
                        let mut uri = PWSTR::null();
                        unsafe {
                            request.Uri(&mut uri)?;
                            let url = uri.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(uri.0 as *const _));
                            if !is_ad_url(&url) {
                                return Ok(());
                            }
                        }

                        let headers = HSTRING::from("Content-Type: text/plain");
                        let reason = HSTRING::from("Blocked by Qingqian");
                        let response = unsafe {
                            env2.CreateWebResourceResponse(
                                None::<&IStream>,
                                403,
                                &reason,
                                &headers,
                            )?
                        };
                        unsafe { args.SetResponse(&response)? };
                        Ok(())
                    },
                ));
                let mut token = 0i64;
                unsafe { core.add_WebResourceRequested(&handler, &mut token) }
                    .map_err(|e| e.to_string())?;
                Ok(())
            })();
            let _ = tx.send(result);
        })
        .map_err(|e| AppError::Platform(format!("安装广告拦截失败: {e}")))?;

    rx.recv()
        .map_err(|e| AppError::Platform(format!("读取广告拦截结果失败: {e}")))?
        .map_err(|e| AppError::Platform(format!("安装广告拦截失败: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 广告域名命中黑名单() {
        assert!(is_ad_url("https://hm.baidu.com/hm.js?abc"));
        assert!(is_ad_url(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js"
        ));
    }

    #[test]
    fn 业务域名不被误杀() {
        assert!(!is_ad_url(
            "https://mooc1.chaoxing.com/mooc-ans/work/doHomeWorkNew"
        ));
        assert!(!is_ad_url(
            "https://ims.rencaiya.vip/workbench/workbenchhomepage"
        ));
    }
}
