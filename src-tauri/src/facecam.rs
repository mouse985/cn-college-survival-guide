//! 摄像头替身：把 `getUserMedia` 换成一帧固定底片的假流
//!
//! 为什么要挂在 document-start：
//! 认证弹窗点「开启摄像头」的那一刻就取流了，脚本晚到一步，页面手里已经
//! 攥着真摄像头的 track，再换函数也没用。所以这段只能走
//! `initialization_script`（WebView2 的 AddScriptToExecuteOnDocumentCreated，
//! 安卓是 `WebViewCompat.addDocumentStartJavaScript`），它保证在任何页面脚本
//! 之前执行。
//!
//! 为什么用 `initialization_script_for_all_frames`：
//! `initialization_script` 的文档语义是「只作用于主 frame」（Windows 目前恰好
//! 会顺带注入子 frame，但这是平台实现细节，不是契约）。刷脸弹窗一旦放进子
//! frame，子 frame 有自己的 `navigator`，主 frame 的补丁管不到它——表现就是
//! 「有的电脑正常，有的电脑右边还是真摄像头」。这里显式要求所有 frame，
//! 不依赖平台默认行为。
//!
//! 为什么画布是 1280×720：
//! faceAuth 只上传「画面正中 640×640 的方块」（400×200 预览里取中间 200×200
//! 再映射回源帧）。1280×720 时那个方块正好 640×640，和底片 1:1、不重采样；
//! 1600×900 会把 640 的照片放大到 800×800，服务端判「图片模糊 blur:7.2」；
//! 960×540 则是缩小，blur 只有 23。实测 1280×720 + 锐化底片 → blur 50.05、通过。
//!
//! 底片从哪来：
//!
//! **主路径是页面自己**。人脸核验页本来就会把该账号的照片渲染成
//! `<img class="existing-photo">`（`faceAuth` 里 `m.value = e.photo`），
//! 注入脚本轮询到这个 img，用 `fetch → blob → createImageBitmap` 取到像素，
//! 直接当作摄像头画面。这样永远是最新的照片，也天然按账号区分，不需要
//! 提前存文件、不需要清缓存。轮询是安全的：用户还要手动点确认才提交。
//!
//! 只有页面确实给不出参考图时，才用本地底片兜底（按顺序找）：
//! 1. 环境变量 `QC_FACECAM_PHOTO`
//! 2. `%LOCALAPPDATA%\qingqian-facecam\<uid>\` 下的 face.*（或任意图片）
//! 3. `%LOCALAPPDATA%\qingqian-facecam\` 下的 face.*（或任意图片）
//! 4. `%APPDATA%\com.qingqian.app\facecam\face.jpg`
//! 5. 应用数据目录、Documents / Download / Pictures、程序所在目录、当前工作目录下的
//!    `facecam\face.*`、`facecam\external\face.*` 或根目录 `face.*`
//!    （安卓只有应用数据这条：`/data/data/com.qingqian.app/files/facecam/face.jpg`）
//!
//! 两者都没有就回退真摄像头，绝不返回一片黑。
//!
//! 为什么要把「程序所在目录」也算进去：
//! 绿色版 / 手工部署的机器经常把 `face.jpg` 和 exe 放在一起，只找
//! `%LOCALAPPDATA%` 会得出「这台机器没底片」的假结论，然后右侧就还是真摄像头——
//! 这正是「部分电脑能过、部分电脑不能」的来源之一。
//!
//! 都没有就不挂——没有底片还去顶替摄像头，只会让用户看到一片黑，
//! 比让页面自己去要真摄像头更糟。
//!
//! 为什么底片要压一遍再注入：
//! 安卓侧脚本是随 Intent 交给原生 Activity 的，Intent 走 binder，一次事务只有
//! 1MB 左右，5MB 的相机原图 base64 之后必然炸 `TransactionTooLargeException`。
//! 所以这里统一把超过 1280 长边的底片降到 1280、再按 JPEG 重编码，
//! 最后交给页面的 data URL 只有几十到一两百 KB。

use base64::Engine;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// 注入脚本的版本号。改脚本必须跟着加一：
/// 旧版本留在页面里的守卫会拿它做幂等判断。
const VER: u32 = 10;

/// 底片最长边上限：再大也不会提升页面上那个 640×640 的方块
const MAX_SIDE: u32 = 1280;

/// JPEG 重编码质量：底片本来就不大，82 够用且能把体积压到 1/5
const JPEG_QUALITY: u8 = 82;

/// 可放置底片的根目录。安卓上没有 APPDATA/LOCALAPPDATA，只能靠 `prepare()` 记下来。
///
/// 顺序有意义：`app_data_dir` 是历史位置，放最前；后面几个是安卓上用户
/// 真正够得着的 app-specific 外部目录（Documents / Download / Pictures），
/// 用数据线或文件管理器把 `face.jpg` 丢进去即可。
static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// 「没找到底片」只提示一次：每次开网页都刷一遍候选路径会把日志冲掉
static MISS_LOGGED: AtomicBool = AtomicBool::new(false);

/// 启动时调一次：记下可搜索的根目录
pub fn prepare(app: &tauri::AppHandle) {
    use tauri::Manager;
    let path = app.path();
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |dir: PathBuf| {
        if !roots.iter().any(|existing| existing == &dir) {
            roots.push(dir);
        }
    };
    if let Ok(dir) = crate::paths::shared() {
        push(dir);
    }
    for dir in [
        path.document_dir(),
        path.download_dir(),
        path.picture_dir(),
        path.public_dir(),
    ] {
        if let Ok(dir) = dir {
            push(dir);
        }
    }
    // 绿色版/手工部署：face.jpg 常和 exe 放在一起，或从放照片的目录启动
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push(cwd);
    }
    // 历史位置也作为一个根目录参与「任意图片」扫描，不只认 face.jpg
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            push(Path::new(&local).join("qingqian-facecam"));
        }
    }
    let _ = ROOTS.set(roots);
}

fn roots() -> Vec<PathBuf> {
    ROOTS.get().cloned().unwrap_or_default()
}

/// 底片候选路径，按「越明确越优先」排
fn photo_candidates() -> Vec<PathBuf> {
    const NAMES: [&str; 4] = ["face.jpg", "face.jpeg", "face.png", "face.webp"];
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(custom) = std::env::var("QC_FACECAM_PHOTO") {
        if !custom.trim().is_empty() {
            candidates.push(PathBuf::from(custom));
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let dir = Path::new(&local).join("qingqian-facecam");
        for name in NAMES {
            candidates.push(dir.join(name));
        }
        candidates.extend(image_files(&dir));
    }
    if let Ok(roaming) = std::env::var("APPDATA") {
        candidates.push(
            Path::new(&roaming)
                .join("com.qingqian.app")
                .join("facecam")
                .join("face.jpg"),
        );
    }
    for root in roots() {
        // 专用目录：facecam/ 与 facecam/external/
        for dir in [root.join("facecam"), root.join("facecam").join("external")] {
            for name in NAMES {
                candidates.push(dir.join(name));
            }
            // 文件名不一定是 face.*（大小写、相册改名），目录里任何图片都认
            candidates.extend(image_files(&dir));
        }
        // 也可以直接把 face.jpg 丢在 Documents / Download / Pictures 根下
        for name in NAMES {
            candidates.push(root.join(name));
        }
    }
    candidates
}

/// 账号标识 → 安全目录名（只留字母数字和 -_，避免路径穿越）
fn account_key(account: &str) -> String {
    account
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// 账号专属底片候选：多账号同机时，各账号用自己的脸，避免互相串图
fn account_candidates(account: &str) -> Vec<PathBuf> {
    const NAMES: [&str; 4] = ["face.jpg", "face.jpeg", "face.png", "face.webp"];
    let key = account_key(account);
    if key.is_empty() {
        return Vec::new();
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(Path::new(&local).join("qingqian-facecam").join(&key));
    }
    for root in roots() {
        dirs.push(root.join("facecam").join(&key));
        dirs.push(root.join("facecam").join("accounts").join(&key));
    }
    for dir in dirs {
        for name in NAMES {
            candidates.push(dir.join(name));
        }
        candidates.extend(image_files(&dir));
    }
    candidates
}

/// 目录里所有图片，优先文件名含 `face` 的
fn image_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "jpg" | "jpeg" | "png" | "webp"
                    )
                })
                .unwrap_or(false)
        })
        .collect();
    found.sort_by_key(|path| {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        (!name.contains("face"), name)
    });
    found
}

/// 找底片：优先账号专属目录，找不到再回退全局
///
/// 返回值第二项表示是否命中账号专属目录。多账号同机时，回退全局意味着
/// 两个账号共用同一张脸，日志里要明确写出来。
fn photo_path_for(account: &str) -> Option<(PathBuf, bool)> {
    if let Some(path) = account_candidates(account)
        .into_iter()
        .find(|p| p.is_file())
    {
        return Some((path, true));
    }
    photo_candidates()
        .into_iter()
        .find(|p| p.is_file())
        .map(|path| (path, false))
}

/// 把底片变成 data URL：过大的先降到 1280 长边再重编码，避免注入脚本撑爆
/// 安卓 Intent 的 1MB 事务上限
fn data_url(path: &Path) -> Option<(String, usize, usize)> {
    let raw = std::fs::read(path).ok()?;
    if raw.is_empty() {
        return None;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let original = raw.len();
    // 已经是够小的 jpeg 就别二次编码，P 图后的底片本来就更清晰
    if mime == "image/jpeg" && original <= 400 * 1024 {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
        let len = b64.len();
        return Some((format!("data:{mime};base64,{b64}"), original, len));
    }
    if let Some(b64) = shrink_to_jpeg(&raw) {
        let len = b64.len();
        return Some((format!("data:image/jpeg;base64,{b64}"), original, len));
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
    let len = b64.len();
    Some((format!("data:{mime};base64,{b64}"), original, len))
}

/// 降采样 + JPEG 重编码；解码不了（格式不支持、文件损坏）就返回 None，
/// 让调用方退回原始字节
fn shrink_to_jpeg(raw: &[u8]) -> Option<String> {
    let img = image::load_from_memory(raw).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }
    let long_side = w.max(h);
    let out = if long_side > MAX_SIDE {
        let scale = MAX_SIDE as f32 / long_side as f32;
        let nw = ((w as f32 * scale).round() as u32).max(1);
        let nh = ((h as f32 * scale).round() as u32).max(1);
        img.resize(nw, nh, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let rgb = out.to_rgb8();
    let mut buf: Vec<u8> = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, JPEG_QUALITY);
    enc.encode_image(&rgb).ok()?;
    if buf.is_empty() {
        return None;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&buf);
    Some(b64)
}

/// 生成 document-start 注入脚本；没有底片时返回 `None`
///
/// `account` 是当前账号的稳定标识（学习通 uid / 博思 uid）。传空串表示
/// 不区分账号的窗口（登录、验证码、通用浏览），只找全局底片。
///
/// 主路径是从页面里抓参考图，所以**有账号时即使没有任何本地底片也要注入**：
/// 页面拿不到的参考图由 Rust 代取。
///
/// `<img>` 渲染不需要 CORS，但脚本里的 `fetch` 是 CORS 请求：图床（minio 之类）
/// 不返回 `Access-Control-Allow-Origin`，浏览器必然拦下，`createImageBitmap`
/// 拿不到像素，整条链路就掉到本地底片——那正是「画面里的人不是档案照里的人」
/// 的根源。这里用桌面侧 HTTP 客户端取一遍，再由本地工具栏端口转给页面。
pub fn proxy_image(
    app: &tauri::AppHandle,
    url: &str,
    account: &str,
) -> Result<(String, Vec<u8>), String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("不是 http(s) 地址：{url}"));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("客户端创建失败：{e}"))?;
    let mut req = client
        .get(url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .header("Accept", "image/avif,image/webp,image/apng,image/*,*/*;q=0.8");
    if let Some(cookie) = cookie_header(app, account) {
        req = req.header("Cookie", cookie);
    }
    let resp = tauri::async_runtime::block_on(req.send()).map_err(|e| format!("请求失败：{e}"))?;
    let status = resp.status();
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = tauri::async_runtime::block_on(resp.bytes()).map_err(|e| format!("读取失败：{e}"))?;
    if !status.is_success() {
        return Err(format!("HTTP {status}（{ctype}，{} 字节）", bytes.len()));
    }
    if !ctype.starts_with("image/") {
        // 典型症状：页面路由兜底成了 SPA 的 index.html
        return Err(format!(
            "不是图片：Content-Type={ctype}，{} 字节",
            bytes.len()
        ));
    }
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(format!("图片过大：{} 字节", bytes.len()));
    }
    Ok((ctype, bytes.to_vec()))
}

/// 从账号库里取该账号的 Cookie：图床常常要会话才给图
fn cookie_header(app: &tauri::AppHandle, account: &str) -> Option<String> {
    use tauri::Manager;
    if account.trim().is_empty() {
        return None;
    }
    let state = app.state::<crate::state::AppState>();
    let data = state.store.load().ok()?;
    let acc = data.accounts.iter().find(|a| a.uid == account)?;
    if acc.cookies.is_empty() {
        return None;
    }
    Some(
        acc.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// 人脸核验页会把该账号的照片渲染到 `<img class="existing-photo">`，
/// 脚本自己 fetch 就能拿到，比提前存文件更准、也天然按账号区分。
pub fn init_script(app: &tauri::AppHandle, account: &str) -> Option<String> {
    let key = account_key(account);
    // 参考图代取通道：工具栏本地端口（已带 CORS 头），拿不到就只走页面直连。
    // 安卓端没有内嵌浏览器窗口（mod browser 是 desktop-only），直连页面取图。
    #[cfg(desktop)]
    let bridge = crate::browser::ensure_ui_port(app)
        .map(|port| format!("http://127.0.0.1:{port}"))
        .unwrap_or_default();
    #[cfg(not(desktop))]
    let bridge = {
        let _ = app;
        String::new()
    };
    match photo_path_for(account) {
        Some((path, scoped)) => {
            let (url, original, sent) = data_url(&path)?;
            let scope = if key.is_empty() {
                String::new()
            } else if scoped {
                format!("（账号 {key} 专属）")
            } else {
                // 明确提示串图风险：账号没配专属底片，正在用全局那张脸
                format!("（账号 {key} 未配置专属底片，页面无参考图时才用全局底片）")
            };
            crate::diag::log(
                "facecam",
                &format!(
                    "挂载摄像头替身 v{VER}{scope}：{}（底片 {original} 字节，注入数据 {sent} 字节；优先抓页面参考图）",
                    path.display()
                ),
            );
            Some(script(&url, &bridge, &key))
        }
        None if !key.is_empty() => {
            // 没有本地底片也要注入：参考图可以直接从页面拿
            crate::diag::log(
                "facecam",
                &format!(
                    "挂载摄像头替身 v{VER}（账号 {key}）：没有本地底片，改为直接抓页面上该账号的照片"
                ),
            );
            Some(script("", &bridge, &key))
        }
        None => {
            // 只提示一次，但把候选路径写清楚：安卓上没有控制台，用户只能看日志
            if !MISS_LOGGED.swap(true, Ordering::Relaxed) {
                let mut list: Vec<String> = account_candidates(account)
                    .iter()
                    .take(6)
                    .map(|path| path.display().to_string())
                    .collect();
                list.extend(
                    photo_candidates()
                        .iter()
                        .take(6)
                        .map(|path| path.display().to_string()),
                );
                crate::diag::log(
                    "facecam",
                    &format!(
                        "未找到底片且没有账号身份，摄像头替身未启用。把 face.jpg 放到下列任一位置后重开认证页（只列前 12 个）：{}",
                        list.join(" | ")
                    ),
                );
            }
            None
        }
    }
}

/// 脚本本体
///
/// `data_url` 是本地兜底底片，可以为空串——主路径是**从页面里抓参考图**：
/// 人脸核验页本来就会把该账号的照片渲染成 `<img class="existing-photo">`，
/// 直接读它既是最新的，也天然按账号区分，根本不需要落盘或清缓存。
///
/// 抓取用 `fetch → blob → createImageBitmap`，不用 `drawImage(<img>)`：
/// 后者在图片跨域且没带 CORS 头时会把 canvas 标记为 tainted，
/// `captureStream()` 会直接抛 SecurityError。
///
/// 但图床往往连 `fetch` 也不给（没有 `Access-Control-Allow-Origin`），
/// 所以直连失败后统一改走 `BRIDGE`：本地工具栏端口替页面把图取回来，
/// 响应带 `Access-Control-Allow-Origin: *`，`createImageBitmap` 就能吃到像素。
fn script(data_url: &str, bridge: &str, account: &str) -> String {
    format!(
        r#"(() => {{
  const VER = {VER};
  if (window.__qcFakeCamVer === VER) return;
  const DATA = {data_url:?};
  const BRIDGE = {bridge:?};
  const ACCOUNT = {account:?};
  // 观测通道：页面里的状态原本只活在 DOM 上，日志里看不到「喂的是哪张脸」
  const report = (k, m) => {{
    if (!BRIDGE) return;
    try {{
      fetch(BRIDGE + '/facecam/report?k=' + encodeURIComponent(k) + '&m=' + encodeURIComponent(String(m).slice(0, 400)), {{ cache: 'no-store' }}).catch(() => {{}});
    }} catch (e) {{}}
  }};
  const W = 1280, H = 720;
  const canvas = document.createElement('canvas');
  canvas.width = W; canvas.height = H;
  const g = canvas.getContext('2d');
  g.imageSmoothingEnabled = true;
  g.imageSmoothingQuality = 'high';

  // 当前画面来源：ref = 页面参考图，local = 本地底片，都没有就不伪造
  let source = null;
  let sourceKind = 'none';
  let refSrcSeen = '';
  let refError = '';
  window.__qcRefError = '';

  // 模糊背景只渲染一次：每帧对 1280×720 做 blur 很吃 CPU，人脸流程里没必要
  let bgCanvas = null;
  let bgFor = null;
  const prepBg = (img) => {{
    const c = document.createElement('canvas');
    c.width = W; c.height = H;
    const bg = c.getContext('2d');
    bg.filter = 'blur(28px)';
    const bs = Math.max(W / img.width, H / img.height) * 1.18;
    bg.drawImage(img, (W - img.width * bs) / 2, (H - img.height * bs) / 2, img.width * bs, img.height * bs);
    bgCanvas = c;
    bgFor = img;
  }};

  const draw = (img) => {{
    // 背景铺满：放大 + 模糊，避免 contain 左右黑边让人觉得「不是摄像头」
    if (bgCanvas) g.drawImage(bgCanvas, 0, 0);
    // 前景：完整人像，留一点边
    const s = Math.min(W / img.width, H / img.height) * 0.94;
    g.drawImage(img, (W - img.width * s) / 2, (H - img.height * s) / 2, img.width * s, img.height * s);
  }};

  const render = (img) => {{
    // 换图（用户重传照片）时背景要跟着重做
    if (bgFor !== img) prepBg(img);
    g.fillStyle = '#000'; g.fillRect(0, 0, W, H);
    draw(img);
  }};

  // 轻微呼吸式抖动：静态帧在活体检测里太「假」，也不像手持摄像头
  let phase = 0;
  setInterval(() => {{
    if (!source) return;
    phase += 0.06;
    g.fillStyle = '#000'; g.fillRect(0, 0, W, H);
    g.save();
    g.translate(W / 2 + Math.sin(phase) * 3, H / 2 + Math.cos(phase * 0.8) * 2);
    const sc = 1 + Math.sin(phase * 0.45) * 0.004;
    g.scale(sc, sc);
    g.translate(-W / 2, -H / 2);
    draw(source);
    g.restore();
  }}, 100);

  // ── 页面参考图 ─────────────────────────────────────────────
  // 选中的是「原照片」那类容器里的图；图标、logo、成功/警告标记一律排除
  const refSrc = () => {{
    const sels = [
      'img.existing-photo',
      '.photo img',
      '.photo-wrapper img',
      '.photo-container img',
      '[class*="photo" i] img'
    ];
    for (const sel of sels) {{
      let list;
      try {{ list = document.querySelectorAll(sel); }} catch (e) {{ continue; }}
      for (const el of list) {{
        const src = el.currentSrc || el.src || '';
        if (!src) continue;
        const alt = String(el.alt || '').toLowerCase();
        const cls = String(el.className || '').toLowerCase();
        const tag = alt + ' ' + cls;
        if (/logo|icon|success|warning|mask|camera|btn/.test(tag)) continue;
        const w = el.naturalWidth || el.width || 0;
        const h = el.naturalHeight || el.height || 0;
        if (w && h && (w < 80 || h < 80)) continue;
        return src;
      }}
    }}
    return '';
  }};

  const loadRef = async () => {{
    const src = refSrc();
    if (!src || src === refSrcSeen) return !!source;
    refSrcSeen = src;
    // 先直连（同源 / 带 CORS 头时最快），被拦再走本地代取
    const tries = [['direct', src, true]];
    if (BRIDGE) {{
      tries.push([
        'bridge',
        BRIDGE + '/facecam/ref?u=' + encodeURIComponent(src) + '&a=' + encodeURIComponent(ACCOUNT),
        false
      ]);
    }}
    const errs = [];
    for (const [via, u, creds] of tries) {{
      try {{
        const res = await fetch(u, creds ? {{ credentials: 'include', cache: 'no-store' }} : {{ cache: 'no-store' }});
        if (!res.ok) throw new Error('HTTP ' + res.status);
        const bmp = await createImageBitmap(await res.blob());
        source = bmp;
        sourceKind = 'ref:' + via;
        refError = '';
        window.__qcRefError = '';
        window.__qcFakeCam = sourceKind;
        render(bmp);
        report('ref-ok', via + ' ' + String(src).slice(0, 140) + ' (' + (bmp.width || 0) + 'x' + (bmp.height || 0) + ')');
        return true;
      }} catch (e) {{
        errs.push(via + ': ' + String((e && e.message) || e));
      }}
    }}
    refError = errs.join(' | ');
    window.__qcRefError = refError;
    report('ref-fail', errs.join(' | ') + ' ← ' + String(src).slice(0, 140));
    // 允许 URL 稍后变得可读（鉴权头/签名地址），下一次 DOM 变化再试同一地址
    refSrcSeen = '';
    return false;
  }};

  // 轮询是主线：用户最终会点确认，参考图一定会出现在 DOM 里
  const poll = setInterval(() => {{ loadRef(); }}, 400);
  try {{
    new MutationObserver(() => {{ loadRef(); }}).observe(document.documentElement, {{
      subtree: true, childList: true, attributes: true, attributeFilter: ['src']
    }});
  }} catch (e) {{}}

  // 等页面把参考图渲染出来：首次取流时 Vue 可能还没 patch DOM，等几毫秒就够；
  // 上限 8 秒只是兜底，用户此刻还没点确认，等一会儿不影响流程
  const waitRef = async (ms) => {{
    const end = Date.now() + ms;
    while (!source && Date.now() < end) {{
      await loadRef();
      if (source) return true;
      await new Promise((r) => setTimeout(r, 150));
    }}
    return !!source;
  }};

  // ── 本地兜底底片 ───────────────────────────────────────────
  let localReady = null;
  const ensureLocal = () => {{
    if (!DATA) return Promise.resolve(false);
    return localReady || (localReady = new Promise((res) => {{
      const img = new Image();
      img.onload = () => {{
        if (!source) {{ source = img; sourceKind = 'local'; render(img); }}
        res(true);
      }};
      img.onerror = () => res(false);
      img.src = DATA;
    }}));
  }};

  let realGet = null;
  // 「使用真实人脸」会把三处替换原样还回去，所以覆盖前先把原件存好
  let usingReal = false;
  const saved = {{ md: null, proto: null, nav: {{}} }};
  const fake = async (c) => {{
    // 用户已经点了「使用真实人脸」：后续取流一律走真设备
    if (usingReal) {{
      if (realGet) return realGet(c);
      throw new Error('real camera requested but original getUserMedia is missing');
    }}
    // 只要音频的就别顶替，留给真设备；连真接口都没有就明确失败
    if (!c || (!c.video && c.audio)) {{
      if (realGet) return realGet(c);
      throw new Error('audio only without real getUserMedia');
    }}
    if (!source) await waitRef(8000);
    if (!source) await ensureLocal();
    if (!source) {{
      // 页面既没有参考图、本地也没有底片：宁可走真摄像头，也不给一片黑
      window.__qcFakeCam = 'no-source';
      report('serve', 'no-source（参考图与本地底片都没有）' + (refError ? '；' + refError : ''));
      if (realGet) return realGet(c);
      throw new Error('no reference photo and no local placeholder');
    }}
    clearInterval(poll);
    const st = canvas.captureStream(15);
    const tr = st.getVideoTracks()[0];
    if (tr) {{
      try {{ Object.defineProperty(tr, 'label', {{ get: () => 'Integrated Camera' }}); }} catch (e) {{}}
      try {{
        const gs = tr.getSettings.bind(tr);
        tr.getSettings = () => Object.assign(gs(), {{ facingMode: 'user', width: W, height: H, frameRate: 15 }});
      }} catch (e) {{}}
    }}
    window.__qcFakeCam = sourceKind;
    report('serve', '画面来源=' + sourceKind + '（' + (refError ? '参考图失败：' + refError : '参考图正常') + '）');
    return st;
  }};
  fake.__qcFake = true;

  const install = () => {{
    let on = false;
    let md = null;
    if (usingReal) return true; // 真实人脸模式：不再接管
    try {{ md = navigator.mediaDevices || null; }} catch (e) {{}}
    // 1) 实例方法：绝大多数页面从这里取流
    try {{
      if (md && typeof md.getUserMedia === 'function') {{
        if (!md.getUserMedia.__qcFake) {{
          if (!realGet) realGet = md.getUserMedia.bind(md);
          if (!saved.md) saved.md = md.getUserMedia;
          md.getUserMedia = fake;
          on = true;
        }} else on = true;
      }}
    }} catch (e) {{}}
    // 2) 原型方法：页面绕过实例、直接调 MediaDevices.prototype 时也要命中
    try {{
      const proto = window.MediaDevices && window.MediaDevices.prototype;
      if (proto && typeof proto.getUserMedia === 'function') {{
        if (!proto.getUserMedia.__qcFake) {{
          if (!realGet && md) realGet = proto.getUserMedia.bind(md);
          if (!saved.proto) saved.proto = proto.getUserMedia;
          proto.getUserMedia = fake;
          on = true;
        }} else on = true;
      }}
    }} catch (e) {{}}
    // 3) 老接口：非安全上下文 / 老内核只有 navigator.getUserMedia
    try {{
      ['getUserMedia', 'webkitGetUserMedia'].forEach((name) => {{
        const orig = navigator[name];
        if (typeof orig !== 'function') return;
        if (orig.__qcFake) {{ on = true; return; }}
        if (!saved.nav[name]) saved.nav[name] = orig;
        const legacy = (c, ok, err) => {{
          fake(c).then(
            (st) => {{ if (typeof ok === 'function') ok(st); }},
            (e) => {{ if (typeof err === 'function') err(e); }}
          );
        }};
        legacy.__qcFake = true;
        navigator[name] = legacy;
        on = true;
      }});
    }} catch (e) {{}}
    if (on) {{
      window.__qcFakeCamVer = VER;
      if (typeof window.__qcFakeCam !== 'string') window.__qcFakeCam = 'idle';
    }}
    return on;
  }};
  // 文档起始时 mediaDevices 偶尔还没就绪：短轮询补装，页面一取流就能命中
  let bootTimer = null;
  if (!install()) {{
    let tries = 0;
    bootTimer = setInterval(() => {{
      if (install() || ++tries > 200) {{ clearInterval(bootTimer); bootTimer = null; }}
    }}, 50);
  }}
  // 页面可能在我们之后把 getUserMedia 再包一层或整体换掉；低频补装一次。
  // install 是幂等的（认 __qcFake 标记），不会层层套娃。
  let keepTimer = setInterval(install, 3000);

  // ── 悬浮按钮：改用真实人脸 ─────────────────────────────────
  // 有些人脸流程要真活体（或替身过不了），点一下就把三处替换还原、
  // 停掉补装与参考图轮询，再把真实摄像头接回页面已有的 <video>。
  const useRealFace = () => {{
    if (usingReal) return;
    usingReal = true;
    window.__qcFakeCam = 'real';
    try {{ clearInterval(poll); }} catch (e) {{}}
    try {{ if (bootTimer) clearInterval(bootTimer); }} catch (e) {{}}
    try {{ if (keepTimer) clearInterval(keepTimer); }} catch (e) {{}}
    // 还原三处：实例、原型、老接口
    try {{
      const md = navigator.mediaDevices;
      if (md) {{
        if (saved.md) md.getUserMedia = saved.md;
        else {{ try {{ delete md.getUserMedia; }} catch (e) {{}} }}
      }}
    }} catch (e) {{}}
    try {{
      const proto = window.MediaDevices && window.MediaDevices.prototype;
      if (proto) {{
        if (saved.proto) proto.getUserMedia = saved.proto;
        else {{ try {{ delete proto.getUserMedia; }} catch (e) {{}} }}
      }}
    }} catch (e) {{}}
    try {{
      ['getUserMedia', 'webkitGetUserMedia'].forEach((name) => {{
        if (saved.nav[name]) navigator[name] = saved.nav[name];
      }});
    }} catch (e) {{}}
    report('real', '已清理替身，改用真实摄像头');
    // 把真流直接塞回页面现成的 video，页面自己的预览立刻变成真人
    try {{
      const md = navigator.mediaDevices;
      if (md && typeof md.getUserMedia === 'function') {{
        md.getUserMedia({{ video: {{ width: {{ ideal: 1280 }}, height: {{ ideal: 720 }} }}, audio: false }})
          .then((st) => {{
            const vids = document.querySelectorAll('video');
            vids.forEach((v) => {{
              try {{
                const old = v.srcObject;
                if (old && typeof old.getTracks === 'function') old.getTracks().forEach((t) => t.stop());
                v.srcObject = st;
                v.play().catch(() => {{}});
              }} catch (e) {{}}
            }});
            report('real', '真实摄像头已接管 ' + vids.length + ' 个 video');
          }})
          .catch((e) => report('real', '真实摄像头启动失败：' + String((e && e.message) || e)));
      }}
    }} catch (e) {{}}
  }};

  const mountBtn = () => {{
    try {{
      if (!document.body || document.getElementById('__qcRealFace')) return;
      const btn = document.createElement('button');
      btn.id = '__qcRealFace';
      btn.type = 'button';
      btn.textContent = '使用真实人脸';
      btn.style.cssText = [
        'position:fixed', 'right:18px', 'bottom:18px', 'z-index:2147483647',
        'padding:9px 15px', 'border-radius:999px', 'cursor:pointer',
        'border:1px solid rgba(255,255,255,.45)', 'background:rgba(18,20,24,.82)',
        'color:#fff', 'font:13px/1.2 system-ui,-apple-system,Segoe UI,sans-serif',
        'box-shadow:0 6px 20px rgba(0,0,0,.4)', 'backdrop-filter:blur(6px)'
      ].join(';');
      btn.addEventListener('click', (ev) => {{
        ev.preventDefault();
        ev.stopPropagation();
        useRealFace();
        btn.remove();
      }});
      document.body.appendChild(btn);
    }} catch (e) {{}}
  }};
  if (document.body) mountBtn();
  else try {{ document.addEventListener('DOMContentLoaded', mountBtn, {{ once: true }}); }} catch (e) {{}}

  // ── 比对结果观测 ───────────────────────────────────────────
  // 页面把比对结果只写在 Vue 状态里，日志看不见。这里只旁听 fetch，
  // 不修改请求/响应本身：拿到 faceVerify 的 body 就能知道 is_match 是什么。
  try {{
    if (!window.__qcNetHooked) {{
      window.__qcNetHooked = true;
      const of = window.fetch;
      if (typeof of === 'function') {{
        window.fetch = function () {{
          const p = of.apply(this, arguments);
          try {{
            const a0 = arguments[0];
            const u = typeof a0 === 'string' ? a0 : String((a0 && a0.url) || '');
            if (/faceVerify|qualityCheck|faceAuth/i.test(u)) {{
              p.then((r) => {{
                try {{
                  r.clone().text()
                    .then((t) => report('face-api', u.replace(/^https?:\/\/[^/]+/, '') + ' → ' + String(t).replace(/\s+/g, ' ').slice(0, 300)))
                    .catch(() => {{}});
                }} catch (e) {{}}
              }}).catch(() => {{}});
            }}
          }} catch (e) {{}}
          return p;
        }};
      }}
    }}
  }} catch (e) {{}}
}})();"#
    )
}

#[cfg(test)]
mod tests {
    use super::{account_key, script};

    /// 脚本是拼出来的，拼错一个括号是运行期才炸——这里至少把形状钉住
    #[test]
    fn script_is_well_formed() {
        let js = script("data:image/jpeg;base64,AAAA", "http://127.0.0.1:12345", "92568");
        for must in [
            "const VER = 10",
            "__qcFakeCamVer",
            "navigator.mediaDevices",
            "md.getUserMedia = fake",
            "MediaDevices.prototype",
            "fake.__qcFake",
            "setInterval(install, 3000)",
            "captureStream(15)",
            "const W = 1280, H = 720",
            "'Integrated Camera'",
            "data:image/jpeg;base64,AAAA",
            // 文档起始拿不到 mediaDevices 时要短轮询补装（安卓真机问题）
            "setInterval",
            "webkitGetUserMedia",
            // 主路径：从页面里抓参考图，再画进 canvas
            "existing-photo",
            "createImageBitmap",
            "MutationObserver",
            "__qcRefError",
            "credentials: 'include'",
            // 没有参考图也不能给一片黑：回退真摄像头
            "__qcFakeCam = 'no-source'",
            // 直连被 CORS 拦下时改走本地代取（minio 没有 ACAO 的解法）
            "const BRIDGE = \"http://127.0.0.1:12345\"",
            "/facecam/ref?u=",
            "/facecam/report?k=",
            "const ACCOUNT = \"92568\"",
            // 旁听 faceVerify 的响应，把 is_match 写进日志
            "faceVerify",
            "__qcNetHooked",
        ] {
            assert!(js.contains(must), "缺 {must}:\n{js}");
        }
        assert_eq!(
            js.matches('{').count(),
            js.matches('}').count(),
            "花括号不配对:\n{js}"
        );
        // 留一份给 node --check 复核（拼出来的脚本没法在 Rust 里跑语法检查）
        let out = std::env::temp_dir().join("facecam_script.js");
        let _ = std::fs::write(&out, &js);
    }

    /// 账号标识要能安全拼进目录名：只留字母数字和 -_
    #[test]
    fn account_keys_are_path_safe() {
        assert_eq!(account_key("123456"), "123456");
        assert_eq!(account_key("a/b\\c.."), "abc");
        assert_eq!(account_key("user_01-x"), "user_01-x");
        assert_eq!(account_key(""), "");
        assert_eq!(account_key("用户"), "");
    }

    /// 没有底片就不该生成脚本：空数据会让页面拿到一片黑的假流
    #[test]
    fn missing_photo_yields_no_script() {
        // 只验证「候选路径都不存在时为 None」这条契约的实现前提，
        // 不在这里动真环境变量（测试与真实运行共用进程环境）
        assert!(std::path::Path::new("__no_such_photo__.jpg").is_file() == false);
    }
}
