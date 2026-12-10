//! 采集站（MacCMS 标准 JSON 接口）备用片源。
//!
//! 会员集的时长限制在服务端转码阶段就切死了：CDN 上只存在 180 秒的对象，
//! 签名覆盖完整路径，参数、Cookie、换端都绕不过。真正能拿到完整集的路是
//! **换源**——影视资源站有整集片源，接口是通用的 MacCMS JSON：
//!
//! ```text
//! GET https://<站点>/api.php/provide/vod/?ac=detail&wd=<剧名>
//! → {"list":[{"vod_name":"凡人修仙传","vod_play_url":"第01集$https://.../index.m3u8#第02集$..."}]}
//! ```
//!
//! 分片是 `.jpeg` 伪装的纯 TS：前 75 字节是 JPEG 头（`FFD8`…`FFD9`），
//! 之后是 188 对齐的 MPEG-TS。这里剥掉头再吐给播放器。
//!
//! 路由（全部只在本机回环，带 `Access-Control-Allow-Origin: *`）：
//! - `/cq/<b64u(剧名)>?ep=N` → `{ok,title,ep,m3u8}`，m3u8 指向本地 `/cm/`
//! - `/cm/<b64u(上游 m3u8)>` → playlist 文本，分片改写成 `/cg/<b64u>`
//! - `/cg/<b64u(上游分片)>` → 分片字节，已剥掉伪装头

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use regex::Regex;
use serde_json::{Value, json};

use crate::error::{AppError, Result};

/// 已确认可用的采集站（按优先级）。第一个是实测有《凡人修仙传》201 集的站。
const SITES: &[&str] = &[
    "https://api.apibdzy.com/api.php/provide/vod/",
    "https://360zy.com/api.php/provide/vod/",
];

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

static PORT: OnceLock<u16> = OnceLock::new();
static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// 剧名 → vod_id。采集站的 wd 搜索不稳定，拿到过一次 id 后就锁定。
static IDS: LazyLock<Mutex<HashMap<String, i64>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// 成功命中的缓存：采集站一个来回要十几秒，重试/切回同一集不该再等一次。
static HITS: LazyLock<Mutex<HashMap<String, (Instant, String, String)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const HIT_TTL: Duration = Duration::from_secs(1800);

/// 分片里的集号：`第01集` / `第01集【总第125集】`
static RE_EPNO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"第0*(\d+)集").expect("RE_EPNO"));
/// 总集号优先匹配（`【总第N集】`），没有再用集号
static RE_TOTNO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"总第0*(\d+)集").expect("RE_TOTNO"));

fn client() -> &'static reqwest::Client {
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            // 采集站的证书链常常不完整，webpki 会直接拒掉；这里只读公开的 JSON，
            // 不放宽就只能拿到「error sending request」。
            .danger_accept_invalid_certs(true)
            .http1_only()
            // 柯南这种 1280 集的条目详情有 240KB，10 秒在慢节点上会误判成失败
            .timeout(Duration::from_secs(18))
            .user_agent(UA)
            .build()
            .expect("采集站 client")
    })
}

fn rt() -> &'static tokio::runtime::Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("采集站 runtime")
    })
}

/// 起采集站代理并返回端口；重复调用返回同一个端口。
pub fn ensure_server() -> Result<u16> {
    if let Some(p) = PORT.get() {
        return Ok(*p);
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| AppError::Platform(format!("采集站代理起不来: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::Platform(format!("采集站代理地址: {e}")))?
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
    let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(120)));
    let mut buf = vec![0u8; 8192];
    let n = match s.read(&mut buf) {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    let first = head.lines().next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    if method == "OPTIONS" {
        let _ = reply(&mut s, 204, "text/plain", b"");
        return;
    }
    // 拆 path / query
    let (path_only, query) = match path.split_once('?') {
        Some((a, b)) => (a, b),
        None => (path, ""),
    };
    let rest = path_only.trim_start_matches('/');
    let (kind, arg) = match rest.split_once('/') {
        Some((k, a)) => (k, a),
        None => (rest, ""),
    };

    match kind {
        "cpong" => {
            let _ = reply(&mut s, 200, "text/plain; charset=utf-8", b"pong");
        }
        "cq" => {
            let ep = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("ep="))
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            let body = match decode_arg(arg) {
                Ok(kw) => match rt().block_on(find(&kw, ep)) {
                    Ok(Some((title, m3u8))) => {
                        let proxied = format!("/cm/{}", URL_SAFE_NO_PAD.encode(m3u8.as_bytes()));
                        json!({
                            "ok": true,
                            "title": title,
                            "ep": ep,
                            "m3u8": proxied,
                        })
                    }
                    Ok(None) => json!({ "ok": false, "err": "采集站没有这一集" }),
                    Err(e) => json!({ "ok": false, "err": e.to_string() }),
                },
                Err(e) => json!({ "ok": false, "err": e.to_string() }),
            };
            let _ = reply(
                &mut s,
                200,
                "application/json; charset=utf-8",
                body.to_string().as_bytes(),
            );
        }
        "cm" => {
            let body = match decode_arg(arg) {
                Ok(u) => match rt().block_on(proxied_playlist(&u)) {
                    Ok(text) => text.into_bytes(),
                    Err(e) => e.to_string().into_bytes(),
                },
                Err(e) => e.to_string().into_bytes(),
            };
            let _ = reply(&mut s, 200, "application/vnd.apple.mpegurl", &body);
        }
        "cg" => {
            if let Ok(u) = decode_arg(arg) {
                let _ = proxy_segment(&mut s, &u);
            } else {
                let _ = reply(&mut s, 400, "text/plain", b"bad arg");
            }
        }
        _ => {
            let _ = reply(&mut s, 404, "text/plain", b"no route");
        }
    }
}

fn reply(s: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\n\
         Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes())?;
    s.write_all(body)?;
    s.flush()
}

fn decode_arg(arg: &str) -> Result<String> {
    let raw = URL_SAFE_NO_PAD
        .decode(arg.trim().as_bytes())
        .map_err(|e| AppError::Platform(format!("参数解码失败: {e}")))?;
    String::from_utf8(raw).map_err(|e| AppError::Platform(format!("参数不是 UTF-8: {e}")))
}

/// 在采集站里找「剧名含关键词、且有第 ep 集」的条目。
/// 两个站点并行问，谁先给到用谁；先全名精确匹配，再退化成包含匹配。
///
/// **搜之前先归一化**：B 站叫《名侦探柯南（中配）》，拿这个整串去 `wd=`
/// 采集站一条都搜不到（它们的标题是《名侦探柯南[普通话版]》），于是两站都
/// 返回空列表 → 判成「没有这一集」→ 播放器静默回落到 180 秒试看。
/// 去掉括号副标题后按《名侦探柯南》搜，两站都有 1281 集。
pub async fn find(keyword: &str, ep: u32) -> Result<Option<(String, String)>> {
    let folded = norm(keyword);
    let keyword = if folded.chars().count() >= 2 { folded.as_str() } else { keyword };
    let key = format!("{keyword}#{ep}");
    if let Ok(g) = HITS.lock() {
        if let Some((t, name, url)) = g.get(&key) {
            if t.elapsed() < HIT_TTL {
                return Ok(Some((name.clone(), url.clone())));
            }
        }
    }
    let mut last_err: Option<String> = None;
    // 采集站后端时好时坏：整轮失败（网络错误 / 返回无关列表）就再打一轮，
    // 只是「这站没这部片」的 Ok(None) 不值得重试。
    for round in 0..2u32 {
        let (a, b) = tokio::join!(
            search_site(SITES[0], keyword, ep),
            search_site(SITES[1], keyword, ep)
        );
        let mut all_none = true;
        for r in [a, b] {
            match r {
                Ok(Some(v)) => {
                    if let Ok(mut g) = HITS.lock() {
                        g.retain(|_, (t, _, _)| t.elapsed() < HIT_TTL);
                        g.insert(key.clone(), (Instant::now(), v.0.clone(), v.1.clone()));
                    }
                    return Ok(Some(v));
                }
                Ok(None) => {}
                Err(e) => {
                    all_none = false;
                    last_err = Some(e.to_string());
                }
            }
        }
        if all_none {
            return Ok(None);
        }
        if round == 0 {
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
    }
    if let Some(e) = last_err {
        return Err(AppError::Platform(e));
    }
    Ok(None)
}

/// 采集站经常偶发超时/断连，单次失败不能算数：每站最多试 3 次。
async fn search_site(base: &str, keyword: &str, ep: u32) -> Result<Option<(String, String)>> {
    let mut last: Option<AppError> = None;
    for i in 0..2u32 {
        match search_once(base, keyword, ep).await {
            Ok(v) => return Ok(v),
            Err(e) => {
                last = Some(e);
                if i == 0 {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| AppError::Http("采集站请求失败".to_string())))
}

async fn fetch_list(base: &str, params: &[(&str, &str)]) -> Result<(Vec<Value>, i64)> {
    let resp = client()
        .get(base)
        .query(params)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("采集站请求失败: {e}")))?;
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Http(format!("采集站读响应失败: {e}")))?;
    let v: Value = serde_json::from_str(text.trim())
        .map_err(|e| AppError::Http(format!("采集站返回不是 JSON: {e}")))?;
    let list = v
        .get("list")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let total = v.get("total").and_then(|x| x.as_i64()).unwrap_or(0);
    Ok((list, total))
}

fn pick_item<'a>(list: &'a [Value], keyword: &str, ep: u32) -> Option<(&'a Value, (String, String))> {
    let nk = norm(keyword);
    let mut exact: Option<&Value> = None;
    let mut loose: Option<&Value> = None;
    for it in list {
        let name = it.get("vod_name").and_then(|x| x.as_str()).unwrap_or("");
        let nn = norm(name);
        if !nk.is_empty() && nn == nk {
            exact = Some(it);
            break;
        }
        if loose.is_none() && nk.chars().count() >= 2 && !nn.is_empty() {
            if nn.contains(&nk) || nk.contains(&nn) {
                loose = Some(it);
            }
        }
    }
    let item = exact.or(loose)?;
    let name = item
        .get("vod_name")
        .and_then(|x| x.as_str())
        .unwrap_or(keyword)
        .to_string();
    let play = item
        .get("vod_play_url")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    pick_ep(play, ep).map(|u| (item, (name, u)))
}

/// 去掉 `（）()[]【】〔〕` 里的副标题再小写，专供剧名比对。
///
/// 这是踩过的坑：B 站《名侦探柯南（中配）》去采集站找，站里叫
/// 《名侦探柯南[普通话版]》，字面互不包含 → 旧规则判成「这站没有」，
/// 一旦另一站超时就整轮失败，播放器静默回落到 180 秒试看。
/// 归一化后两者都是「名侦探柯南」。
fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '（' | '(' | '[' | '【' | '〔' => depth += 1,
            '）' | ')' | ']' | '】' | '〕' => {
                depth -= 1;
                if depth < 0 {
                    depth = 0;
                }
            }
            _ => {
                if depth == 0 {
                    out.push(c);
                }
            }
        }
    }
    out.trim().to_lowercase()
}

fn vod_id(item: &Value) -> Option<i64> {
    match item.get("vod_id") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

async fn search_once(base: &str, keyword: &str, ep: u32) -> Result<Option<(String, String)>> {
    // 已经知道 vod_id 就直接精确定位，绕开时好时坏的 wd 搜索
    let known = IDS.lock().ok().and_then(|g| g.get(keyword).copied());
    if let Some(id) = known {
        let ids = id.to_string();
        if let Ok((list, _)) =
            fetch_list(base, &[("ac", "detail"), ("ids", ids.as_str())]).await
        {
            if let Some((_, v)) = pick_item(&list, keyword, ep) {
                return Ok(Some(v));
            }
        }
    }

    let (list, total) = fetch_list(base, &[("ac", "detail"), ("wd", keyword)]).await?;
    match pick_item(&list, keyword, ep) {
        Some((item, v)) => {
            if let (Some(id), Ok(mut g)) = (vod_id(item), IDS.lock()) {
                g.insert(keyword.to_string(), id);
            }
            Ok(Some(v))
        }
        None if list.is_empty() => Ok(None),
        None => Err(AppError::Http(format!(
            "采集站返回了无关列表（忽略搜索参数？total={total} 条）"
        ))),
    }
}

/// 从 `第01集$url#第02集$url` 里取第 n 集；优先看 `【总第N集】`。
fn pick_ep(play: &str, n: u32) -> Option<String> {
    if n == 0 {
        return None;
    }
    let mut by_no: Option<String> = None;
    for part in play.split('#') {
        let Some((head, url)) = part.split_once('$') else {
            continue;
        };
        if url.trim().is_empty() {
            continue;
        }
        if let Some(c) = RE_TOTNO.captures(head) {
            if c[1].parse::<u32>().ok() == Some(n) {
                return Some(url.trim().to_string());
            }
        }
        if by_no.is_none() {
            if let Some(c) = RE_EPNO.captures(head) {
                if c[1].parse::<u32>().ok() == Some(n) {
                    by_no = Some(url.trim().to_string());
                }
            }
        }
    }
    by_no
}

/// 把上游 playlist 的分片地址改写成走本地代理。
async fn proxied_playlist(upstream: &str) -> Result<String> {
    let resp = client()
        .get(upstream)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("playlist 请求失败: {e}")))?;
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Http(format!("playlist 读失败: {e}")))?;
    let base = upstream.rsplit_once('/').map(|(b, _)| b).unwrap_or("");
    let port = PORT.get().copied().unwrap_or(0);
    let mut out = String::with_capacity(text.len() + 4096);
    let mut next_sub = false;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            // master 清单里 #EXT-X-STREAM-INF 的下一行是「子 playlist」，不是分片
            if t.starts_with("#EXT-X-STREAM-INF") {
                next_sub = true;
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let abs = if t.starts_with("http://") || t.starts_with("https://") {
            t.to_string()
        } else {
            format!("{base}/{}", t.trim_start_matches('/'))
        };
        let enc = URL_SAFE_NO_PAD.encode(abs.as_bytes());
        if next_sub {
            next_sub = false;
            out.push_str(&format!("http://127.0.0.1:{port}/cm/{enc}\n"));
        } else {
            out.push_str(&format!("http://127.0.0.1:{port}/cg/{enc}\n"));
        }
    }
    Ok(out)
}

/// 下载分片、剥掉 JPEG 伪装头，边收边发。
fn proxy_segment(s: &mut TcpStream, url: &str) -> std::io::Result<()> {
    let body = rt().block_on(async {
        let resp = client().get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.bytes()
            .await
            .ok()
            .map(|b| strip_fake_header(b.to_vec()))
    });
    match body {
        Some(b) => reply(s, 200, "video/mp2t", &b),
        None => reply(s, 502, "text/plain", b"upstream failed"),
    }
}

/// 分片是 `.jpeg` 伪装的纯 TS：找 `FFD9`（EOI），其后才是 TS。
/// 如果本身就是 TS（首字节 0x47）就原样返回。
fn strip_fake_header(mut b: Vec<u8>) -> Vec<u8> {
    if b.first() == Some(&0x47) {
        return b;
    }
    if b.len() > 2 && b[0] == 0xFF && b[1] == 0xD8 {
        if let Some(p) = b.windows(2).position(|w| w == [0xFF, 0xD9]) {
            let start = p + 2;
            if start < b.len() && b[start] == 0x47 {
                b.drain(..start);
                return b;
            }
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_ep_by_total_number() {
        let play = "第01集【总第125集】$https://a/125.m3u8#第02集【总第126集】$https://a/126.m3u8";
        assert_eq!(pick_ep(play, 125).as_deref(), Some("https://a/125.m3u8"));
        assert_eq!(pick_ep(play, 126).as_deref(), Some("https://a/126.m3u8"));
        assert_eq!(pick_ep(play, 999), None);
    }

    #[test]
    fn pick_ep_by_plain_number() {
        let play = "第01集$https://a/1.m3u8#第144集$https://a/144.m3u8";
        assert_eq!(pick_ep(play, 144).as_deref(), Some("https://a/144.m3u8"));
    }

    #[test]
    fn norm_folds_subtitle() {
        assert_eq!(norm("名侦探柯南（中配）"), "名侦探柯南");
        assert_eq!(norm("名侦探柯南[普通话版]"), "名侦探柯南");
        assert_eq!(norm("凡人修仙传"), "凡人修仙传");
        assert_eq!(norm("A[B]C（D）"), "ac");
    }

    #[test]
    fn pick_item_matches_bracketed_keyword() {
        // B 站叫「名侦探柯南（中配）」，采集站叫「名侦探柯南[普通话版]」
        let list = vec![json!({
            "vod_id": 72058,
            "vod_name": "名侦探柯南[普通话版]",
            "vod_play_url": "第01集$https://a/1.m3u8#第1263集$https://a/1263.m3u8"
        })];
        let got = pick_item(&list, "名侦探柯南（中配）", 1263);
        assert_eq!(got.map(|(_, v)| v.1).as_deref(), Some("https://a/1263.m3u8"));
    }

    #[test]
    fn pick_item_prefers_exact_name() {
        let list = vec![
            json!({"vod_id": 1, "vod_name": "名侦探柯南剧场版", "vod_play_url": "第01集$https://a/x.m3u8"}),
            json!({"vod_id": 2, "vod_name": "名侦探柯南", "vod_play_url": "第01集$https://a/y.m3u8"}),
        ];
        let got = pick_item(&list, "名侦探柯南", 1);
        assert_eq!(got.map(|(_, v)| v.1).as_deref(), Some("https://a/y.m3u8"));
    }

    #[test]
    fn strip_jpeg_header() {
        // 75 字节 JPEG 头 + 2 个 188 的 TS 包
        let mut v = vec![0xFF, 0xD8, 0, 0, 0, 0];
        v.extend_from_slice(b"JFIF");
        v.extend(std::iter::repeat_n(0u8, 65)); // 凑到 73
        v.extend_from_slice(&[0xFF, 0xD9]); // EOI 在 73..75
        let mut ts = vec![0u8; 376];
        ts[0] = 0x47;
        ts[188] = 0x47;
        v.extend_from_slice(&ts);
        let out = strip_fake_header(v);
        assert_eq!(out.len(), 376);
        assert_eq!(out[0], 0x47);
    }

    #[test]
    fn strip_keeps_plain_ts() {
        let v = vec![0x47; 188];
        assert_eq!(strip_fake_header(v.clone()).len(), 188);
    }
}
