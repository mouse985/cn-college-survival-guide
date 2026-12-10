//! 哔哩哔哩番剧直通播放。
//!
//! 与 txvip（腾讯视频）完全独立：自己的回环端口、自己的路由、自己的注入脚本。
//! 链路：番剧播放页挂一颗悬浮按钮 → 点了新开一个标签跑本地播放器 →
//! 播放器向本模块的回环代理要地址，代理带 `Referer: bilibili.com` 去取流。
//!
//! 说明：B 站番剧的「限免 / 免费」集走官方 playurl 就能拿到整集 mp4；
//! 「会员」集免登录只给 3 分钟试看，接口层面拿不到后面的内容，界面上如实标注。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use regex::Regex;
use reqwest::header::HeaderValue;
use serde_json::{json, Value};

use crate::error::{AppError, Result};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
const REF: &str = "https://www.bilibili.com/";
const API_SEASON: &str = "https://api.bilibili.com/pgc/view/web/season";
const API_PLAY: &str = "https://api.bilibili.com/pgc/player/web/playurl";

static PORT: OnceLock<u16> = OnceLock::new();
#[cfg(desktop)]
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn rt() -> &'static tokio::runtime::Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("bilivip runtime")
    })
}

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(UA)
            .timeout(Duration::from_secs(30))
            .no_proxy()
            .build()
            .expect("bilivip client")
    })
}

/// 青签浏览器里 B 站域的 Cookie（`SESSDATA=...; bili_jct=...`），空表示未登录。
static COOKIE: OnceLock<Mutex<String>> = OnceLock::new();

fn cookie_cell() -> &'static Mutex<String> {
    COOKIE.get_or_init(|| Mutex::new(String::new()))
}

/// 点「青签直通播放」时由 `/bo` 路由写入。有登录态就按登录身份取流。
pub fn set_cookie(raw: String) {
    if let Ok(mut g) = cookie_cell().lock() {
        *g = raw;
    }
}

fn cookie_header() -> Option<HeaderValue> {
    let raw = cookie_cell().lock().ok()?.clone();
    if raw.is_empty() {
        return None;
    }
    HeaderValue::from_str(&raw).ok()
}

/// 真登录（不是 buvid3 那种匿名 Cookie）才有 SESSDATA。
fn logged_in() -> bool {
    cookie_cell()
        .lock()
        .map(|c| c.contains("SESSDATA="))
        .unwrap_or(false)
}

/// 播放页：`https://www.bilibili.com/bangumi/play/ep785535` 或 `.../play/ss28747`
static RE_PLAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^https?://(?:www\.)?bilibili\.com/bangumi/play/(ep\d+|ss\d+)").expect("RE_PLAY")
});

/// 播放页 SSR 注水里的 durl 条目：quality / length / size / url
static RE_DURL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#""quality":(\d+),"durl":\[\{"order":\d+,"length":(\d+),"size":(\d+),"url":"([^"]+)""#,
    )
    .expect("RE_DURL")
});
static RE_EP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)/bangumi/play/ep(\d+)").expect("RE_EP"));
static RE_SS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)/bangumi/play/ss(\d+)").expect("RE_SS"));

/// 只有 B 站番剧播放页才挂悬浮按钮。
pub fn should_handle(url: &str) -> bool {
    RE_PLAY.is_match(url)
}

#[cfg(desktop)]
pub fn ensure_server(app: tauri::AppHandle) -> Result<u16> {
    let _ = APP.set(app);
    ensure_port()
}

/// 只起回环代理、不记 AppHandle 的版本（安卓端不走 `/bo`，不需要句柄）。
pub fn ensure_port() -> Result<u16> {
    if let Some(p) = PORT.get() {
        return Ok(*p);
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| AppError::Platform(format!("B 站代理起不来: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Platform(format!("B 站代理地址: {e}")))?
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
    let mut buf = vec![0u8; 16384];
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
    if path == "/bping" {
        let _ = reply(&mut s, "200 OK", "text/plain; charset=utf-8", b"pong");
        return;
    }

    let rest = path.trim_start_matches('/');
    let rest = rest.split('?').next().unwrap_or("");
    let (kind, arg) = match rest.split_once('/') {
        Some((k, a)) => (k, a),
        None => (rest, ""),
    };

    match kind {
        // 播放页与 hls.js 由代理自己下发：安卓端没有工具栏服务，
        // 播放器只能用同一个回环端口取页面和脚本（腾讯那份实现是现成的）。
        "player" => {
            let _ = reply(
                &mut s,
                "200 OK",
                "text/html; charset=utf-8",
                crate::txvip::PLAYER_HTML.as_bytes(),
            );
        }
        "hls.js" => {
            let _ = reply(
                &mut s,
                "200 OK",
                "application/javascript; charset=utf-8",
                crate::txvip::hls_js().as_bytes(),
            );
        }
        // 页面里点「青签直通播放」→ 新开一个标签跑本地播放器
        "bo" => {
            #[cfg(desktop)]
            {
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
                // 抓一次青签浏览器里 B 站域的登录态：用户自己是大会员就按大会员取流，
                // 没登录就是匿名身份（会员集只有 3 分钟试看）。
                // 传 "bilibili" 而不是 "bilibili.com"：B 站会在 .bilibili.com 和
                // .bilibili.cn 两个域下发 SESSDATA，只匹配其中一个会漏掉登录态。
                let ck = crate::browser::active_cookie_header("bilibili");
                set_cookie(ck);
                let port = PORT.get().copied().unwrap_or(0);
                let ok = !page.is_empty()
                    && APP
                        .get()
                        .map(|app| crate::browser::open_player_at(app, &page, port).is_ok())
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
                // 安卓端注入脚本直接跳 `/player`，不会走这条
                let _ = reply(
                    &mut s,
                    "200 OK",
                    "application/json",
                    r#"{"ok":false,"err":"安卓端请直接进入播放页"}"#.as_bytes(),
                );
            }
        }
        // 手动注入登录态：/ski/<b64u("SESSDATA=xxx; bili_jct=yyy")>
        // 用于把别处（自己浏览器的 devtools）复制来的 Cookie 贴进来，
        // 或在青签浏览器登录不成功时做兜底。
        "ski" => {
            let raw = URL_SAFE_NO_PAD
                .decode(arg)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            let n = raw.len();
            set_cookie(raw);
            let body = format!(
                r#"{{"ok":{},"logged":{},"len":{n}}}"#,
                n > 0,
                logged_in()
            );
            let _ = reply(&mut s, "200 OK", "application/json", body.as_bytes());
        }
        // 播放页（player.html）统一走 /j 与 /m，端口不同所以不会和腾讯串
        "j" | "bj" => {
            let v = rt().block_on(info_endpoint(arg));
            let body = v.to_string();
            let _ = reply(&mut s, "200 OK", "application/json; charset=utf-8", body.as_bytes());
        }
        "m" | "bm" => proxy_media(&mut s, &head, arg),
        _ => {
            let _ = reply(&mut s, "404 Not Found", "text/plain; charset=utf-8", b"no route");
        }
    }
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
    let raw = arg.trim_end_matches('/');
    URL_SAFE_NO_PAD
        .decode(raw)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .ok_or_else(|| AppError::Platform("参数解不开".into()))
}

/// `/bj/<b64u(page)>` → 播放所需的一切（地址、标题、集列表、试看提示）。
/// 从 B 站的 title 里取集号：可能是 `96`，也可能是 `第96集`。
fn extract_no(raw: &str) -> u32 {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().unwrap_or(0)
}

/// 播放页 SSR 注水数据里带了全部清晰度档的 durl（1080P/720P/480P/360P），
/// 而匿名调 playurl 只会给 480P。这里从 HTML 里取 size 最大的那一档，
/// 让未登录也能拿到 1080P 试看（码率约 3.2 倍）。
async fn best_from_page(ep_id: i64) -> Option<(i64, i64, i64, String)> {
    let url = format!("https://www.bilibili.com/bangumi/play/ep{ep_id}");
    let mut rb = client().get(&url).header("Referer", REF);
    if let Some(ck) = cookie_header() {
        rb = rb.header("Cookie", ck);
    }
    let txt = rb.send().await.ok()?.text().await.ok()?;
    let mut best: Option<(i64, i64, i64, String)> = None;
    for c in RE_DURL.captures_iter(&txt) {
        let q = c[1].parse::<i64>().unwrap_or(0);
        let len = c[2].parse::<i64>().unwrap_or(0);
        let sz = c[3].parse::<i64>().unwrap_or(0);
        let u = c[4].to_string();
        if u.is_empty() {
            continue;
        }
        if best.as_ref().map(|b| sz > b.2).unwrap_or(true) {
            best = Some((q, len, sz, u));
        }
    }
    best
}

async fn info_endpoint(arg: &str) -> Value {
    let page = match decode_arg(arg) {
        Ok(p) => p,
        Err(e) => return json!({ "ok": false, "err": e.to_string() }),
    };
    match info(&page).await {
        Ok(v) => v,
        Err(e) => json!({ "ok": false, "err": e.to_string() }),
    }
}

async fn info(page: &str) -> Result<Value> {
    let ep_id = RE_EP.captures(page).map(|c| c[1].to_string());
    let ss_id = RE_SS.captures(page).map(|c| c[1].to_string());

    // 1) 拿季信息（标题 + 全部集）。season 接口两种参数都认：有季号用季号，只有 ep 号就用 ep 号。
    let season = match (&ss_id, &ep_id) {
        (Some(s), _) => fetch_season("season_id", s).await?,
        (None, Some(e)) => fetch_season("ep_id", e).await?,
        (None, None) => return Err(AppError::Platform("不是番剧播放页".into())),
    };

    let title = season
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("哔哩哔哩")
        .to_string();
    let eps = season
        .get("episodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let cur = eps
        .iter()
        .position(|e| {
            let id = e.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            ep_id.as_deref().map(|x| x == id.to_string()).unwrap_or(false)
        })
        .unwrap_or(0);

    let empty = serde_json::Map::new();
    let ep = eps.get(cur).and_then(|v| v.as_object()).unwrap_or(&empty);
    let cid = ep.get("cid").and_then(|v| v.as_i64()).unwrap_or(0);
    let ep_num = ep.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let badge = ep.get("badge").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let long_title = ep
        .get("long_title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let no = ep
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if ep_num == 0 || cid == 0 {
        return Err(AppError::Platform("这一集没有播放地址".into()));
    }

    // 2) 取播放地址（fnval=1 直接给 mp4，浏览器原生能播）
    //    限免/免费是单段整集；会员账号登录后这里是多段，按顺序接起来播。
    let play = fetch_playurl(ep_num, cid).await?;
    let durl = play
        .get("durl")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut segs: Vec<String> = Vec::new();
    for seg in &durl {
        if let Some(u) = seg.get("url").and_then(|v| v.as_str()) {
            if !u.is_empty() {
                segs.push(format!("/bm/{}", URL_SAFE_NO_PAD.encode(u.as_bytes())));
            }
        }
    }
    let url = segs.first().cloned().unwrap_or_default();
    if url.is_empty() {
        return Err(AppError::Platform("拿不到播放地址（可能需要大会员）".into()));
    }
    let mut url = url;
    let mut size: i64 = durl
        .iter()
        .filter_map(|s| s.get("size").and_then(|v| v.as_i64()))
        .sum();
    let mut quality = play.get("quality").and_then(|v| v.as_i64()).unwrap_or(0);

    // 匿名 playurl 只给 480P；播放页 SSR 注水里带了 1080P，换成最高档
    if let Some((hq, _hlen, hsz, hurl)) = best_from_page(ep_num).await {
        if hsz > size {
            quality = hq;
            size = hsz;
            let one = format!("/bm/{}", URL_SAFE_NO_PAD.encode(hurl.as_bytes()));
            url = one.clone();
            segs = vec![one];
        }
    }

    // 3) 集列表给播放页做上一集/下一集
    let list: Vec<Value> = eps
        .iter()
        .map(|e| {
            let id = e.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            json!({
                "no": e.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                "page": format!("https://www.bilibili.com/bangumi/play/ep{id}"),
                "badge": e.get("badge").and_then(|v| v.as_str()).unwrap_or(""),
            })
        })
        .collect();

    let logged = logged_in();
    let mut note = if badge.contains("会员") && !logged {
        "会员集：未登录只能试看前 3 分钟（在青签浏览器里登录 B 站大会员可看整集）".to_string()
    } else if badge.contains("会员") {
        format!("会员集 · 已用登录态取流（清晰度 {quality}）")
    } else {
        format!("{} · 完整可看", if badge.is_empty() { "免费" } else { &badge })
    };

    // 会员集：只要服务端给的还是短片段（不到 5 分钟），就换采集站完整片源。
    // 不能拿登录态当判据——登录了但不是大会员，拿到的照样是 180 秒。
    let trial_len: i64 = durl
        .first()
        .and_then(|s| s.get("length").and_then(|v| v.as_i64()))
        .unwrap_or(0);
    let mut hls = String::new();
    let mut source = "bili";
    let ep_no = extract_no(&no);
    if badge.contains("会员") && trial_len > 0 && trial_len < 300_000 && ep_no > 0 {
        match crate::cms::find(&title, ep_no).await {
            Ok(Some((src_title, upstream))) => match crate::cms::ensure_server() {
                Ok(port) => {
                    hls = format!(
                        "http://127.0.0.1:{port}/cm/{}",
                        URL_SAFE_NO_PAD.encode(upstream.as_bytes())
                    );
                    source = "cms";
                    note = format!("{src_title} 第{ep_no}集 · 已切到完整片源（非 B 站源）");
                }
                Err(e) => {
                    crate::diag::log("bili", &format!("换源代理起不来 {title} 第{ep_no}集: {e}"));
                    note = format!("{note}｜换源暂时不可用，点「重试」");
                }
            },
            Ok(None) => {
                note = format!("{note}｜采集站没有这一集");
            }
            Err(e) => {
                crate::diag::log("bili", &format!("换源失败 {title} 第{ep_no}集: {e}"));
                note = format!("{note}｜换源暂时不可用，点「重试」");
            }
        }
    }

    Ok(json!({
        "ok": true,
        "type": if source == "cms" { "hls" } else { "mp4" },
        "hls": hls,
        "source": source,
        "title": format!("{title} {no} {long_title}"),
        "url": url,
        "urls": segs,
        "segs": segs.len(),
        "note": note,
        "vip": badge.contains("会员"),
        "logged": logged,
        "quality": quality,
        "size": size,
        "eps": list,
        "cur": cur,
    }))
}

async fn fetch_season(key: &str, value: &str) -> Result<Value> {
    let mut rb = client()
        .get(API_SEASON)
        .header("Referer", REF)
        .query(&[(key, value)]);
    if let Some(ck) = cookie_header() {
        rb = rb.header("Cookie", ck);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| AppError::Http(format!("番剧信息: {e}")))?;
    let v: Value = resp
        .json()
        .await
        .map_err(|e| AppError::Api(format!("番剧信息解析: {e}")))?;
    if v.get("code").and_then(|c| c.as_i64()).unwrap_or(-1) != 0 {
        return Err(AppError::Api(format!(
            "番剧信息: {}",
            v.get("message").and_then(|m| m.as_str()).unwrap_or("未知错误")
        )));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

async fn fetch_playurl(ep_id: i64, cid: i64) -> Result<Value> {
    let mut rb = client()
        .get(API_PLAY)
        .header("Referer", REF)
        .query(&[
            ("ep_id", ep_id.to_string()),
            ("cid", cid.to_string()),
            ("qn", "112".to_string()),
            ("fnval", "1".to_string()),
            ("fnver", "0".to_string()),
            ("fourk", "1".to_string()),
        ]);
    if let Some(ck) = cookie_header() {
        rb = rb.header("Cookie", ck);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| AppError::Http(format!("播放地址: {e}")))?;
    let v: Value = resp
        .json()
        .await
        .map_err(|e| AppError::Api(format!("播放地址解析: {e}")))?;
    if v.get("code").and_then(|c| c.as_i64()).unwrap_or(-1) != 0 {
        return Err(AppError::Api(format!(
            "播放地址: {}",
            v.get("message").and_then(|m| m.as_str()).unwrap_or("未知错误")
        )));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// `/bm/<b64u(视频直链)>`：带 Referer 转发，透传浏览器的 Range，边收边发不缓冲。
fn proxy_media(s: &mut TcpStream, head: &str, arg: &str) {
    let url = match decode_arg(arg) {
        Ok(u) => u,
        Err(e) => {
            let _ = reply(s, "400 Bad Request", "text/plain; charset=utf-8", e.to_string().as_bytes());
            return;
        }
    };
    let range = head
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
        .map(|l| l[6..].trim().to_string());
    let _ = s.set_write_timeout(Some(Duration::from_secs(120)));

    let done = rt().block_on(async {
        match stream_media(s, &url, range).await {
            Ok(()) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    });
    if let Err(msg) = done {
        let _ = reply(s, "502 Bad Gateway", "text/plain; charset=utf-8", msg.as_bytes());
    }
}

/// 真身：`Connection: close` 的简单响应，头照抄上游，body 用 chunk 循环直接写 socket。
/// 整集 480P 有一百多兆，全读进内存再发会让播放器一直卡在「解析中」。
async fn stream_media(s: &mut TcpStream, url: &str, range: Option<String>) -> Result<()> {
    let mut rb = client().get(url).header("Referer", REF).header("Origin", REF);
    if let Some(ck) = cookie_header() {
        rb = rb.header("Cookie", ck);
    }
    if let Some(r) = range {
        rb = rb.header("Range", r);
    }
    let mut resp = rb
        .send()
        .await
        .map_err(|e| AppError::Http(format!("取流: {e}")))?;
    let status = resp.status().as_u16();
    let hdr = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_string())
    };
    let ctype = hdr("content-type").unwrap_or_else(|| "video/mp4".to_string());
    let clen = hdr("content-length");
    let crange = hdr("content-range");
    let reason = if status == 206 { "206 Partial Content" } else { "200 OK" };

    let mut h = format!("HTTP/1.1 {reason}\r\nContent-Type: {ctype}\r\n");
    h.push_str("Accept-Ranges: bytes\r\n");
    h.push_str("Access-Control-Allow-Origin: *\r\n");
    h.push_str("Access-Control-Allow-Headers: *\r\n");
    h.push_str("Cache-Control: no-store\r\n");
    if let Some(c) = clen {
        h.push_str(&format!("Content-Length: {c}\r\n"));
    }
    if let Some(cr) = crange {
        h.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    h.push_str("Connection: close\r\n\r\n");
    s.write_all(h.as_bytes()).map_err(|e| AppError::Http(format!("写响应头: {e}")))?;

    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                if s.write_all(&chunk).is_err() {
                    // 浏览器主动断开（拖进度条、关播放器）是常态，不算错误
                    return Ok(());
                }
            }
            Ok(None) => break,
            Err(e) => return Err(AppError::Http(format!("转发: {e}"))),
        }
    }
    let _ = s.flush();
    Ok(())
}

/// 注入到 B 站番剧页的悬浮按钮，和腾讯那颗长得一致但走自己的端口。
pub fn init_script(port: u16) -> String {
    UI_JS.replace("__PORT__", &port.to_string())
}

/// 安卓端注入脚本：没有多标签浏览器，点了在当前 WebView 打开本地播放页。
///
/// 登录态走宿主：B 站的 SESSDATA 是 HttpOnly，页面 JS 读不到；脚本把
/// 「回环端口 + 当前页面地址」用 `qqboost://` 深链交给原生 Activity，
/// 由宿主从 CookieManager 取整串 Cookie 同步给 `/ski`，再打开播放页。
pub fn android_script(port: u16) -> String {
    ANDROID_UI_JS.replace("__PORT__", &port.to_string())
}

const UI_JS: &str = r##"// B 站番剧页：右下角一颗「青签直通播放」，点了在新标签里播，不动原页面
(function () {
  if (window.__bilivipBar) return;
  if (window.top !== window) return;

  var BASE = "http://127.0.0.1:__PORT__";
  var CSS =
    "#bilivip-fab{position:fixed;right:20px;bottom:170px;z-index:2147483647;" +
    "padding:10px 18px;border:0;border-radius:999px;cursor:pointer;" +
    "background:linear-gradient(135deg,#fb7299,#e0507c);color:#fff;" +
    "font:600 14px/1 system-ui,'Microsoft YaHei',sans-serif;" +
    "box-shadow:0 6px 20px rgba(251,114,153,.45);transition:transform .15s}" +
    "#bilivip-fab:hover{transform:translateY(-2px)}" +
    "#bilivip-fab:active{transform:translateY(0)}";

  function b64u(s) {
    var b = btoa(unescape(encodeURIComponent(s)));
    return b.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function mount() {
    try {
      if (!/^https?:\/\/(www\.)?bilibili\.com\/bangumi\/play\//i.test(location.href)) {
        var dead = document.getElementById("bilivip-fab");
        if (dead) dead.remove();
        return;
      }
      if (document.getElementById("bilivip-fab")) return;
      var host = document.body;
      if (!host) return;

      var btn = document.createElement("button");
      btn.id = "bilivip-fab";
      btn.type = "button";
      btn.textContent = "\uD83C\uDF3A \u9752\u7B7E\u76F4\u901A\u64AD\u653E";
      btn.title = "\u5728\u65B0\u6807\u7B7E\u91CC\u7528\u9752\u7B7E\u64AD\u653E\u5668\u770B\u8FD9\u4E00\u96C6";
      btn.onclick = function () {
        btn.disabled = true;
        btn.textContent = "\u6253\u5F00\u4E2D\u2026";
        fetch(BASE + "/bo?u=" + b64u(location.href))
          .then(function (r) { return r.json(); })
          .then(function (j) { btn.textContent = j && j.ok ? "\u5DF2\u5728\u65B0\u6807\u7B7E\u6253\u5F00" : "\u6CA1\u6253\u5F00\uFF0C\u91CD\u8BD5\u4E00\u4E0B"; })
          .catch(function () { btn.textContent = "\u6CA1\u6253\u5F00\uFF0C\u91CD\u8BD5\u4E00\u4E0B"; })
          .then(function () {
            setTimeout(function () {
              btn.disabled = false;
              btn.textContent = "\uD83C\uDF3A \u9752\u7B7E\u76F4\u901A\u64AD\u653E";
            }, 2200);
          });
      };
      host.appendChild(btn);
    } catch (e) {}
  }

  function start() {
    window.__bilivipBar = true;
    try {
      var st = document.createElement("style");
      st.textContent = CSS;
      (document.head || document.documentElement).appendChild(st);
    } catch (e) {}
    mount();
    try { setInterval(mount, 1500); } catch (e) {}
  }

  if (document.body) start();
  else document.addEventListener("DOMContentLoaded", start, { once: true });
  setTimeout(function () { if (!window.__bilivipBar) start(); }, 900);
})();
"##;

// ─────────────────────────── 安卓注入脚本 ───────────────────────────

/// 安卓端版本：按钮外观与桌面一致，点击后用 `qqboost://` 深链交给宿主，
/// 由宿主同步登录态并在当前 WebView 打开本地播放页。
const ANDROID_UI_JS: &str = r##"// B 站番剧页：右下角「青签直通播放」，点了在当前 WebView 里进本地播放器
(function () {
  if (window.__bilivipBar) return;
  if (window.top !== window) return;
  // 整份脚本会注入到内置浏览器的每个文档：不在 B 站就直接退出，
  // 不给别的站点挂定时器，也不往它的 DOM 里塞样式。
  if (!/^https?:\/\/([a-z0-9-]+\.)*bilibili\.com\//i.test(location.href)) return;

  var PORT = __PORT__;
  var CSS =
    "#bilivip-fab{position:fixed;right:20px;bottom:170px;z-index:2147483647;" +
    "padding:10px 18px;border:0;border-radius:999px;cursor:pointer;" +
    "background:linear-gradient(135deg,#fb7299,#e0507c);color:#fff;" +
    "font:600 14px/1 system-ui,'Microsoft YaHei',sans-serif;" +
    "box-shadow:0 6px 20px rgba(251,114,153,.45)}" +
    "#bilivip-fab:disabled{opacity:.7}";

  function b64u(s) {
    var b = btoa(unescape(encodeURIComponent(s)));
    return b.replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  // 不直接跳播放页：先把回环端口与当前页面地址交给宿主（原生 Activity）。
  // 宿主读 CookieManager 里的 HttpOnly SESSDATA 同步给 /ski，再打开播放页，
  // 这样大会员在安卓上也能按登录身份取流，和桌面端一致。
  function go() {
    location.href = "qqboost://bili?p=" + PORT + "&u=" + b64u(location.href);
  }

  function mount() {
    try {
      if (!/^https?:\/\/([a-z0-9-]+\.)*bilibili\.com\/bangumi\/play\//i.test(location.href)) {
        var dead = document.getElementById("bilivip-fab");
        if (dead) dead.remove();
        return;
      }
      if (document.getElementById("bilivip-fab")) return;
      var host = document.body;
      if (!host) return;
      var btn = document.createElement("button");
      btn.id = "bilivip-fab";
      btn.type = "button";
      btn.textContent = "\uD83C\uDF3A \u9752\u7B7E\u76F4\u901A\u64AD\u653E";
      btn.title = "\u5728\u5F53\u524D\u9875\u9762\u7528\u9752\u7B7E\u64AD\u653E\u5668\u770B\u8FD9\u4E00\u96C6";
      btn.onclick = function () {
        btn.disabled = true;
        btn.textContent = "\u6253\u5F00\u4E2D\u2026";
        go();
        // 宿主没接住深链时页面不会离开，按钮要能恢复
        setTimeout(function () {
          btn.disabled = false;
          btn.textContent = "\uD83C\uDF3A \u9752\u7B7E\u76F4\u901A\u64AD\u653E";
        }, 3000);
      };
      host.appendChild(btn);
    } catch (e) {}
  }

  function start() {
    window.__bilivipBar = true;
    try {
      var st = document.createElement("style");
      st.textContent = CSS;
      (document.head || document.documentElement).appendChild(st);
    } catch (e) {}
    mount();
    try { setInterval(mount, 1500); } catch (e) {}
  }

  if (document.body) start();
  else document.addEventListener("DOMContentLoaded", start, { once: true });
  setTimeout(function () { if (!window.__bilivipBar) start(); }, 900);
})();
"##;

#[cfg(test)]
mod tests {
    use super::*;

    /// 验证播放页 SSR 注水里能抓到 1080P 档（56MB），且 length 仍是 180160（3 分钟试看）。
    #[test]
    fn best_quality_from_page() {
        let r = rt().block_on(best_from_page(785535));
        match r {
            Some((q, len, sz, u)) => {
                println!("quality={q} length={len} size={sz} url_tail={}", &u[u.len().saturating_sub(40)..]);
                assert_eq!(len, 180160, "会员集试看时长应为 180.16s");
                assert!(sz >= 56_000_000, "应取到 1080P 档（约 56MB）");
                assert!(u.contains("upgcxcode"));
            }
            None => panic!("播放页里没抓到 durl"),
        }
    }
}
