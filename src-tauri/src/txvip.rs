//! 腾讯视频 VIP 集「点开即看」。
//!
//! 页面本身只给 240 秒试看：服务端转码时就硬切了，CDN 上真实的 playlist 只有 23 片
//! （约 268 秒），改 getinfo 参数、改 m3u8 query、改分片 index 一律无效。
//!
//! 真正能拿到 45 分钟全片的是第三方解析链（789jiexi）。这条链整段跑在客户端：
//! 号池的接入字段（域名、路径、UA、Referer、time/key 正则、AES key/iv）就写在本文件
//! 的 `PoolConf::default()` 里，不请求任何服务端。
//!
//! 客户端这边要解决的跨域问题：
//!  1. 解析站与分片都在外部域名上，页面直接 fetch 会被 CORS 与 Referer 规则挡住；
//!  2. 分片 CDN 一旦带上 Referer 就 403。
//!
//! WebView2 的 WebResourceRequested handler 是同步跑在 UI 线程上的，用它改写分片响应
//! 会把播放卡死（这一点见 `platform/desktop/adblock.rs` 的注释），所以这里自己起一个
//! 只监听回环的极简 HTTP 服务当代理：取流、下载、补 CORS 全在 Rust 侧完成，
//! 页面里只需要 hls.js 直接吃 `http://127.0.0.1:PORT/m/...`。
//!
//! 注入走 `initialization_script`（页面主世界执行，绕开 CSP），等价于 Chrome 扩展的
//! `world: "MAIN"`，因此可以直接用 `window.Hls`。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use regex::Regex;

use crate::diag;
use crate::error::{AppError, Result};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

static PORT: OnceLock<u16> = OnceLock::new();
/// 代理要能在「点直通」时拉起浏览器标签，所以得记得住 AppHandle（仅桌面端）
#[cfg(desktop)]
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
/// 代理线程是裸 `std::thread`，借主程序的 async runtime 会把它的存活和窗口生命周期绑在
/// 一起；这里自带一个，与前端无关。
static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn rt() -> &'static tokio::runtime::Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("txvip runtime")
    })
}

static RE_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^https?://v\.qq\.com/x/(cover|page)/").expect("RE_PAGE")
});
static RE_CID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)/x/cover/([a-z0-9]+)/").expect("RE_CID"));
static RE_VIDEO_IDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""video_ids"\s*:\s*\[([^\]]*)\]"#).expect("RE_VIDEO_IDS"));
static RE_CLIPS_IDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""clips_ids"\s*:\s*\[([^\]]*)\]"#).expect("RE_CLIPS_IDS"));
static RE_VID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z0-9]{11}").expect("RE_VID"));
fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(8))
            .user_agent(UA)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

// ─────────────────── 号池接入字段（服务端下发） ───────────────────

/// 连接号池要用到的「关键字段」。
///
/// 解析动作本身仍然在客户端执行，这里只把会变的东西（域名、路径、UA、密钥…）
/// 挪到服务端：以后换号池、换域名、上游 DNS 出问题，改服务端这一份即可，
/// 客户端不发版也能恢复。
#[derive(Clone, Debug)]
struct PoolConf {
    base: String,
    page_path: String,
    api_path: String,
    ua: String,
    referer: String,
    form_post: bool,
    aes_key: String,
    aes_iv: String,
    time_re: String,
    key_re: String,
}

impl Default for PoolConf {
    /// 内置的就是当前正在用的那套，服务端拿不到时功能照旧。
    fn default() -> Self {
        Self {
            base: "https://api-api.789jiexi.net".into(),
            page_path: "/jiexi.php".into(),
            api_path: "/api.php".into(),
            ua: UA.into(),
            referer: "https://jx.m3u8.tv/".into(),
            form_post: true,
            aes_key: "ARTPLAYERliUlanG".into(),
            aes_iv: "ArtplayerliUlanG".into(),
            time_re: r#""time"\s*:\s*"(\d+)""#.into(),
            key_re: r#""key"\s*:\s*"([0-9a-fA-F]+)""#.into(),
        }
    }
}

impl PoolConf {
    /// 一行打印当前生效的号池字段 —— 日志里直接核对「拼图」有没有拼错。
    fn brief(&self) -> String {
        format!(
            "base={} pagePath={} apiPath={} post={} referer={} ua={} keyLen={} ivLen={} timeRe={} keyRe={}",
            self.base,
            self.page_path,
            self.api_path,
            if self.form_post { "form" } else { "json" },
            self.referer,
            self.ua.chars().take(60).collect::<String>(),
            self.aes_key.len(),
            self.aes_iv.len(),
            self.time_re,
            self.key_re
        )
    }
}

/// 号池接入字段全部内置在客户端，不请求任何服务端。
/// 每次解析打一行，日志里能直接核对这次用的是哪套域名/路径/UA/正则。
fn pool_conf() -> PoolConf {
    let c = PoolConf::default();
    diag::log("txvip", &format!("config 内置常量 → {}", c.brief()));
    c
}

/// 只接管腾讯视频播放页，别把整个浏览器都架上代理。
pub fn should_handle(url: &str) -> bool {
    RE_PAGE.is_match(url)
}

/// 交给窗口的 `initialization_script`：返回 (hls_js, ui_js)。
/// hls 必须**先**注册，UI 脚本里才拿得到 `window.Hls`。
pub fn init_scripts(port: u16) -> (&'static str, String) {
    (HLS_JS, UI_JS.replace("__PORT__", &port.to_string()))
}

/// 播放页 HTML：桌面端由工具栏服务下发，安卓端由本代理自己下发。
pub const PLAYER_HTML: &str = include_str!("../assets/player.html");

/// 播放页里的 `<script src="/hls.js">` 用这份脚本。
pub fn hls_js() -> &'static str {
    HLS_JS
}

/// 安卓端注入脚本：没有多标签浏览器，点了直接在当前 WebView 跳到本地播放页。
///
/// 不看 `document.cookie`：腾讯这条链路只需要播放地址，登录态不影响解析结果。
#[cfg(not(desktop))]
pub fn android_script(port: u16) -> String {
    ANDROID_UI_JS.replace("__PORT__", &port.to_string())
}

// ─────────────────────────── 回环代理 ───────────────────────────

/// 起代理并返回端口；重复调用返回同一个端口。
#[cfg(desktop)]
pub fn ensure_server(app: tauri::AppHandle) -> Result<u16> {
    let _ = APP.set(app);
    ensure_port()
}

/// 只起回环代理、不记 AppHandle 的版本。
///
/// 安卓端没有多标签浏览器，播放页由这个代理自己下发（见 `/player`），
/// 点开播放不需要 AppHandle；桌面端仍然走 `ensure_server` 记下句柄。
pub fn ensure_port() -> Result<u16> {
    ensure_server_impl()
}

/// 不依赖 AppHandle 的版本，测试和已经 set 过 APP 的场景用。
fn ensure_server_impl() -> Result<u16> {
    if let Some(p) = PORT.get() {
        return Ok(*p);
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| AppError::Platform(format!("本地代理起不来: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Platform(format!("本地代理地址: {e}")))?
        .port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || serve(stream));
        }
    });
    let _ = PORT.set(port);
    Ok(port)
}

fn serve(mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(60)));
    let mut buf = vec![0u8; 8192];
    let n = match s.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    let line = head.lines().next().unwrap_or("");
    let mut it = line.split_whitespace();
    let method = it.next().unwrap_or("");
    let path = it.next().unwrap_or("/");

    if method == "OPTIONS" {
        let _ = reply(&mut s, "204 No Content", "text/plain; charset=utf-8", b"");
        return;
    }
    if path == "/ping" {
        let _ = reply(&mut s, "200 OK", "text/plain; charset=utf-8", b"pong");
        return;
    }

    let rest = path.trim_start_matches('/');
    let rest = rest.split('?').next().unwrap_or("");
    // `/j/...?fresh=1`、`/m/...?fresh=1`：播放器点「重试」时强制绕过已校验流
    let fresh = path
        .split_once('?')
        .map(|(_, q)| q.split('&').any(|p| p == "fresh=1"))
        .unwrap_or(false);
    let (kind, arg) = match rest.split_once('/') {
        Some((k, a)) => (k, a),
        // 没有第二段（如 `/open?u=...`）时整段就是 kind，否则这里会退化成空串
        None => (rest, ""),
    };

    match kind {
        // 播放页与 hls.js 由代理自己下发：安卓端没有工具栏服务，
        // 播放器只能用同一个回环端口取页面和脚本。
        "player" => {
            let _ = reply(&mut s, "200 OK", "text/html; charset=utf-8", PLAYER_HTML.as_bytes());
        }
        "hls.js" => {
            let _ = reply(&mut s, "200 OK", "application/javascript; charset=utf-8", HLS_JS.as_bytes());
        }
        "open" => {
            #[cfg(desktop)]
            {
                // 页面里点「青签直通播放」→ 新开一个标签跑本地播放器，原页面原样留着
                let q = path.split_once('?').map(|x| x.1).unwrap_or("");
                let mut page = String::new();
                for pair in q.split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        if k == "u" {
                            page = URL_SAFE_NO_PAD
                                .decode(v)
                                .ok()
                                .and_then(|b| String::from_utf8(b).ok())
                                .unwrap_or_default();
                        }
                    }
                }
                let ok = !page.is_empty()
                    && APP
                        .get()
                        .map(|app| crate::browser::open_player(app, &page).is_ok())
                        .unwrap_or(false);
                let body = if ok {
                    r#"{"ok":true}"#
                } else {
                    r#"{"ok":false,"err":"没能打开播放标签"}"#
                };
                let _ = reply(&mut s, "200 OK", "application/json", body.as_bytes());
            }
            #[cfg(not(desktop))]
            {
                // 安卓端的注入脚本直接跳 `/player`，不会走这条路由；
                // 真被调用也明确说明，不伪装成功
                let _ = reply(
                    &mut s,
                    "200 OK",
                    "application/json",
                    r#"{"ok":false,"err":"安卓端请直接进入播放页"}"#.as_bytes(),
                );
            }
        }
        "j" => json_reply(&mut s, resolve_endpoint(arg, fresh)),
        "m" => match rt().block_on(playlist_endpoint(arg, fresh)) {
            Ok(text) => {
                let _ = reply(
                    &mut s,
                    "200 OK",
                    "application/vnd.apple.mpegurl",
                    text.as_bytes(),
                );
            }
            Err(e) => {
                let _ = reply(
                    &mut s,
                    "502 Bad Gateway",
                    "text/plain; charset=utf-8",
                    e.to_string().as_bytes(),
                );
            }
        },
        "s" => match rt().block_on(segment_endpoint(arg)) {
            Ok(bytes) => {
                let _ = reply(&mut s, "200 OK", "video/mp2t", &bytes);
            }
            Err(e) => {
                let _ = reply(
                    &mut s,
                    "502 Bad Gateway",
                    "text/plain; charset=utf-8",
                    e.to_string().as_bytes(),
                );
            }
        },
        "e" => json_reply(&mut s, episodes_endpoint(arg)),
        // 播放器页把自身状态回传一份，落到同一个日志文件里 ——
        // 「页面里到底发生了什么」不用再靠 CDP 去读，直接看日志。
        "g" => {
            let msg = decode_arg(arg).unwrap_or_else(|_| "(bad arg)".to_string());
            diag::log("player", &msg);
            json_reply(&mut s, serde_json::json!({"ok": true}));
        }
        _ => {
            let _ = reply(
                &mut s,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"no route",
            );
        }
    }
}

fn json_reply(s: &mut TcpStream, v: serde_json::Value) {
    let body = v.to_string();
    let _ = reply(s, "200 OK", "application/json; charset=utf-8", body.as_bytes());
}

fn reply(s: &mut TcpStream, code: &str, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code}\r\n\
         Content-Type: {ctype}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: *\r\n\
         Access-Control-Allow-Methods: GET, OPTIONS\r\n\
         Access-Control-Expose-Headers: *\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    let _ = s.flush();
    Ok(())
}

fn decode_arg(arg: &str) -> Result<String> {
    let raw = URL_SAFE_NO_PAD
        .decode(arg.trim_end_matches('/'))
        .map_err(|e| AppError::Api(format!("参数解码: {e}")))?;
    String::from_utf8(raw).map_err(|e| AppError::Api(format!("参数编码: {e}")))
}

fn encode_arg(v: &str) -> String {
    URL_SAFE_NO_PAD.encode(v.as_bytes())
}

/// 上游只发试看流时通常 3–4 分钟，短于这个值就当「只有试看」。
const TRIAL_SEC: f64 = 300.0;

/// 抽到试看 / 解析失败时的换号次数与间隔。
const RESOLVE_ATTEMPTS: u32 = 6;
const ATTEMPT_GAP: Duration = Duration::from_millis(600);
/// 单次解析的总时间预算：超过就不再换号，避免播放器长时间转圈。
const RESOLVE_BUDGET: Duration = Duration::from_secs(45);

/// 已校验流的保留时长与条数上限（切集时旧条目自动淘汰）。
const PINNED_TTL: Duration = Duration::from_secs(30 * 60);
const PINNED_MAX: usize = 8;

/// 一次通过「完整正片」校验的播放流。
///
/// 关键点：`/j/` 校验通过后把这份文本钉住，`/m/` 直接回它。
/// 如果 `/m/` 再解析一次，就是重新抽号，可能又抽到试看——那「取消回退」等于没做。
#[derive(Clone, Debug)]
struct Pinned {
    title: String,
    /// 已经改写成 `/s/...` 的 playlist 文本
    pl: String,
    upstream: String,
    seg: usize,
    sec: f64,
    at: Instant,
}

static PINNED: LazyLock<Mutex<HashMap<String, Pinned>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn pinned_get(page: &str) -> Option<Pinned> {
    let mut map = PINNED.lock().unwrap_or_else(|e| e.into_inner());
    match map.get(page) {
        Some(p) if p.at.elapsed() < PINNED_TTL => Some(p.clone()),
        Some(_) => {
            map.remove(page);
            None
        }
        None => None,
    }
}

fn pinned_put(page: &str, p: Pinned) {
    let mut map = PINNED.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.at.elapsed() < PINNED_TTL);
    if !map.contains_key(page) && map.len() >= PINNED_MAX {
        if let Some(old) = map.iter().min_by_key(|(_, v)| v.at).map(|(k, _)| k.clone()) {
            map.remove(&old);
        }
    }
    map.insert(page.to_string(), p);
}

static RE_DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(?:duration|videoDuration|td)"\s*:\s*"?(\d{1,7})"?"#).expect("RE_DURATION")
});

/// 播放页声明的总时长（秒）。
///
/// 只用于一件事：避免把「本身就是几分钟的花絮/短剧」误判成试看。
/// 页面里可能还有广告等更短的时长字段，取最大值更接近正片长度。
async fn expected_duration(page: &str) -> Option<f64> {
    let html = client()
        .get(page)
        .header("User-Agent", UA)
        .header("Referer", "https://v.qq.com/")
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    let mut best = 0.0f64;
    for c in RE_DURATION.captures_iter(&html) {
        let Ok(raw) = c[1].parse::<f64>() else {
            continue;
        };
        // 毫秒级字段（如 2700000）折算成秒
        let sec = if raw > 100_000.0 { raw / 1000.0 } else { raw };
        if sec > best {
            best = sec;
        }
    }
    if best > 0.0 {
        diag::log("txvip", &format!("播放页声明时长 {best:.0} 秒"));
        Some(best)
    } else {
        None
    }
}

/// 统计 playlist 的段数与总时长 —— 判断拿到全片还是试看的唯一可靠依据。
fn playlist_stats(pl: &str) -> (usize, f64) {
    let mut n = 0usize;
    let mut total = 0.0f64;
    for line in pl.lines() {
        if let Some(rest) = line.trim().strip_prefix("#EXTINF:") {
            n += 1;
            total += rest
                .split(',')
                .next()
                .unwrap_or("0")
                .trim()
                .parse::<f64>()
                .unwrap_or(0.0);
        }
    }
    (n, total)
}

/// `/j/<b64u(page)>` → `{ok, title, hls, seg, sec, cached}`
///
/// 只有通过「完整正片」校验的流才会返回；抽到试看会被当成「这个号没权限」，
/// 换号重来。校验通过的流同时钉进 `PINNED`，播放时 `/m/` 直接复用同一条。
fn resolve_endpoint(arg: &str, fresh: bool) -> serde_json::Value {
    let Ok(page) = decode_arg(arg) else {
        return serde_json::json!({"ok": false, "err": "bad arg"});
    };
    if !fresh {
        if let Some(p) = pinned_get(&page) {
            let host = p
                .upstream
                .split("://")
                .nth(1)
                .and_then(|s| s.split('/').next())
                .unwrap_or("?");
            diag::log(
                "txvip",
                &format!(
                    "解析命中已校验流（host={host}）：{} 段 / {:.0} 秒，不重新抽号",
                    p.seg, p.sec
                ),
            );
            return ok_json(&page, &p, true);
        }
    }
    match rt().block_on(resolve_checked(&page)) {
        Ok((title, pl, upstream, seg, sec)) => {
            let p = Pinned {
                title: title.clone(),
                pl,
                upstream,
                seg,
                sec,
                at: Instant::now(),
            };
            pinned_put(&page, p.clone());
            diag::log(
                "txvip",
                &format!(
                    "解析《{}》{seg} 段 / {sec:.0} 秒 / {:.1} 分",
                    title,
                    sec / 60.0
                ),
            );
            ok_json(&page, &p, false)
        }
        Err(e) => {
            diag::log("txvip", &format!("解析失败: {e}"));
            serde_json::json!({"ok": false, "err": e.to_string()})
        }
    }
}

fn ok_json(page: &str, p: &Pinned, cached: bool) -> serde_json::Value {
    // 流地址必须是绝对地址。
    //
    // 播放页由工具栏服务开在 **UI 端口**（`/player?p=<流端口>`），流却由本模块的
    // 回环代理提供；给相对路径 `/m/...` 会被浏览器解析到 UI 端口上，
    // 那边没有这条路由 → hls.js 报 `manifestLoadError`（2026-11-27 的失效）。
    let port = PORT.get().copied().unwrap_or(0);
    serde_json::json!({
        "ok": true,
        "title": p.title,
        "hls": format!("http://127.0.0.1:{port}/m/{}", encode_arg(page)),
        "seg": p.seg,
        "sec": p.sec.round() as i64,
        "trial": false,
        "cached": cached,
    })
}

/// `/m/<b64u(page)>` → 已把分片地址改写成 `/s/...` 的 playlist 文本
///
/// 命中 `PINNED` 时直接返回同一份文本：不重新解析、不重新抽号，
/// 保证「`/j/` 校验的是哪条流，播的就是哪条流」。
async fn playlist_endpoint(arg: &str, fresh: bool) -> Result<String> {
    let page = decode_arg(arg)?;
    if !fresh {
        if let Some(p) = pinned_get(&page) {
            diag::log("txvip", "playlist 命中已校验流，直接返回");
            return Ok(p.pl);
        }
    }
    let started = Instant::now();
    let (title, pl, upstream, seg, sec) = resolve_checked(&page).await?;
    pinned_put(
        &page,
        Pinned {
            title,
            pl: pl.clone(),
            upstream,
            seg,
            sec,
            at: Instant::now(),
        },
    );
    diag::log(
        "txvip",
        &format!(
            "playlist {seg} 段 / {sec:.0} 秒 / {:.1} 分，耗时 {} ms",
            sec / 60.0,
            started.elapsed().as_millis()
        ),
    );
    Ok(pl)
}

/// `/s/<b64u(abs url)>` → 裸分片字节（已剥掉 PNG 伪装头）
async fn segment_endpoint(arg: &str) -> Result<Vec<u8>> {
    let url = decode_arg(arg)?;
    download(&url).await
}

/// `/e/<b64u(page)>` → `{ok, cid, vids}`
fn episodes_endpoint(arg: &str) -> serde_json::Value {
    let Ok(page) = decode_arg(arg) else {
        return serde_json::json!({"ok": false, "err": "bad arg"});
    };
    let Some(cid) = cid_of(&page) else {
        return serde_json::json!({"ok": false, "err": "no cid"});
    };
    match rt().block_on(episodes(&cid)) {
        Ok(vids) => serde_json::json!({"ok": true, "cid": cid, "vids": vids}),
        Err(e) => serde_json::json!({"ok": false, "err": e.to_string()}),
    }
}

// ─────────────────────────── 解析链 ───────────────────────────

/// 单次解析：播放页 → (片名, 上游 m3u8)。
///
/// 解析全程在客户端完成（解析页取 time/key → 换密文 → AES 解密），号池参数是编译进
/// 客户端的常量，不依赖任何服务端。失败重试由外层的 [`resolve`] 负责。
async fn resolve_once(page: &str, conf: &PoolConf) -> Result<(String, String)> {
    // ① 解析页里取 time / key
    let page_url = format!(
        "{}{}?url={}",
        conf.base,
        conf.page_path,
        urlencoding::encode(page)
    );
    let html = client()
        .get(&page_url)
        .header("User-Agent", conf.ua.as_str())
        .header("Referer", conf.referer.as_str())
        .send()
        .await
        .map_err(|e| AppError::Http(format!("解析页: {e}")))?
        .text()
        .await
        .map_err(|e| AppError::Http(format!("解析页响应: {e}")))?;

    let take = |pat: &str, what: &str| -> Result<String> {
        let re = Regex::new(pat)
            .map_err(|e| AppError::Api(format!("服务端下发的 {what} 正则无效: {e}")))?;
        re.captures(&html)
            .map(|c| c[1].to_string())
            .ok_or_else(|| AppError::Api(format!("解析页里没有下发 {what}（{} 字节）", html.len())))
    };
    let time = take(&conf.time_re, "time")?;
    let key = take(&conf.key_re, "key")?;
    diag::log(
        "txvip",
        &format!(
            "① GET {page_url} → {} 字节，UA={} Referer={}，time={time} key={key}",
            html.len(),
            conf.ua.chars().take(40).collect::<String>(),
            conf.referer
        ),
    );

    // ② 换密文。号池前置的 WAF 只认表单编码，发 JSON 会被直接回 404。
    let api_url = format!("{}{}", conf.base, conf.api_path);
    let (ctype, body) = if conf.form_post {
        (
            "application/x-www-form-urlencoded",
            format!(
                "url={}&time={}&key={}",
                urlencoding::encode(page),
                urlencoding::encode(&time),
                urlencoding::encode(&key)
            ),
        )
    } else {
        (
            "application/json",
            serde_json::json!({"url": page, "time": time, "key": key}).to_string(),
        )
    };
    diag::log(
        "txvip",
        &format!("② POST {api_url} ctype={ctype} body={body}"),
    );
    let text = client()
        .post(&api_url)
        .header("Content-Type", ctype)
        .header("User-Agent", conf.ua.as_str())
        .header("Referer", conf.referer.as_str())
        .body(body)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("解析接口: {e}")))?
        .text()
        .await
        .map_err(|e| AppError::Http(format!("解析接口响应: {e}")))?;
    diag::log(
        "txvip",
        &format!(
            "② 响应 {} 字节: {}",
            text.len(),
            text.chars().take(300).collect::<String>()
        ),
    );

    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| AppError::Api(format!("解析接口返回非 JSON（{} 字节）", text.len())))?;
    if v.get("code").and_then(|c| c.as_i64()) != Some(200) {
        let msg = v.get("msg").and_then(|m| m.as_str()).unwrap_or("未知");
        diag::log("txvip", &format!("② 解析站拒绝: {msg}"));
        return Err(AppError::Api(format!("解析站: {msg}")));
    }
    diag::log("txvip", "② 解析站返回 code=200，开始解密");
    let cipher = v
        .get("url")
        .and_then(|u| u.as_str())
        .ok_or_else(|| AppError::Api("解析站没有返回地址".into()))?;
    let title = v
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("腾讯视频")
        .to_string();

    // ③ base64 → AES-128-CBC → 去 PKCS7
    if conf.aes_key.len() != 16 || conf.aes_iv.len() != 16 {
        return Err(AppError::Api(
            "服务端下发的 AES key/iv 长度不是 16 字节".into(),
        ));
    }
    let raw = STANDARD
        .decode(cipher.trim())
        .map_err(|e| AppError::Api(format!("密文解码: {e}")))?;
    let plain = cbc::Decryptor::<aes::Aes128>::new(
        conf.aes_key.as_bytes().into(),
        conf.aes_iv.as_bytes().into(),
    )
    .decrypt_padded_vec_mut::<Pkcs7>(&raw)
    .map_err(|_| AppError::Api("解密失败（密钥或 IV 已变）".into()))?;
    let m3u8 = String::from_utf8_lossy(&plain).trim().to_string();
    if !m3u8.starts_with("http") {
        let head: String = m3u8.chars().take(80).collect();
        return Err(AppError::Api(format!("解出来的不是播放地址: {head}")));
    }
    let host = m3u8
        .split("://")
        .nth(1)
        .and_then(|s| s.split('/').next())
        .unwrap_or("?");
    diag::log(
        "txvip",
        &format!(
            "③ 密文 {} 字节 → 解密得 {m3u8}（host={host}），title={title}",
            cipher.len()
        ),
    );
    Ok((title, m3u8))
}

/// 解析到「完整正片」为止。
///
/// 号池每次取号都不同（会员等级、Cookie 新鲜度、是否被风控都随号而变）：
/// 轮到一个没权限的号时，解析站要么回错误，要么回一条 3–4 分钟的试看流。
/// 两种情况都算「这个号不能用」，整条重来——重来会重新走 ① 拿新的 time/key，
/// 等于换号，而不是攥着同一把钥匙反复敲门。
///
/// 判定依据是 playlist 的实际时长：试看固定几分钟，正片几十分钟；
/// 只有播放页声明「视频本身就只有几分钟」且实际秒数接近时才接受短流。
async fn resolve_checked(page: &str) -> Result<(String, String, String, usize, f64)> {
    let conf = pool_conf();
    let port = *PORT.get().unwrap_or(&0);
    let deadline = Instant::now() + RESOLVE_BUDGET;
    let mut expected: Option<f64> = None;
    let mut expected_fetched = false;
    let mut last_err: Option<AppError> = None;
    let mut saw_trial = false;

    for attempt in 1..=RESOLVE_ATTEMPTS {
        if attempt > 1 {
            if Instant::now() >= deadline {
                diag::log("txvip", "换号超出时间预算，停止尝试");
                break;
            }
            diag::log("txvip", &format!("⟳ 换号重试 {attempt}/{RESOLVE_ATTEMPTS}"));
            tokio::time::sleep(ATTEMPT_GAP).await;
        }
        let (title, upstream) = match resolve_once(page, &conf).await {
            Ok(v) => v,
            Err(e) => {
                diag::log(
                    "txvip",
                    &format!("✗ 第 {attempt}/{RESOLVE_ATTEMPTS} 次解析失败: {e}"),
                );
                last_err = Some(e);
                continue;
            }
        };
        let pl = match proxied_playlist(&upstream, port).await {
            Ok(p) => p,
            Err(e) => {
                diag::log(
                    "txvip",
                    &format!("✗ 第 {attempt}/{RESOLVE_ATTEMPTS} 次取流失败: {e}"),
                );
                last_err = Some(e);
                continue;
            }
        };
        let (seg, sec) = playlist_stats(&pl);
        // sec == 0：主清单或解析不出 EXTINF，无法判断，交给播放器；不当作试看
        if sec <= 0.0 || sec >= TRIAL_SEC {
            diag::log(
                "txvip",
                &format!(
                    "✓ 第 {attempt}/{RESOLVE_ATTEMPTS} 次：{seg} 段 / {sec:.0} 秒 / {:.1} 分，采用",
                    sec / 60.0
                ),
            );
            return Ok((title, pl, upstream, seg, sec));
        }
        // 短流：先确认视频本身是不是就只有几分钟（花絮/短剧），避免误判成试看。
        // 只查一次；查不到就按 300 秒规则走，不再重复请求页面。
        if !expected_fetched {
            expected_fetched = true;
            expected = expected_duration(page).await;
        }
        if let Some(exp) = expected {
            if sec >= exp * 0.85 {
                diag::log(
                    "txvip",
                    &format!(
                        "✓ 第 {attempt} 次：视频本身约 {exp:.0} 秒，{sec:.0} 秒即完整，采用"
                    ),
                );
                return Ok((title, pl, upstream, seg, sec));
            }
        }
        saw_trial = true;
        diag::log(
            "txvip",
            &format!("✗ 第 {attempt}/{RESOLVE_ATTEMPTS} 次：只有 {sec:.0} 秒（试看）→ 换号"),
        );
    }

    if saw_trial {
        return Err(AppError::Api(format!(
            "号池暂时没有可用会员账号（已换 {RESOLVE_ATTEMPTS} 个）"
        )));
    }
    Err(last_err.unwrap_or_else(|| AppError::Api("解析失败".into())))
}

fn cid_of(page: &str) -> Option<String> {
    RE_CID.captures(page).map(|c| c[1].to_string())
}

/// 剧集列表：float_vinfo2 是 GBK 编码，正片 vid = video_ids 减去 clips_ids。
async fn episodes(cid: &str) -> Result<Vec<String>> {
    let url = format!("https://node.video.qq.com/x/api/float_vinfo2?cid={cid}");
    let bytes = client()
        .get(&url)
        .header("Referer", "https://v.qq.com/")
        .send()
        .await
        .map_err(|e| AppError::Http(format!("剧集接口: {e}")))?
        .bytes()
        .await
        .map_err(|e| AppError::Http(format!("剧集响应: {e}")))?;
    let text = encoding_rs::GBK.decode(&bytes).0.into_owned();

    let all = vids_in(&text, &RE_VIDEO_IDS);
    if all.is_empty() {
        return Err(AppError::Api("没取到剧集列表".into()));
    }
    let clips: HashSet<String> = vids_in(&text, &RE_CLIPS_IDS).into_iter().collect();
    let main: Vec<String> = all.iter().filter(|v| !clips.contains(*v)).cloned().collect();
    Ok(if main.is_empty() { all } else { main })
}

fn vids_in(text: &str, re: &Regex) -> Vec<String> {
    let Some(c) = re.captures(text) else {
        return Vec::new();
    };
    RE_VID
        .find_iter(&c[1])
        .map(|m| m.as_str().to_string())
        .collect()
}

// ─────────────────────────── 分片 ───────────────────────────

/// 拉上游 playlist 并把每条分片改写成回环地址。
/// 分片请求不能带 Referer（带了就是 403），`client()` 默认不带，正好。
async fn proxied_playlist(upstream: &str, port: u16) -> Result<String> {
    let txt = client()
        .get(upstream)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("playlist: {e}")))?
        .text()
        .await
        .map_err(|e| AppError::Http(format!("playlist 响应: {e}")))?;
    if !txt.contains("#EXTM3U") {
        return Err(AppError::Api("上游返回的不是 m3u8（多半已过期）".into()));
    }
    let base = url::Url::parse(upstream).map_err(|e| AppError::Api(format!("m3u8 地址: {e}")))?;
    let prefix = format!("http://127.0.0.1:{port}/s/");

    let mut out = String::with_capacity(txt.len() * 2);
    for line in txt.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let abs = base
            .join(t)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| t.to_string());
        out.push_str(&prefix);
        out.push_str(&encode_arg(&abs));
        out.push('\n');
    }
    Ok(out)
}

async fn download(url: &str) -> Result<Vec<u8>> {
    let r = client()
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("分片: {e}")))?;
    if !r.status().is_success() {
        return Err(AppError::Http(format!("分片 HTTP {}", r.status())));
    }
    let bytes = r
        .bytes()
        .await
        .map_err(|e| AppError::Http(format!("分片正文: {e}")))?;
    Ok(strip_png(bytes.to_vec()))
}

/// 腾讯的分片是「1×1 PNG 伪装 + 裸 TS」：PNG chunk 到 IEND 结束，其后才是
/// 188 字节对齐的 TS。剥掉 PNG 头剩下的就是合法 ts。
fn strip_png(mut b: Vec<u8>) -> Vec<u8> {
    if b.first() == Some(&0x47) {
        return b;
    }
    if let Some(end) = find_iend(&b) {
        b.drain(..end);
    }
    b
}

fn find_iend(b: &[u8]) -> Option<usize> {
    const MARK: &[u8] = b"IEND\xaeB`\x82";
    b.windows(MARK.len())
        .position(|w| w == MARK)
        .map(|p| p + MARK.len())
}

// ─────────────────────────── 注入脚本 ───────────────────────────

const HLS_JS: &str = include_str!("../assets/hls.min.js");

const UI_JS: &str = r##"// 只在腾讯视频的播放页挂一颗悬浮按钮：不遮挡页面，点一下才在新标签里跑直通播放器。
// 原来那套「进页面就全屏覆盖」会盖住站点自己的头部和控制条，用户点啥都点在覆盖层上。
(function () {
  if (window.__txvipBar) return;
  if (window.top !== window) return;
  if (!/^https?:\/\/v\.qq\.com\/x\/(cover|page)\//i.test(location.href)) return;
  window.__txvipBar = 1;
  var PORT = __PORT__;
  var BASE = "http://127.0.0.1:" + PORT;

  function b64u(s) {
    var raw = unescape(encodeURIComponent(s));
    return btoa(raw).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function mount() {
    if (!document.body) return;
    var old = document.getElementById("txvip-fab");
    if (old) {
      if (old.parentNode !== document.documentElement) document.documentElement.appendChild(old);
      return;
    }
    var d = document.createElement("div");
    d.id = "txvip-fab";
    d.textContent = "\u25B6 青签直通播放";
    d.style.cssText = [
      "position:fixed", "right:20px", "bottom:112px", "z-index:2147483647",
      "padding:10px 16px", "border-radius:999px",
      "background:linear-gradient(135deg,#12b26a,#0a7d46)",
      "color:#fff", "font:600 13px/1 system-ui,-apple-system,sans-serif",
      "box-shadow:0 8px 22px -8px rgba(0,0,0,.85)",
      "cursor:pointer", "user-select:none", "white-space:nowrap",
      "transition:transform .15s"
    ].join(";");
    d.addEventListener("mouseenter", function () { d.style.transform = "translateY(-1px)"; });
    d.addEventListener("mouseleave", function () { d.style.transform = ""; });
    d.onclick = function () {
      if (d.dataset.busy === "1") return;
      d.dataset.busy = "1";
      d.textContent = "解析中…";
      fetch(BASE + "/open?u=" + b64u(location.href))
        .then(function (r) { return r.json(); })
        .then(function (j) {
          d.textContent = j && j.ok ? "已在新标签打开" : ("失败：" + ((j && j.err) || "未知"));
        })
        .catch(function (e) { d.textContent = "失败：" + e.message; })
        .then(function () {
          setTimeout(function () {
            d.textContent = "\u25B6 青签直通播放";
            d.dataset.busy = "0";
          }, 2200);
        });
    };
    document.documentElement.appendChild(d);
  }

  if (document.body) mount();
  else document.addEventListener("DOMContentLoaded", mount, { once: true });
  // 站内切集是 pushState，文档不重新加载，这里补挂
  setInterval(function () {
    if (!/^https?:\/\/v\.qq\.com\/x\/(cover|page)\//i.test(location.href)) return;
    mount();
  }, 1500);
})();
"##;

// ─────────────────────────── 安卓注入脚本 ───────────────────────────

/// 与桌面端同一颗悬浮按钮，区别只在点击后的去向：
/// 桌面开新标签，安卓直接在当前 WebView 跳到 `/player`（返回键退回原页面）。
#[cfg(not(desktop))]
const ANDROID_UI_JS: &str = r##"// 腾讯视频播放页：右下角「青签直通播放」，点了在当前 WebView 里进本地播放器
(function () {
  if (window.__txvipBar) return;
  if (window.top !== window) return;
  if (!/^https?:\/\/v\.qq\.com\/x\/(cover|page)\//i.test(location.href)) return;
  window.__txvipBar = 1;
  var PORT = __PORT__;
  var BASE = "http://127.0.0.1:" + PORT;

  function b64u(s) {
    var raw = unescape(encodeURIComponent(s));
    return btoa(raw).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function mount() {
    if (!document.body) return;
    if (document.getElementById("txvip-fab")) return;
    var d = document.createElement("div");
    d.id = "txvip-fab";
    d.textContent = "\u25B6 青签直通播放";
    d.style.cssText = [
      "position:fixed", "right:20px", "bottom:112px", "z-index:2147483647",
      "padding:10px 16px", "border-radius:999px",
      "background:linear-gradient(135deg,#12b26a,#0a7d46)",
      "color:#fff", "font:600 13px/1 system-ui,-apple-system,sans-serif",
      "box-shadow:0 8px 22px -8px rgba(0,0,0,.85)",
      "cursor:pointer", "user-select:none", "white-space:nowrap"
    ].join(";");
    d.onclick = function () {
      if (d.dataset.busy === "1") return;
      d.dataset.busy = "1";
      d.textContent = "打开播放器…";
      location.href = BASE + "/player?p=" + PORT + "&u=" + b64u(location.href);
    };
    document.documentElement.appendChild(d);
  }

  if (document.body) mount();
  else document.addEventListener("DOMContentLoaded", mount, { once: true });
  // 站内切集是 pushState，文档不重新加载，这里补挂
  setInterval(function () {
    if (!/^https?:\/\/v\.qq\.com\/x\/(cover|page)\//i.test(location.href)) return;
    mount();
  }, 1500);
})();
"##;

// ─────────────────────────── 自测 ───────────────────────────
// `cargo test --lib txvip -- --ignored --nocapture` 会真联网走一遍解析链，
// 用来确认解析站/签名没变；离线只跑 png_strip / arg_roundtrip / local_server。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_strip_drops_fake_header() {
        let mut raw = b"\x89PNG\r\n\x1a\n".to_vec();
        raw.extend_from_slice(b"\x00\x00\x00\x0dIHDR");
        raw.extend_from_slice(b"padding-padding");
        raw.extend_from_slice(b"IEND\xaeB`\x82");
        raw.extend(std::iter::repeat(0x47u8).take(188 * 3));
        let out = strip_png(raw);
        assert_eq!(out.len(), 188 * 3);
        assert_eq!(out[0], 0x47);
    }

    #[test]
    fn arg_roundtrip() {
        let s = "https://v.qq.com/x/cover/mzc00200whsp9r6/w0047o2kopn.html?x=1&y=2";
        assert_eq!(decode_arg(&encode_arg(s)).unwrap(), s);
    }

    /// 播放页在 UI 端口、流在代理端口：`hls` 必须是绝对地址，
    /// 相对路径会被解析到 UI 端口而 404（manifestLoadError）
    #[test]
    fn ok_json_returns_absolute_stream_url() {
        let port = ensure_server_impl().expect("server");
        let p = Pinned {
            title: "t".into(),
            pl: String::new(),
            upstream: String::new(),
            seg: 1,
            sec: 60.0,
            at: Instant::now(),
        };
        let v = ok_json("https://v.qq.com/x/cover/abc/def.html", &p, false);
        let hls = v["hls"].as_str().expect("hls");
        assert_eq!(hls, format!("http://127.0.0.1:{port}/m/{}", encode_arg("https://v.qq.com/x/cover/abc/def.html")));
    }

    #[test]
    fn page_match() {
        assert!(should_handle(
            "https://v.qq.com/x/cover/mzc00200whsp9r6/w0047o2kopn.html"
        ));
        assert!(should_handle("https://v.qq.com/x/page/a0047l69jnp.html"));
        assert!(!should_handle("https://v.qq.com/"));
        assert!(!should_handle("https://passport.chaoxing.com/login"));
    }

    fn http_get(port: u16, path: &str) -> (String, Vec<u8>) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(90))).ok();
        let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).expect("write");
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).expect("read");
        let split = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(buf.len());
        (
            String::from_utf8_lossy(&buf[..split]).to_string(),
            buf[split..].to_vec(),
        )
    }

    #[test]
    fn local_server_answers() {
        let port = ensure_server_impl().expect("server");
        let (head, body) = http_get(port, "/ping");
        assert!(head.contains("200 OK"), "{head}");
        assert_eq!(body, b"pong");
        let (head, body) = http_get(port, "/nope");
        assert!(head.contains("404"), "{head}");
        assert_eq!(body, b"no route");
    }

    #[test]
    #[ignore = "联网：走真实解析站，确认整条链还能用"]
    fn live_chain() {
        let port = ensure_server_impl().expect("server");
        let page = "https://v.qq.com/x/cover/mzc00200whsp9r6/w0047o2kopn.html";

        let (head, body) = http_get(port, &format!("/j/{}", encode_arg(page)));
        assert!(head.contains("200 OK"), "{head}");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
        println!("[/j] {v}");
        assert_eq!(v["ok"], serde_json::json!(true), "解析失败");

        let (head, body) = http_get(port, &format!("/m/{}", encode_arg(page)));
        assert!(head.contains("200 OK"), "{head}");
        let text = String::from_utf8_lossy(&body).to_string();
        assert!(text.contains("#EXTM3U"), "{}", &text[..text.len().min(200)]);
        assert!(text.contains("127.0.0.1"), "分片没被改写");
        let segs = text
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .count();
        println!("[/m] {segs} 段");

        let first = text
            .lines()
            .find(|l| l.starts_with("http"))
            .expect("first segment");
        let path = first.trim_start_matches(&format!("http://127.0.0.1:{port}"));
        let (head, body) = http_get(port, path);
        assert!(head.contains("200 OK"), "{head}");
        assert!(body.len() > 1000, "分片太短: {}", body.len());
        assert_eq!(body[0], 0x47, "分片首字节不是 TS sync");
        println!("[/s] {} 字节，首字节 0x47", body.len());

        let (head, body) = http_get(port, &format!("/e/{}", encode_arg(page)));
        assert!(head.contains("200 OK"), "{head}");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
        let n = v["vids"].as_array().map(|a| a.len()).unwrap_or(0);
        println!("[/e] cid={} 正片 {n} 集", v["cid"]);
        assert!(n >= 10, "剧集列表异常");
    }
}
