//! 内置浏览器的「抓包模式」。
//!
//! 打开开关后，内置浏览器的每个网络请求都会被记成一段人类可读的文本，
//! 追加写入 `应用数据目录/capture/capture-<时间>.log`。不用开 Fiddler /
//! Charles / 浏览器 DevTools，直接 `tail` 这个文件就能看到：
//!
//! ```text
//! ────────────────────────────────────────────────────────────────────────────
//!   21:33:07.418  XHR       POST  →  200 OK   142ms    1.2KB  application/json
//!   https://api.example.com/v1/order/list?page=1
//!   标签 3 · IP 10.0.0.8
//!   请求头
//!       accept: application/json
//!       ...
//!   请求体
//!       {"page":1}
//!   响应头
//!       content-type: application/json
//!   响应体
//!       {"code":0,"data":[...]}
//! ```
//!
//! # 为什么用 CDP 而不是 WebResourceRequested
//!
//! 之前抓 cookie 用过 `WebResourceRequested`（见 `platform/desktop/adblock.rs`），
//! 它有三个硬伤正好卡在这里：
//!
//! 1. 回调跑在 UI 线程，而且要 `GetDeferral` 才不会卡住请求——抓日志这种
//!    「顺手捎带」的功能不该有卡住页面的可能；
//! 2. 拿到的是请求本身，**拿不到响应体**，而接口调试最需要的恰恰是响应体；
//! 3. 没有耗时、没有大小、没有重定向链、没有「来自缓存」这些信息。
//!
//! CDP 的 `Network.*` 事件全部具备，且 WebView2 原生支持（走
//! `CallDevToolsProtocolMethod` / `GetDevToolsProtocolEventReceiver`），
//! 不需要开放远程调试端口，也不影响正常浏览。
//!
//! # 线程模型
//!
//! ```text
//!  webview 的 CDP 事件线程 ──emit()──▶ mpsc ──▶ 写盘线程 ──▶ .log 文件
//! ```
//!
//! CDP 回调里绝不做 IO、绝不做 JSON 到文本的排版，只把解析出来的事件丢进
//! 队列。排版和写盘都在独立的写盘线程里按到达顺序做，所以哪怕日志文件在
//! 另一个网盘同步目录里卡住，也不会影响网页本身。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tauri::webview::Webview;
use tauri::{AppHandle, Manager, Wry};

use crate::error::{AppError, Result};

// ---------------- 可调参数 ----------------

/// 超过这个大小的响应就不去拉正文了：日志文件会失控，而且多半是视频/大 JSON
const BODY_MAX_BYTES: f64 = 512.0 * 1024.0;
/// 响应体在日志里最多留多少字符（按字符算，不是字节）
const BODY_SHOW_CHARS: usize = 4000;
/// 请求头 / 响应头最多留多少字符
const HEAD_SHOW_CHARS: usize = 4000;
/// 已结束的请求最多再等多久响应体；等不到就先落块，避免日志卡在队首
const WAIT_BODY: Duration = Duration::from_millis(3000);
/// 一直不结束的请求（长轮询、SSE、被中断）最多等多久
const WAIT_END: Duration = Duration::from_secs(45);
/// 单份日志的上限。看视频时每个分片都是一条请求，一小时能写到几百兆，
/// 所以写满就另起一份 `-partN.log`，而不是让一个文件无限长。
const FILE_MAX: u64 = 64 * 1024 * 1024;

/// 这些请求头对排查毫无价值，只是版面的噪音
const HEADER_SKIP: &[&str] = &[
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "sec-fetch-site",
    "sec-fetch-mode",
    "sec-fetch-dest",
    "sec-fetch-user",
    "accept-encoding",
];

// ---------------- 事件 ----------------

/// UI 线程（CDP 回调）→ 写盘线程的事件
enum Ev {
    /// Network.requestWillBeSent
    Begin {
        tab: String,
        id: String,
        at: String,
        ts: f64,
        method: String,
        url: String,
        kind: String,
        headers: String,
        post: Option<String>,
        /// 这是一次重定向之后的新一跳：里面带着上一跳的响应（状态码/头）
        redirect: Option<Head>,
    },
    /// Network.responseReceived
    Head(HeadEv),
    /// Network.loadingFinished / Network.loadingFailed
    End {
        id: String,
        ts: f64,
        size: f64,
        err: Option<String>,
        /// 已经向 CDP 要了响应体，落块前等它回来
        expect_body: bool,
    },
    /// Network.getResponseBody 的结果
    Body { id: String, body: Option<String> },
}

struct HeadEv {
    id: String,
    head: Head,
}

#[derive(Clone, Default)]
struct Head {
    status: u16,
    text: String,
    mime: String,
    headers: String,
    cache: bool,
    ip: String,
    /// 这一跳的传输字节数（重定向的上一跳也有）
    size: f64,
}

struct End {
    ts: f64,
    size: f64,
    err: Option<String>,
    expect_body: bool,
}

// ---------------- 全局状态 ----------------

struct Sink {
    tx: Sender<Ev>,
    /// 当前这一份日志的路径。写满 64MB 会滚动到 `-part2.log`，
    /// 所以这里是共享的、随时可能变，状态栏显示的是「正在写的那一份」。
    path: Arc<Mutex<PathBuf>>,
}

struct Global {
    on: AtomicBool,
    sink: Mutex<Option<Sink>>,
    /// 已经挂过 CDP 订阅的 webview 标签，避免重复注册
    attached: Mutex<HashSet<String>>,
    /// 工具栏自己那个本地端口，必须排除掉，否则查看页轮询会自我喂养
    self_port: AtomicU16,
    count: AtomicU64,
    since: Mutex<String>,
    /// 常开的近期请求环（与抓包开关无关）：内部智能体「看请求」的统一数据源
    recent: Mutex<VecDeque<RecentEntry>>,
    pending: Mutex<HashMap<String, RecentEntry>>,
    /// 页面动静环（console / 异常 / 已启用域的事件）
    page_events: Mutex<VecDeque<PageEvent>>,
    page_seq: AtomicU64,
}

static G: OnceLock<Global> = OnceLock::new();

const RECENT_CAP: usize = 200;
const RECENT_PENDING_CAP: usize = 512;
const RECENT_BODY_CHARS: usize = 4000;
const PAGE_EVENT_CAP: usize = 150;

#[derive(Clone)]
pub(crate) struct RecentEntry {
    id: String,
    tab: String,
    at: String,
    method: String,
    url: String,
    kind: String,
    post: Option<String>,
    status: u16,
    mime: String,
    size: f64,
    err: Option<String>,
    body: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PageEvent {
    seq: u64,
    tab: String,
    at: String,
    kind: String,
    text: String,
}

fn global() -> &'static Global {
    G.get_or_init(|| Global {
        on: AtomicBool::new(false),
        sink: Mutex::new(None),
        attached: Mutex::new(HashSet::new()),
        self_port: AtomicU16::new(0),
        count: AtomicU64::new(0),
        since: Mutex::new(String::new()),
        recent: Mutex::new(VecDeque::new()),
        pending: Mutex::new(HashMap::new()),
        page_events: Mutex::new(VecDeque::new()),
        page_seq: AtomicU64::new(0),
    })
}

/// 工具栏本地服务的端口。给 0 表示还不知道，此时只按协议前缀过滤。
pub(crate) fn set_self_port(port: u16) {
    global().self_port.store(port, Ordering::Relaxed);
}

pub(crate) fn is_on() -> bool {
    global().on.load(Ordering::Relaxed)
}

/// 给工具栏显示的一行状态
pub(crate) struct Status {
    pub on: bool,
    pub file: String,
    pub count: u64,
    pub since: String,
}

pub(crate) fn status() -> Status {
    let g = global();
    let file = {
        let s = g.sink.lock().unwrap_or_else(|e| e.into_inner());
        s.as_ref()
            .and_then(|s| s.path.lock().ok().map(|p| p.display().to_string()))
            .unwrap_or_default()
    };
    Status {
        on: g.on.load(Ordering::Relaxed),
        file,
        count: g.count.load(Ordering::Relaxed),
        since: g.since.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }
}

pub(crate) fn log_path() -> Option<PathBuf> {
    let g = global();
    let s = g.sink.lock().unwrap_or_else(|e| e.into_inner());
    s.as_ref().and_then(|s| s.path.lock().ok().map(|p| p.clone()))
}

// ---------------- 开关 ----------------

fn capture_dir(_app: &AppHandle) -> Result<PathBuf> {
    // 抓包记录属于日志，统一放 logs/
    Ok(crate::paths::logs()?.join("capture"))
}

/// 打开抓包：新建一份日志文件、立刻开始写，返回日志路径。
/// 每次开启都是一份新文件，方便「这次复现的问题」和上次分开。
pub(crate) fn enable(app: &AppHandle) -> Result<PathBuf> {
    let dir = capture_dir(app)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Platform(format!("建抓包目录失败：{e}")))?;

    let (path, file) = new_log(&dir)?;
    let (tx, rx) = channel();
    let live = Arc::new(Mutex::new(path.clone()));

    {
        let mut s = global().sink.lock().unwrap_or_else(|e| e.into_inner());
        *s = Some(Sink {
            tx,
            path: live.clone(),
        });
    }
    global().count.store(0, Ordering::Relaxed);
    global().on.store(true, Ordering::Relaxed);
    {
        let mut since = global().since.lock().unwrap_or_else(|e| e.into_inner());
        *since = now_clock();
    }

    std::thread::Builder::new()
        .name("q-capture-writer".into())
        .spawn({
            let path = path.clone();
            let live = live.clone();
            move || run(rx, file, path, live)
        })
        .map_err(|e| AppError::Platform(format!("起抓包写盘线程失败：{e}")))?;

    crate::diag::log("capture", &format!("开始抓包 → {}", path.display()));
    Ok(path)
}

/// 关掉抓包：丢掉 sink，写盘线程收到通道断开后会把剩下的块写完再退出。
pub(crate) fn disable() {
    global().on.store(false, Ordering::Relaxed);
    let old = {
        let mut s = global().sink.lock().unwrap_or_else(|e| e.into_inner());
        s.take()
    };
    if let Some(s) = old {
        let shown = s
            .path
            .lock()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        drop(s); // 断开 tx → 写盘线程 flush 后自行结束
        crate::diag::log("capture", &format!("停止抓包 {shown}"));
    }
}

fn new_log(dir: &Path) -> Result<(PathBuf, File)> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut path = dir.join(format!("capture-{stamp}.log"));
    let mut n = 1;
    // 同一秒内连点两次开关：加个后缀，别覆盖上一份
    while path.exists() {
        path = dir.join(format!("capture-{stamp}-{n}.log"));
        n += 1;
    }
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .map_err(|e| AppError::Platform(format!("创建抓包日志失败：{e}")))?;
    Ok((path, file))
}

// ---------------- 事件入口（CDP 回调里调） ----------------

fn emit(ev: Ev) {
    feed_recent(&ev);
    let g = global();
    if !g.on.load(Ordering::Relaxed) {
        return;
    }
    let tx = {
        let s = g.sink.lock().unwrap_or_else(|e| e.into_inner());
        s.as_ref().map(|s| s.tx.clone())
    };
    if let Some(tx) = tx {
        let _ = tx.send(ev);
    }
}

fn feed_recent(ev: &Ev) {
    let g = global();
    match ev {
        Ev::Begin { tab, id, at, method, url, kind, post, .. } => {
            if skip_url(url) {
                return;
            }
            let mut p = g.pending.lock().unwrap_or_else(|e| e.into_inner());
            if p.len() > RECENT_PENDING_CAP {
                p.clear();
            }
            p.insert(
                id.clone(),
                RecentEntry {
                    id: id.clone(),
                    tab: tab.clone(),
                    at: at.clone(),
                    method: method.clone(),
                    url: url.clone(),
                    kind: kind.clone(),
                    post: post.clone(),
                    status: 0,
                    mime: String::new(),
                    size: 0.0,
                    err: None,
                    body: None,
                },
            );
        }
        Ev::Head(HeadEv { id, head }) => {
            if let Some(e) = g
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(id)
            {
                e.status = head.status;
                e.mime = head.mime.clone();
                e.size = head.size;
            }
        }
        Ev::End { id, size, err, .. } => {
            let entry = g
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            if let Some(mut e) = entry {
                if *size > 0.0 {
                    e.size = *size;
                }
                e.err = err.clone();
                let mut r = g.recent.lock().unwrap_or_else(|e| e.into_inner());
                r.push_back(e);
                while r.len() > RECENT_CAP {
                    r.pop_front();
                }
            }
        }
        Ev::Body { id, body } => {
            if let Some(b) = body {
                let mut r = g.recent.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(e) = r.iter_mut().rev().find(|e| e.id == *id) {
                    e.body = Some(b.chars().take(RECENT_BODY_CHARS).collect());
                }
            }
        }
    }
}

/// 近期请求（最新在前）。内部智能体「看请求/响应」的统一入口，
/// 与抓包开关无关——订阅常挂，环里永远有数据。
pub fn recent(label: Option<&str>, limit: usize) -> serde_json::Value {
    let g = global();
    let r = g.recent.lock().unwrap_or_else(|e| e.into_inner());
    let requests: Vec<serde_json::Value> = r
        .iter()
        .rev()
        .filter(|e| label.map_or(true, |l| e.tab == l))
        .take(limit)
        .map(|e| {
            serde_json::json!({
                "tab": e.tab,
                "at": e.at,
                "method": e.method,
                "url": e.url,
                "type": e.kind,
                "status": e.status,
                "mime": e.mime,
                "bytes": e.size,
                "error": e.err,
                "post": e.post,
                "body": e.body,
            })
        })
        .collect();
    serde_json::json!({ "requests": requests })
}

fn push_page_event(tab: &str, kind: &str, text: String) {
    let g = global();
    let mut r = g.page_events.lock().unwrap_or_else(|e| e.into_inner());
    let seq = g.page_seq.fetch_add(1, Ordering::Relaxed) + 1;
    r.push_back(PageEvent {
        seq,
        tab: tab.to_string(),
        at: now_clock(),
        kind: kind.to_string(),
        text,
    });
    while r.len() > PAGE_EVENT_CAP {
        r.pop_front();
    }
}

/// 页面动静（console / 异常 / 已启用域的事件），最新在前，带游标续读。
pub fn page_events(label: Option<&str>, after: u64, limit: usize) -> serde_json::Value {
    let g = global();
    let r = g.page_events.lock().unwrap_or_else(|e| e.into_inner());
    let visible = |e: &PageEvent| label.map_or(true, |l| e.tab == l) && e.seq > after;
    let events: Vec<serde_json::Value> = r
        .iter()
        .rev()
        .filter(|e| visible(e))
        .take(limit)
        .map(|e| {
            serde_json::json!({
                "seq": e.seq,
                "tab": e.tab,
                "at": e.at,
                "kind": e.kind,
                "text": e.text,
            })
        })
        .collect();
    let cursor = r
        .iter()
        .rev()
        .find(|e| label.map_or(true, |l| e.tab == l))
        .map(|e| e.seq)
        .unwrap_or(after);
    serde_json::json!({ "events": events, "cursor": cursor })
}

/// 这个 URL 要不要记。工具栏自己那个端口的请求必须挡掉：
/// 查看页每 600ms 轮询一次 `/api/capture/tail`，如果它也进日志，
/// 就会「轮询 → 写日志 → 内容变化 → 再轮询」，日志永远停不下来。
fn skip_url(url: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("about:")
        || lower.starts_with("devtools:")
        || lower.starts_with("chrome-extension:")
        || lower.starts_with("chrome:")
    {
        return true;
    }
    let port = global().self_port.load(Ordering::Relaxed);
    if port == 0 {
        return false;
    }
    let marks = [
        format!("://127.0.0.1:{port}"),
        format!("://localhost:{port}"),
        format!("://[::1]:{port}"),
    ];
    marks.iter().any(|m| lower.contains(m.as_str()))
}

// ---------------- 写盘线程 ----------------

struct Pending {
    id: String,
    tab: String,
    at: String,
    ts: f64,
    method: String,
    url: String,
    kind: String,
    headers: String,
    post: Option<String>,
    head: Option<Head>,
    body: Option<(String, bool)>,
    end: Option<End>,
    note: Option<String>,
    deadline: Instant,
}

struct Out {
    file: BufWriter<File>,
    map: HashMap<String, Pending>,
    /// requestId → 当前那一跳的 key（重定向会让同一个 id 有多跳）
    cur: HashMap<String, String>,
    /// 落块的先后顺序：请求开始即入队，保证日志顺序 = 用户看到的请求顺序
    order: VecDeque<String>,
    jumps: HashMap<String, u32>,
    /// 本次抓包第一份日志的路径（滚动时拿它算 `-partN` 的名字）
    base: PathBuf,
    /// 和 Sink 共享的「当前正在写的文件」
    live: Arc<Mutex<PathBuf>>,
    /// 当前这份已经写进去多少字节
    bytes: u64,
    /// 已经滚到第几份（1 = 第一份，没有后缀）
    part: u32,
}

impl Out {
    /// 写满 FILE_MAX 就换一份文件。不换的话看一小时视频就是几百兆的单文件，
    /// 编辑器打不开、也不好发给别人。
    fn rotate(&mut self) {
        let _ = self.file.flush();
        let next = self.part + 1;
        let dir = self.base.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let stem = self
            .base
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("capture")
            .to_string();
        let path = dir.join(format!("{stem}-part{next}.log"));
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(f) => {
                self.file = BufWriter::new(f);
                self.part = next;
                self.bytes = 0;
                if let Ok(mut live) = self.live.lock() {
                    *live = path.clone();
                }
                let note = format!(
                    "青签内置浏览器抓包日志（第 {next} 份）\n文件：{}\n本次抓包第一份：{}\n说明：上一份写到 {} 后滚动到这里，块格式不变。\n\n",
                    path.display(),
                    self.base.display(),
                    fmt_bytes(FILE_MAX as f64),
                );
                let _ = self.file.write_all(note.as_bytes());
                let _ = self.file.flush();
                crate::diag::log("capture", &format!("日志滚动 → {}", path.display()));
            }
            Err(e) => {
                // 打不开新文件（磁盘满、被占用）就先留在原来这份，别每块都重试刷屏
                self.bytes = 0;
                crate::diag::log("capture", &format!("日志滚动失败：{e}"));
            }
        }
    }
}

fn run(rx: Receiver<Ev>, file: File, base: PathBuf, live: Arc<Mutex<PathBuf>>) {
    let mut out = Out {
        file: BufWriter::new(file),
        map: HashMap::new(),
        cur: HashMap::new(),
        order: VecDeque::new(),
        jumps: HashMap::new(),
        base: base.clone(),
        live,
        bytes: 0,
        part: 1,
    };
    let head = banner(&base);
    let _ = out.file.write_all(head.as_bytes());
    let _ = out.file.flush();
    out.bytes = head.len() as u64;

    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(ev) => out.apply(ev),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        out.sweep();
        out.flush_ready(false);
    }

    // 通道断了：把所有还挂着的请求按「抓包已停止」收尾写出去
    out.force_all("（抓包停止时仍未结束）");
    out.flush_ready(true);
    let _ = out.file.write_all(footer().as_bytes());
    let _ = out.file.flush();
}

impl Out {
    fn apply(&mut self, ev: Ev) {
        match ev {
            Ev::Begin {
                tab,
                id,
                at,
                ts,
                method,
                url,
                kind,
                headers,
                post,
                redirect,
            } => {
                // 重定向：同一个 requestId 会以新的一跳再来一次，先把上一跳收尾
                if let Some(prev_key) = self.cur.get(&id).cloned() {
                    if let Some(p) = self.map.get_mut(&prev_key) {
                        if p.end.is_none() {
                            if let Some(r) = redirect.as_ref() {
                                p.head = Some(r.clone());
                            }
                            p.end = Some(End {
                                ts: p.ts,
                                size: r_size(redirect.as_ref()),
                                err: None,
                                expect_body: false,
                            });
                            p.note = Some(String::from("被重定向"));
                        }
                    }
                }

                let n = {
                    let c = self.jumps.entry(id.clone()).or_insert(0);
                    *c += 1;
                    *c
                };
                let key = format!("{id}#{n}");
                self.cur.insert(id.clone(), key.clone());
                self.order.push_back(key.clone());
                self.map.insert(
                    key,
                    Pending {
                        id,
                        tab,
                        at,
                        ts,
                        method,
                        url,
                        kind,
                        headers,
                        post,
                        head: None,
                        body: None,
                        end: None,
                        note: None,
                        deadline: Instant::now() + WAIT_END,
                    },
                );
            }
            Ev::Head(h) => {
                if let Some(key) = self.cur.get(&h.id).cloned() {
                    if let Some(p) = self.map.get_mut(&key) {
                        p.head = Some(h.head);
                    }
                }
            }
            Ev::End {
                id,
                ts,
                size,
                err,
                expect_body,
            } => {
                if let Some(key) = self.cur.get(&id).cloned() {
                    if let Some(p) = self.map.get_mut(&key) {
                        p.end = Some(End {
                            ts,
                            size,
                            err,
                            expect_body,
                        });
                        p.deadline = Instant::now() + WAIT_BODY;
                    }
                }
            }
            Ev::Body { id, body } => {
                if let Some(key) = self.cur.get(&id).cloned() {
                    if let Some(p) = self.map.get_mut(&key) {
                        // 每次请求只要一份正文；重定向的上一跳本来也 expect_body=false
                        if p.body.is_none() {
                            p.body = body.map(|b| clip(&b, BODY_SHOW_CHARS));
                        }
                    }
                }
            }
        }
    }

    /// 长连接、被中断的请求永远等不到完成事件：到点强制落块
    fn sweep(&mut self) {
        let now = Instant::now();
        for p in self.map.values_mut() {
            if p.end.is_none() && now >= p.deadline {
                p.end = Some(End {
                    ts: p.ts,
                    size: 0.0,
                    err: None,
                    expect_body: false,
                });
                if p.note.is_none() {
                    p.note = Some(String::from("（未收到响应完成事件，可能仍在传输）"));
                }
            }
        }
    }

    fn force_all(&mut self, why: &str) {
        for p in self.map.values_mut() {
            if p.end.is_none() {
                p.end = Some(End {
                    ts: p.ts,
                    size: 0.0,
                    err: None,
                    expect_body: false,
                });
                p.note = Some(why.to_string());
            }
        }
    }

    /// 按队列顺序把「已经齐了」的块写出去。队首没齐就等——宁可慢一拍，
    /// 也要保证日志里请求的先后顺序和实际发生的一致，否则看调用链会连不上。
    fn flush_ready(&mut self, force: bool) {
        let now = Instant::now();
        loop {
            let Some(key) = self.order.front().cloned() else {
                break;
            };
            let Some(p) = self.map.get(&key) else {
                self.order.pop_front();
                continue;
            };
            let ready = match &p.end {
                None => force,
                Some(e) => {
                    force || !e.expect_body || p.body.is_some() || now >= p.deadline
                }
            };
            if !ready {
                break;
            }
            self.order.pop_front();
            if let Some(p) = self.map.remove(&key) {
                let text = render(&p);
                if self.file.write_all(text.as_bytes()).is_ok() {
                    let _ = self.file.flush();
                    self.bytes += text.len() as u64;
                }
                global().count.fetch_add(1, Ordering::Relaxed);
                // 这个 id 没有更新的一跳了，映射和历史计数一起收掉，别让表无限长
                let is_current = self.cur.get(&p.id).map(|v| *v == key).unwrap_or(false);
                if is_current {
                    self.cur.remove(&p.id);
                    self.jumps.remove(&p.id);
                }
                if self.bytes >= FILE_MAX {
                    self.rotate();
                }
            }
        }
    }
}

fn r_size(head: Option<&Head>) -> f64 {
    head.map(|h| h.size).unwrap_or(0.0)
}

// ---------------- 文本块排版 ----------------

fn render(p: &Pending) -> String {
    let mut s = String::with_capacity(1024);
    s.push_str(&"─".repeat(76));
    s.push('\n');

    // 摘要行：时间 / 资源类型 / 方法 / 状态 / 耗时 / 大小 / MIME
    let status = match &p.head {
        Some(h) if h.status > 0 => match status_word(h.status) {
            Some(w) => format!("{} {}", h.status, w),
            // 少见的码把服务端给的原文带上，省得再去查
            None if !h.text.trim().is_empty() => format!("{} {}", h.status, h.text.trim()),
            None => format!("{}", h.status),
        },
        _ => String::from("---"),
    };
    let ms = match &p.end {
        Some(e) => {
            let d = (e.ts - p.ts).max(0.0) * 1000.0;
            if d >= 0.5 {
                format!("{}ms", d.round() as i64)
            } else {
                String::from("-")
            }
        }
        None => String::from("-"),
    };
    let size = p
        .end
        .as_ref()
        .map(|e| fmt_bytes(e.size))
        .unwrap_or_else(|| String::from("-"));
    let mime = p
        .head
        .as_ref()
        .map(|h| h.mime.trim().to_string())
        .unwrap_or_default();

    s.push_str(&format!(
        "  {}  {:<9} {:<5} →  {}  {:<7} {:<7} {}\n",
        p.at,
        short_kind(&p.kind),
        p.method,
        status,
        ms,
        size,
        mime
    ));

    s.push_str("  ");
    s.push_str(&p.url);
    s.push('\n');

    let mut tags = vec![format!("标签 {}", tab_name(&p.tab))];
    if let Some(h) = &p.head {
        if !h.ip.trim().is_empty() {
            tags.push(format!("IP {}", h.ip.trim()));
        }
        if h.cache {
            tags.push(String::from("来自缓存"));
        }
    }
    if let Some(n) = &p.note {
        if !n.trim().is_empty() {
            tags.push(n.clone());
        }
    }
    if let Some(e) = &p.end {
        if let Some(err) = &e.err {
            tags.push(format!("失败：{err}"));
        }
    }
    s.push_str("  ");
    s.push_str(&tags.join(" · "));
    s.push('\n');

    if !p.headers.is_empty() {
        s.push_str("  请求头\n");
        push_prefixed(&mut s, &p.headers, "      ");
    }
    if let Some(post) = &p.post {
        if !post.trim().is_empty() {
            s.push_str("  请求体\n");
            let (t, cut) = clip(post, BODY_SHOW_CHARS);
            push_prefixed(&mut s, &t, "      ");
            if cut {
                s.push_str("      …（请求体过长，已截断）\n");
            }
        }
    }
    if let Some(h) = &p.head {
        if !h.headers.is_empty() {
            s.push_str("  响应头\n");
            push_prefixed(&mut s, &h.headers, "      ");
        }
    }
    match &p.body {
        Some((t, cut)) if !t.is_empty() => {
            s.push_str("  响应体\n");
            push_prefixed(&mut s, t, "      ");
            if *cut {
                s.push_str("      …（响应体过长，已截断）\n");
            }
        }
        Some(_) => s.push_str("  响应体：（空）\n"),
        None => {
            if let Some(e) = &p.end {
                if e.expect_body {
                    s.push_str("  响应体：（未取到）\n");
                }
            }
        }
    }
    s.push('\n');
    s
}

fn push_prefixed(s: &mut String, text: &str, prefix: &str) {
    for line in text.lines() {
        s.push_str(prefix);
        s.push_str(line);
        s.push('\n');
    }
}

/// webview 的 label 是 `q-tab-2` 这种内部名，日志里给人看的应该是「标签 3」。
/// 数字按 webview 创建顺序+1，跟工具栏上看到的先后一致；解析不出来就照原样打。
fn tab_name(tab: &str) -> String {
    if let Some(rest) = tab.strip_prefix("q-tab-") {
        if let Ok(n) = rest.parse::<u32>() {
            return (n + 1).to_string();
        }
    }
    tab.to_string()
}

/// 状态码后面补一句人话，扫日志时不用背表
fn status_word(code: u16) -> Option<&'static str> {
    Some(match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial",
        301 | 302 | 303 | 307 | 308 => "跳转",
        304 => "未改",
        400 => "参数错",
        401 => "未登录",
        403 => "无权限",
        404 => "不存在",
        405 => "方法错",
        408 => "超时",
        409 => "冲突",
        422 => "校验错",
        429 => "太频繁",
        500 => "服务端错",
        502 => "网关错",
        503 => "不可用",
        504 => "网关超时",
        _ => return None,
    })
}

fn short_kind(kind: &str) -> String {
    if kind.trim().is_empty() {
        String::from("Other")
    } else {
        kind.to_string()
    }
}

fn fmt_bytes(n: f64) -> String {
    if n <= 0.0 {
        return String::from("-");
    }
    if n < 1024.0 {
        format!("{n:.0}B")
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1}KB", n / 1024.0)
    } else {
        format!("{:.2}MB", n / (1024.0 * 1024.0))
    }
}

/// 按字符数裁剪（不是字节），返回 (文本, 是否截断)
fn clip(s: &str, max: usize) -> (String, bool) {
    let mut count = 0;
    for (idx, _) in s.char_indices() {
        if count == max {
            return (s[..idx].to_string(), true);
        }
        count += 1;
    }
    (s.to_string(), false)
}

fn banner(path: &Path) -> String {
    format!(
        "青签内置浏览器抓包日志\n\
         文件：{}\n\
         开始：{}\n\
         说明：每个请求一段，块与块之间用 ─ 分隔；按发生先后排列，\n\
         \x20      耗时从请求发出算到传输结束，大小是传输字节数（压缩后）。\n\
         注意：日志里有 Cookie、Token 和接口明文，不要随手外发。\n\n",
        path.display(),
        now_clock()
    )
}

fn footer() -> String {
    format!("{}\n抓包结束：{}\n", "─".repeat(76), now_clock())
}

fn now_clock() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------------- 读日志（给查看页轮询） ----------------

/// 取日志最后 n 行。文件可能有几十 MB，不能整个读进内存补。
pub(crate) fn tail(n: usize) -> String {
    let Some(path) = log_path() else {
        return String::new();
    };
    tail_file(&path, n).unwrap_or_default()
}

fn tail_file(path: &Path, n: usize) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(String::new());
    }
    // 从尾部按 64KB 往回读，凑够 n+1 个换行为止
    let mut want = n + 1;
    let mut buf: Vec<u8> = Vec::new();
    let mut pos = len;
    let chunk = 64 * 1024u64;
    while pos > 0 && want > 0 {
        let step = chunk.min(pos);
        pos -= step;
        f.seek(SeekFrom::Start(pos))?;
        let mut part = vec![0u8; step as usize];
        f.read_exact(&mut part)?;
        let nl = part.iter().filter(|b| **b == b'\n').count();
        part.extend_from_slice(&buf);
        buf = part;
        want = want.saturating_sub(nl);
    }
    let text = String::from_utf8_lossy(&buf).to_string();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    Ok(lines[start..].join("\n"))
}

/// 在资源管理器里打开日志目录
pub(crate) fn open_dir(app: &AppHandle) -> Result<()> {
    let dir = capture_dir(app)?;
    std::fs::create_dir_all(&dir).ok();
    #[cfg(target_os = "windows")]
    let cmd = "explorer";
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let cmd = "xdg-open";
    std::process::Command::new(cmd)
        .arg(&dir)
        .spawn()
        .map_err(|e| AppError::Platform(format!("打不开目录：{e}")))?;
    Ok(())
}

// ---------------- 挂 CDP 订阅 ----------------

/// 给一个内容 webview 挂上抓包订阅。已经在挂过的标签会直接跳过。
///
/// 必须从**非主线程**调用：`with_webview` 内部要把活儿投递到主线程去做，
/// 主线程里等自己会死锁。
pub(crate) fn attach(wv: &Webview<Wry>, label: &str) {
    {
        let mut set = global()
            .attached
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !set.insert(label.to_string()) {
            return;
        }
    }

    let wv = wv.clone();
    let label = label.to_string();
    let scan = label.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("q-cap-attach-{scan}"))
        .spawn(move || {
            #[cfg(target_os = "windows")]
            {
                let lbl = scan.clone();
                if let Err(e) = wv.with_webview(move |pw| win::install(pw, &lbl)) {
                    crate::diag::log("capture", &format!("{scan} 挂 CDP 失败：{e}"));
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = (&wv, &scan);
            }
        });
    if spawned.is_err() {
        // 线程起不来就把占位撤掉，下次还有机会重挂
        let mut set = global()
            .attached
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        set.remove(label.as_str());
    }
}

/// 浏览器窗口关掉时清空：标签名会从 0 重新排，留着旧记录会让新标签挂不上
pub(crate) fn reset_attached() {
    global()
        .attached
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

// ---------------- Windows：CDP 对接 ----------------

#[cfg(target_os = "windows")]
mod win {
    use super::*;
    use serde_json::Value;
    use std::sync::Arc;
    use tauri::webview::PlatformWebview;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2DevToolsProtocolEventReceiver,
    };
    use webview2_com::{
        take_pwstr, CallDevToolsProtocolMethodCompletedHandler,
        DevToolsProtocolEventReceivedEventHandler,
    };
    use windows::core::{HSTRING, PWSTR};

    /// 每个 webview 一份：requestId → (资源类型, MIME)，
    /// 用来在 loadingFinished 时判断「值不值得去拉响应体」。
    type Meta = Arc<Mutex<HashMap<String, (String, String)>>>;

    /// 事件接收器要比函数活得久：丢早了 WebView2 那边可能收不到回调。
    /// windows-rs 的 COM 接口不实现 Send，塞不进 static，所以这里刻意不释放
    /// 它持有的那份引用——每个标签 4 个接收器，泄漏量可以忽略，换来的是
    /// 订阅一直有效，直到 webview 自己被销毁。
    fn keep_alive(recv: ICoreWebView2DevToolsProtocolEventReceiver) {
        std::mem::forget(recv);
    }

    pub(super) fn install(pw: PlatformWebview, label: &str) {
        if let Err(e) = install_inner(pw, label) {
            crate::diag::log("capture", &format!("{label} CDP 安装失败：{e}"));
        }
    }

    fn install_inner(pw: PlatformWebview, label: &str) -> std::result::Result<(), String> {
        let core = unsafe { pw.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
        let meta: Meta = Arc::new(Mutex::new(HashMap::new()));

        // 1) 请求发出
        {
            let recv = unsafe {
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.requestWillBeSent"))
            }
            .map_err(|e| e.to_string())?;
            let lbl = label.to_string();
            let m = meta.clone();
            let h = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_s, args| {
                if let Some(json) = event_json(args.as_ref()) {
                    on_request(&lbl, &m, &json);
                }
                Ok(())
            }));
            let mut token = 0i64;
            unsafe { recv.add_DevToolsProtocolEventReceived(&h, &mut token) }
                .map_err(|e| e.to_string())?;
            keep_alive(recv);
        }

        // 2) 响应头到达
        {
            let recv = unsafe {
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.responseReceived"))
            }
            .map_err(|e| e.to_string())?;
            let m = meta.clone();
            let h = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_s, args| {
                if let Some(json) = event_json(args.as_ref()) {
                    on_response(&m, &json);
                }
                Ok(())
            }));
            let mut token = 0i64;
            unsafe { recv.add_DevToolsProtocolEventReceived(&h, &mut token) }
                .map_err(|e| e.to_string())?;
            keep_alive(recv);
        }

        // 3) 传输结束（能拉到响应体就在这儿拉）
        {
            let recv = unsafe {
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.loadingFinished"))
            }
            .map_err(|e| e.to_string())?;
            let m = meta.clone();
            let c = core.clone();
            let h = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_s, args| {
                if let Some(json) = event_json(args.as_ref()) {
                    on_finished(&m, &c, &json);
                }
                Ok(())
            }));
            let mut token = 0i64;
            unsafe { recv.add_DevToolsProtocolEventReceived(&h, &mut token) }
                .map_err(|e| e.to_string())?;
            keep_alive(recv);
        }

        // 4) 传输失败（被中断、DNS 失败、证书错、被拦）
        {
            let recv = unsafe {
                core.GetDevToolsProtocolEventReceiver(&HSTRING::from("Network.loadingFailed"))
            }
            .map_err(|e| e.to_string())?;
            let m = meta.clone();
            let h = DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_s, args| {
                if let Some(json) = event_json(args.as_ref()) {
                    on_failed(&m, &json);
                }
                Ok(())
            }));
            let mut token = 0i64;
            unsafe { recv.add_DevToolsProtocolEventReceived(&h, &mut token) }
                .map_err(|e| e.to_string())?;
            keep_alive(recv);
        }

        // 打开网络域与运行时域（控制台/异常）。参数留空：WebView2 只实现了
        // CDP 的一个子集，多传字段有被拒的风险，而默认缓冲够用。
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_hr, _r| Ok(())));
        unsafe {
            core.CallDevToolsProtocolMethod(
                &HSTRING::from("Network.enable"),
                &HSTRING::from("{}"),
                &handler,
            )
        }
        .map_err(|e| format!("Network.enable：{e}"))?;
        unsafe {
            core.CallDevToolsProtocolMethod(
                &HSTRING::from("Runtime.enable"),
                &HSTRING::from("{}"),
                &handler,
            )
        }
        .map_err(|e| format!("Runtime.enable：{e}"))?;
        Ok(())
    }

    fn event_json(
        args: Option<&webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2DevToolsProtocolEventReceivedEventArgs>,
    ) -> Option<String> {
        let args = args?;
        let mut p = PWSTR::null();
        unsafe { args.ParameterObjectAsJson(&mut p).ok()? };
        // take_pwstr 顺手把 CoTaskMemAlloc 出来的缓冲释放掉
        let text = take_pwstr(p);
        if text.is_empty() { None } else { Some(text) }
    }

    fn parse(json: &str) -> Option<Value> {
        serde_json::from_str::<Value>(json).ok()
    }

    fn on_request(label: &str, meta: &Meta, json: &str) {
        let Some(v) = parse(json) else { return };
        let Some(id) = v["requestId"].as_str() else {
            return;
        };
        let req = &v["request"];
        let url = req["url"].as_str().unwrap_or("").to_string();
        let kind = v["type"].as_str().unwrap_or("").to_string();
        // WebSocket 没有 response/finish 事件，记下来只是半条，跳过
        if kind == "WebSocket" || skip_url(&url) {
            return;
        }
        if let Ok(mut m) = meta.lock() {
            let mime = v["redirectResponse"]["mimeType"]
                .as_str()
                .unwrap_or("")
                .to_string();
            m.insert(id.to_string(), (kind.clone(), mime));
        }

        let redirect = v.get("redirectResponse").and_then(|r| {
            let status = r["status"].as_u64().unwrap_or(0) as u16;
            if status == 0 {
                return None;
            }
            Some(Head {
                status,
                text: r["statusText"].as_str().unwrap_or("").to_string(),
                mime: r["mimeType"].as_str().unwrap_or("").to_string(),
                headers: headers_text(&r["headers"]),
                cache: r["fromDiskCache"].as_bool().unwrap_or(false),
                ip: r["remoteIPAddress"].as_str().unwrap_or("").to_string(),
                size: r["encodedDataLength"].as_f64().unwrap_or(0.0),
            })
        });

        emit(Ev::Begin {
            tab: label.to_string(),
            id: id.to_string(),
            at: clock(v["wallTime"].as_f64()),
            ts: v["timestamp"].as_f64().unwrap_or(0.0),
            method: req["method"].as_str().unwrap_or("GET").to_string(),
            url,
            kind,
            headers: headers_text(&req["headers"]),
            post: req["postData"].as_str().map(|s| s.to_string()),
            redirect,
        });
    }

    fn on_response(meta: &Meta, json: &str) {
        let Some(v) = parse(json) else { return };
        let Some(id) = v["requestId"].as_str() else {
            return;
        };
        let r = &v["response"];
        let mime = r["mimeType"].as_str().unwrap_or("").to_string();
        if let Ok(mut m) = meta.lock() {
            if let Some(e) = m.get_mut(id) {
                e.1 = mime.clone();
            }
        }
        emit(Ev::Head(HeadEv {
            id: id.to_string(),
            head: Head {
                status: r["status"].as_u64().unwrap_or(0) as u16,
                text: r["statusText"].as_str().unwrap_or("").to_string(),
                mime,
                headers: headers_text(&r["headers"]),
                cache: r["fromDiskCache"].as_bool().unwrap_or(false)
                    || r["fromServiceWorker"].as_bool().unwrap_or(false),
                ip: r["remoteIPAddress"].as_str().unwrap_or("").to_string(),
                size: r["encodedDataLength"].as_f64().unwrap_or(0.0),
            },
        }));
    }

    fn on_finished(meta: &Meta, core: &ICoreWebView2, json: &str) {
        let Some(v) = parse(json) else { return };
        let Some(id) = v["requestId"].as_str() else {
            return;
        };
        let size = v["encodedDataLength"].as_f64().unwrap_or(0.0);
        let (kind, mime) = meta
            .lock()
            .ok()
            .and_then(|mut m| m.remove(id))
            .unwrap_or_default();

        let expect_body = size <= BODY_MAX_BYTES && body_worth(mime.as_str(), kind.as_str());
        emit(Ev::End {
            id: id.to_string(),
            ts: v["timestamp"].as_f64().unwrap_or(0.0),
            size,
            err: None,
            expect_body,
        });
        if expect_body {
            fetch_body(core, id.to_string());
        }
    }

    fn on_failed(meta: &Meta, json: &str) {
        let Some(v) = parse(json) else { return };
        let Some(id) = v["requestId"].as_str() else {
            return;
        };
        if let Ok(mut m) = meta.lock() {
            m.remove(id);
        }
        let mut why = v["errorText"].as_str().unwrap_or("").to_string();
        if v["canceled"].as_bool().unwrap_or(false) {
            why = if why.is_empty() {
                String::from("请求被取消")
            } else {
                format!("{why}（被取消）")
            };
        }
        if let Some(b) = v["blockedReason"].as_str() {
            why = format!("{why}（被拦截：{b}）");
        }
        if why.is_empty() {
            why = String::from("失败");
        }
        emit(Ev::End {
            id: id.to_string(),
            ts: v["timestamp"].as_f64().unwrap_or(0.0),
            size: 0.0,
            err: Some(why),
            expect_body: false,
        });
    }

    /// 这条响应值不值得去拉正文：只看文本类。图片/视频/字体拉了也读不了，
    /// 还会把日志文件撑大。
    fn body_worth(mime: &str, kind: &str) -> bool {
        if !matches!(kind, "XHR" | "Fetch" | "Document" | "Script" | "Other") {
            return false;
        }
        let m = mime.to_ascii_lowercase();
        if m.is_empty() {
            // 没报 MIME 的多半是脚本接口，试一把
            return true;
        }
        m.contains("json")
            || m.starts_with("text/")
            || m.contains("javascript")
            || m.contains("xml")
            || m.contains("x-www-form-urlencoded")
            || m.contains("graphql")
    }

    fn on_console(label: &str, json: &str) {
        let Some(v) = parse(json) else { return };
        let kind = v["type"].as_str().unwrap_or("log").to_string();
        let mut parts: Vec<String> = Vec::new();
        if let Some(args) = v["args"].as_array() {
            for a in args {
                let text = a["description"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| a["value"].as_str().map(str::to_string))
                    .unwrap_or_else(|| a["value"].to_string());
                parts.push(text);
            }
        }
        push_page_event(label, "console", format!("{kind} {}", parts.join(" ")));
    }

    fn on_exception(label: &str, json: &str) {
        let Some(v) = parse(json) else { return };
        let d = &v["exceptionDetails"];
        let mut text = d["text"].as_str().unwrap_or("").to_string();
        if let Some(desc) = d["exception"]["description"].as_str() {
            text.push_str(&format!(" {desc}"));
        }
        if let Some(url) = d["url"].as_str() {
            let line = d["lineNumber"].as_i64().unwrap_or(0) + 1;
            text.push_str(&format!("（{url}:{line}）"));
        }
        push_page_event(label, "exception", text);
    }

    fn fetch_body(core: &ICoreWebView2, id: String) {
        let params = format!("{{\"requestId\":{}}}", json_quote(&id));
        let rid = id.clone();
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |hr, resp| {
            let body = if hr.is_ok() {
                serde_json::from_str::<Value>(&resp).ok().and_then(|v| {
                    // base64Encoded=true 说明是二进制，读不成人话，直接当没取到
                    if v["base64Encoded"].as_bool().unwrap_or(false) {
                        return None;
                    }
                    v["body"].as_str().map(|s| s.to_string())
                })
            } else {
                None
            };
            emit(Ev::Body {
                id: rid.clone(),
                body,
            });
            Ok(())
        }));
        unsafe {
            core.CallDevToolsProtocolMethod(
                &HSTRING::from("Network.getResponseBody"),
                &HSTRING::from(params.as_str()),
                &handler,
            )
        }
        .ok();
    }

    fn json_quote(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    /// CDP 的 headers 是个扁平对象，拍成「名字: 值」的多行文本
    fn headers_text(v: &Value) -> String {
        let Some(obj) = v.as_object() else {
            return String::new();
        };
        let mut lines: Vec<String> = Vec::new();
        for (k, val) in obj {
            let lower = k.to_ascii_lowercase();
            if HEADER_SKIP.contains(&lower.as_str()) {
                continue;
            }
            let text = val
                .as_str()
                .unwrap_or("")
                .replace('\r', "")
                .replace('\n', " ");
            lines.push(format!("{k}: {text}"));
        }
        let joined = lines.join("\n");
        let (text, cut) = clip(&joined, HEAD_SHOW_CHARS);
        if cut {
            format!("{text}\n…（头过长，已截断）")
        } else {
            text
        }
    }
}

/// 把 CDP 的 wallTime（epoch 秒）排成「时:分:秒.毫秒」
fn clock(wall: Option<f64>) -> String {
    use chrono::TimeZone as _;
    let secs = wall.unwrap_or_else(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        now.as_secs_f64()
    });
    let whole = secs.trunc() as i64;
    let nanos = ((secs - secs.trunc()) * 1_000_000_000.0).clamp(0.0, 999_999_999.0) as u32;
    match chrono::Local.timestamp_opt(whole, nanos) {
        chrono::LocalResult::Single(dt) => dt.format("%H:%M:%S%.3f").to_string(),
        _ => String::from("--:--:--.---"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_counts_chars_not_bytes() {
        let (t, cut) = clip("中文字符", 3);
        assert_eq!(t, "中文字");
        assert!(cut);

        let (t, cut) = clip("abc", 10);
        assert_eq!(t, "abc");
        assert!(!cut);
    }

    #[test]
    fn bytes_format() {
        assert_eq!(fmt_bytes(0.0), "-");
        assert_eq!(fmt_bytes(512.0), "512B");
        assert_eq!(fmt_bytes(2048.0), "2.0KB");
        assert_eq!(fmt_bytes(3.0 * 1024.0 * 1024.0), "3.00MB");
    }

    #[test]
    fn tail_reads_from_end() {
        let dir = std::env::temp_dir().join(format!("q-cap-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.log");
        let mut body = String::new();
        for i in 0..2000 {
            body.push_str(&format!("line {i}\n"));
        }
        std::fs::write(&p, body).unwrap();
        let got = tail_file(&p, 3).unwrap();
        assert_eq!(got, "line 1997\nline 1998\nline 1999");
        std::fs::remove_dir_all(&dir).ok();
    }
}
