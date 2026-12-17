use crate::diag;
use crate::error::{AppError, Result, TransientKind};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 学习通 APP 原生 User-Agent
///
/// taskactivelist 等原生接口只认 APP UA，浏览器 UA 会返回
/// "请用学习通客户端打开活动列表"（HTTP 200 但 activeList 为空）
pub const APP_UA: &str = "Mozilla/5.0 (Linux; Android 16; M332BF) com.chaoxing.mobile/ChaoXingStudy_3_7.0.4_android_phone_10995_342";

/// 网页通道 User-Agent
///
/// 必须与网页登录（`api::login::fanyalogin`）用同一个值：Cookie 是这条身份签发的，
/// 播放上报若改用 APP UA，服务端看到的是「同一会话、两套客户端」的指纹突变。
/// APP UA 只保留给真正只认客户端的原生接口（taskactivelist 等）。
pub const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                          (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// 账号级风控页特征文本
pub const RISK_CONTROL_TEXT: &str = "很抱歉，您所浏览的页面暂时不能访问";

/// 权限网关拒绝页特征文本
///
/// 与 `RISK_CONTROL_TEXT` 不是同一页：这一页是「这个请求的身份/入口不被该接口接受」，
/// 风控页是「账号本身被临时限制」。
///
/// `gas/*` 这类原生接口就是用它来按 UA 分流的：浏览器 UA 一律 403 + 这一页，
/// APP UA 才 200（同一份 Cookie、同一门课，两个 UA 各请求一次即可复现）。
/// 所以看到这一页不要去怀疑登录态或课程权限，先看请求走的是哪条通道。
pub const NO_PERMISSION_TEXT: &str = "很抱歉，您没有权限访问这个页面";

/// 网页通道最小请求间隔
///
/// 学习通对网页通道（backclazzdata、newsign/preSign 等 *.chaoxing.com 页面域）
/// 有行为风控：短时间内的并发/连发会被判定为脚本，返回「请勿频繁操作」
/// 甚至整账号被拉进风控页。原生通道 ppt/activeAPI 没有这条限制，
/// 所以两条通道必须分开限速——只给网页通道加闸门。
const WEB_MIN_INTERVAL: Duration = Duration::from_millis(1500);

/// 抖动上限：固定节奏本身也是可被识别的机器特征，加 0~600ms 随机偏移
const WEB_JITTER_MS: u64 = 600;

/// 原生通道最小请求间隔
///
/// 以前只有网页通道限速，理由是「gas/* 是 APP 原生接口、APP 自己也会连发」。
/// 但任务点扫描是**串行连扫**：一章一次 `gas/knowledge`，几十章的课程会在几秒内
/// 打出一串请求，节奏比真实 APP 浏览快得多——验证码就是这么触发的。
///
/// 600ms + 0~300ms 抖动：单次扫描会慢一些，但换掉的是「扫到一半被验证码打断」。
const NATIVE_MIN_INTERVAL: Duration = Duration::from_millis(600);
const NATIVE_JITTER_MS: u64 = 300;

/// 拼接完整错误链。reqwest 顶层错误只说 "error sending request"，
/// 真实原因（TimedOut / ConnectionReset / DNS）在 source 链里，必须带出来才能诊断。
pub(crate) fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut cur = e.source();
    while let Some(s) = cur {
        msg.push_str(&format!(" ← {s}"));
        cur = s.source();
    }
    msg
}

/// 单账号 HTTP 客户端：手工管理 Cookie（每账号独立，信息隔离的核心）
pub struct ChaoxingClient {
    /// 原生通道：APP UA（只给真正只认客户端的接口，如 taskactivelist）
    http: reqwest::Client,
    /// 网页通道：浏览器 UA
    ///
    /// 网页域的 Cookie 是网页登录（`api::login::fanyalogin`）用浏览器 UA 签发的，
    /// 拿 APP UA 去访问同一批 `*.chaoxing.com` 页面，服务端看到的是
    /// 「同一会话、两套客户端」的指纹突变——这正是行为风控最先挑的特征。
    /// 单独建一个 Client 而不是每次请求覆盖 User-Agent，是为了让两条身份
    /// 在传输层就隔离干净，不依赖「请求头有没有覆盖默认头」这种细节。
    web_http: reqwest::Client,
    /// 心跳专用通道：不复用空闲连接 + 收紧超时
    ///
    /// 手机挂后台时进程会被冻结，池里的空闲连接没人探活；解冻后 NAT 映射、网关会话
    /// 往往早已失效，复用它就是在「写请求」阶段被本地协议栈中止（ECONNABORTED）。
    /// 心跳一分钟才一次，复用省下的那点握手毫无意义，所以这条通道
    /// `pool_max_idle_per_host(0)`：每次都用全新连接，从根上不存在「复用死连接」。
    ///
    /// 超时也按「必须在一次唤醒窗口内收敛」来定（普通接口是 20 秒）：
    /// 20 秒 × 4 次远超任何唤醒窗口，跑出去的那几次注定半冻结失败。
    heartbeat_http: reqwest::Client,
    /// 上传通道：multipart 送的是整份 Word / 截图（十几 MB），
    /// 不能沿用普通接口那 20 秒的总超时。
    ///
    /// 2026-11-13 实测：一份作业在 `pan-yz` 的 token 请求上 20 秒超时，
    /// 整份作业被判失败、队列停下——一次瞬时抖动就把已经答完的题全丢了。
    upload_http: reqwest::Client,
    cookies: Mutex<BTreeMap<String, String>>,
    /// 网页通道闸门：记录上一次网页请求的发起时刻。
    /// 用异步 Mutex 而不是信号量，是为了让「取时间 → 等待 → 发请求」整段
    /// 串行化：同一账号同一时刻最多只有 1 个网页请求在飞，天然满足间隔要求。
    web_gate: tokio::sync::Mutex<Option<Instant>>,
    /// 原生通道闸门：与 `web_gate` 同样的串行语义，但间隔更短。
    /// 两条通道各自排队，互不拖累：网页页面慢，原生接口不该被它拖到 1.5 秒一个。
    native_gate: tokio::sync::Mutex<Option<Instant>>,
}

impl ChaoxingClient {
    pub fn new(cookies: BTreeMap<String, String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(APP_UA)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::Http(format!("构建 HTTP 客户端失败: {e}")))?;
        let web_http = reqwest::Client::builder()
            .user_agent(WEB_UA)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::Http(format!("构建网页 HTTP 客户端失败: {e}")))?;
        let heartbeat_http = reqwest::Client::builder()
            .user_agent(WEB_UA)
            // 建连 5 秒：手机切网重连通常在这个量级内完成，等更久只会占着唤醒窗口
            .connect_timeout(Duration::from_secs(5))
            // 整体 10 秒：单条心跳的绝对上限，配合重试总预算一起保证能收敛
            .timeout(Duration::from_secs(10))
            // 0 = 响应结束后立刻关闭，不进空闲池：下一次心跳一定是新连接
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| AppError::Http(format!("构建心跳 HTTP 客户端失败: {e}")))?;
        let upload_http = reqwest::Client::builder()
            .user_agent(APP_UA)
            .connect_timeout(Duration::from_secs(10))
            // 整体 120 秒：13MB 的 docx 在 1MB/s 的移动网络也要 13 秒，
            // 再算上 TLS 握手和弱网抖动，20 秒会经常把一次正常上传判成失败。
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| AppError::Http(format!("构建上传 HTTP 客户端失败: {e}")))?;
        Ok(Self {
            http,
            web_http,
            heartbeat_http,
            upload_http,
            cookies: Mutex::new(cookies),
            web_gate: tokio::sync::Mutex::new(None),
            native_gate: tokio::sync::Mutex::new(None),
        })
    }

    /// 网页通道 GET：串行 + 最小间隔 + 抖动，专治行为风控
    ///
    /// 只用于 *.chaoxing.com 的网页页面/接口（课程列表 backclazzdata、
    /// 签到页 newsign/preSign）。原生通道走 `get`，不受此限。
    ///
    /// 传输走 `web_http`（浏览器 UA）：这批页面的 Cookie 是网页登录签发的，
    /// 用 APP UA 访问等于同一会话里突然换了客户端。
    pub async fn get_web(&self, url: &str) -> Result<String> {
        let _gate = self.web_pause().await;
        self.send(self.web_http.get(url), url).await
    }

    /// 网页通道的节流闸：串行 + 最小间隔 + 抖动
    ///
    /// 返回的 Guard 必须由调用方持有到请求结束——「同一账号网页请求串行」
    /// 靠的就是锁在请求期间不释放。
    async fn web_pause(&self) -> tokio::sync::MutexGuard<'_, Option<Instant>> {
        let mut last = self.web_gate.lock().await;
        if let Some(prev) = *last {
            let elapsed = prev.elapsed();
            if elapsed < WEB_MIN_INTERVAL {
                let jitter = Duration::from_millis(now_jitter());
                tokio::time::sleep(WEB_MIN_INTERVAL - elapsed + jitter).await;
            }
        }
        *last = Some(Instant::now());
        last
    }

    fn cookie_header(&self) -> String {
        let map = self.cookies.lock().unwrap();
        map.iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// 当前 Cookie 快照（注入 WebView 用）
    pub fn cookie_map(&self) -> BTreeMap<String, String> {
        self.cookies.lock().unwrap().clone()
    }

    /// 合并 WebView 回传的 Cookie。
    ///
    /// 验证码校验可能让服务端轮换会话标识，不同步回来后续请求就会被判未登录；
    /// 空值按服务端约定视为删除。
    pub fn merge_cookies(&self, incoming: &BTreeMap<String, String>) {
        let mut map = self.cookies.lock().unwrap();
        for (name, value) in incoming {
            if value.is_empty() {
                map.remove(name);
            } else {
                map.insert(name.clone(), value.clone());
            }
        }
    }

    /// GET 请求：附带 Cookie，回写 Set-Cookie（会话保鲜），检测风控页
    ///
    /// 走原生通道，同样串行 + 最小间隔：扫描一门课会连着打 `gas/clazz` 与每章的
    /// `gas/knowledge`，不限速就是几秒内一串请求——验证码的直接诱因。
    pub async fn get(&self, url: &str) -> Result<String> {
        let mut last = self.native_gate.lock().await;
        if let Some(prev) = *last {
            let elapsed = prev.elapsed();
            if elapsed < NATIVE_MIN_INTERVAL {
                let jitter = Duration::from_millis(now_jitter_capped(NATIVE_JITTER_MS));
                tokio::time::sleep(NATIVE_MIN_INTERVAL - elapsed + jitter).await;
            }
        }
        *last = Some(Instant::now());
        self.send(self.http.get(url), url).await
    }

    /// 带 `Accept: */*` 的 GET（云盘 token、换人脸基准两个网关要求这个头）。
    ///
    /// Host 必须保持 URL 自身的域名：学习通网关按 Host 头选后端 vhost，
    /// 把 pan-yz.chaoxing.com 的请求改写成 mooc1.chaoxing.com 会直接落到
    /// 没有该路径的站点，返回 404（网关的 `mooc-p2-*` 错误页）。
    pub async fn get_accept_any(&self, url: &str) -> Result<String> {
        self.send(self.http.get(url).header("Accept", "*/*"), url)
            .await
    }

    /// 心跳（网页通道）：每次都用全新连接，且必须在一次唤醒窗口内收敛
    ///
    /// 身份链是桌面 UA + 播放页 Referer（官方网页播放器 HAR 实测就是这么发的：
    /// 11 条 `multimedia/log` 全带桌面 UA 与 `ananas/modules/video/index.html` 来源页），
    /// 传输上走 `heartbeat_http`：不复用空闲连接（规避解冻后复用死连接）、超时收到 5s/10s。
    pub async fn heartbeat_as_web_player(&self, url: &str, referer: &str) -> Result<String> {
        let req = self
            .heartbeat_http
            .get(url)
            .header("Referer", referer)
            .header("Accept", "*/*");
        self.send(req, url).await
    }

    /// 心跳（客户端通道）：同样是新连接，只把 UA 换回 APP。
    ///
    /// 覆盖请求级 UA 而不是另建 client，是为了让「不复用连接」这条规则
    /// 对两条通道都成立；身份差异仍然在请求本身而不在连接池。
    pub async fn heartbeat_as_app(&self, url: &str) -> Result<String> {
        let req = self
            .heartbeat_http
            .get(url)
            .header(reqwest::header::USER_AGENT, APP_UA)
            .header("Accept", "*/*");
        self.send(req, url).await
    }

    /// 表单 POST：人脸校验接口要求 `X-Requested-With` 与同源 Origin，
    /// 否则即使登录有效也会返回「非法请求」。
    pub async fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<String> {
        let origin = origin_of(url);
        let req = self
            .http
            .post(url)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json, text/javascript, */*; q=0.01")
            .header("Origin", origin)
            .form(form);
        self.send(req, url).await
    }

    /// multipart 上传：官方人脸照片走 pan-yz 的上传接口，字段与浏览器一致。
    /// 和其它请求一样不要改 Host —— pan-yz 的上传路由只认自己的域名。
    pub async fn post_multipart(
        &self,
        url: &str,
        fields: &[(&str, &str)],
        file_name: &str,
        file_bytes: Vec<u8>,
        file_type: &str,
    ) -> Result<String> {
        let mut form = reqwest::multipart::Form::new();
        for (k, v) in fields {
            form = form.text((*k).to_string(), (*v).to_string());
        }
        let part = reqwest::multipart::Part::bytes(file_bytes)
            .file_name(file_name.to_string())
            .mime_str(file_type)
            .map_err(|e| AppError::Api(format!("构造上传文件失败: {e}")))?;
        form = form.part("file", part);
        let req = self.upload_http.post(url).header("Accept", "*/*");
        self.send(req.multipart(form), url).await
    }

    /// 网页通道 urlencoded POST（作业交卷）
    ///
    /// 学习通网页端交卷走的是 `application/x-www-form-urlencoded` + AJAX，
    /// 并且带 `X-Requested-With`、作业页 Referer 和同源 Origin 三个特征头；
    /// 少了它们服务端仍可能接收，但会把提交记成异常来源。
    pub async fn post_form_web(
        &self,
        url: &str,
        form: &[(String, String)],
        referer: &str,
    ) -> Result<String> {
        let req = self
            .web_http
            .post(url)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json, text/javascript, */*; q=0.01")
            .header("Origin", origin_of(url))
            .header("Referer", referer)
            .form(form);
        self.send(req, url).await
    }

    /// APP 通道「页面跳转」GET（WebView 里点链接/`window.location` 打开新页）
    ///
    /// 与 `get_text_with_url` 的差别是三个浏览器特征头：
    /// - `X-Requested-With: com.chaoxing.mobile`（APP WebView 的固定标记）
    /// - `Referer`（上一页；APP 内嵌页的翻页依赖它）
    /// - `Accept: text/html,...`（导航请求，不是接口调用）
    ///
    /// 2026-11-09 抓包对比：同一个 `doHomeWork?...&index=1`，官方 APP 返回第 2 题，
    /// 我们用裸 GET 返回第 1 题。差别就在这几个头，服务端据此判断这是「页面内翻页」。
    pub async fn get_page_app(&self, url: &str, referer: &str) -> Result<(String, String)> {
        let req = self
            .http
            .get(url)
            .header("X-Requested-With", "com.chaoxing.mobile")
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,\
                 image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
            )
            .header("Referer", referer);
        self.fetch_with_url(req, url).await
    }

    /// 同 `get_page_app`，但 UA 由调用方指定
    ///
    /// 考试域部分页面（`exam-ans/android/mtaskmsgspecial`、`exam/phone/task-exam`）会对 UA 做
    /// 「是不是学习通客户端」的判断：安卓 App UA 被挡成「只允许手机学习通APP考试」时，
    /// 换成 iOS Safari 的 UA 反而能拿到真页面。这条通道留给考试链路单独调。
    pub async fn get_page_ua(&self, url: &str, referer: &str, ua: &str) -> Result<(String, String)> {
        let req = self
            .http
            .get(url)
            .header("User-Agent", ua)
            .header("X-Requested-With", "com.chaoxing.mobile")
            .header("accept-language", "zh_CN")
            .header("Upgrade-Insecure-Requests", "1")
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,\
                 image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
            )
            .header("Referer", referer);
        self.fetch_with_url(req, url).await
    }

    /// 网页通道 AJAX GET（返回 JSON 的接口）
    ///
    /// 附件卡片点「下载」时，页面先请求 `/ananas/status/<objectId>` 拿签名地址。
    /// 这个请求必须带 `X-Requested-With` 与模块页 Referer，UA 也必须是浏览器：
    /// 少了它们服务端按普通页面请求处理，返回的不是 JSON。
    pub async fn get_ajax_web(&self, url: &str, referer: &str) -> Result<String> {
        let req = self
            .web_http
            .get(url)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json, text/javascript, */*; q=0.01")
            .header("Referer", referer);
        self.send(req, url).await
    }

    /// 网页通道 AJAX GET，**并且过网页闸门**
    ///
    /// 与 `get_ajax_web` 只差一件事：先拿 `web_pause()` 的闸门。
    /// 附件下载那种「用户点一次、发一次」的请求不需要排队；但活动列表是
    /// 「一次扫描连打几十门课」的接口，不过闸门就等于没有最小间隔，
    /// 1.5 秒那条线形同虚设。
    pub async fn get_ajax_web_gated(&self, url: &str, referer: &str) -> Result<String> {
        let _gate = self.web_pause().await;
        let req = self
            .web_http
            .get(url)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json, text/javascript, */*; q=0.01")
            .header("Referer", referer);
        self.send(req, url).await
    }

    /// APP 通道 urlencoded POST（作业/考试交卷）
    ///
    /// 「作业/考试」页是 APP 内嵌页（`/mooc-ans/android/...`），页面本身就是
    /// APP UA 拉下来的；提交必须沿用同一个身份，否则服务端看到的是
    /// 「同一会话、两个客户端」。所以这里用 `http`（APP UA）而不是 `web_http`。
    pub async fn post_form_app(
        &self,
        url: &str,
        form: &[(String, String)],
        referer: &str,
    ) -> Result<String> {
        let req = self
            .http
            .post(url)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json, text/javascript, */*; q=0.01")
            .header("Origin", origin_of(url))
            .header("Referer", referer)
            .form(form);
        self.send(req, url).await
    }

    /// APP 通道 JSON POST（随堂练习交卷）
    ///
    /// 随堂练习的答案不是表单，而是一整份 `quizList` JSON 数组；
    /// 身份必须与取题的 APP UA 一致。
    pub async fn post_json_app(&self, url: &str, body: &str, referer: &str) -> Result<String> {
        let req = self
            .http
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Accept", "application/json, text/javascript, */*; q=0.01")
            .header("Origin", origin_of(url))
            .header("Referer", referer)
            .body(body.to_string());
        self.send(req, url).await
    }

    /// 下载二进制资源（题干/选项里的图片）
    ///
    /// 图片走 APP 通道并带播放页同源 Referer：学习通的图片 CDN 会校验来源，
    /// 不带 Referer 时返回的不是 403 而是空白占位图，比报错更难排查。
    pub async fn get_bytes(&self, url: &str, referer: &str) -> Result<Vec<u8>> {
        self.fetch_bytes(url, referer, "image/*,*/*;q=0.8").await
    }

    /// 下载题目附件（Word/PDF 等）
    ///
    /// 和图片分开是因为 Accept 必须放开：附件节点看到 `image/*` 会直接拒绝。
    pub async fn get_file(&self, url: &str, referer: &str) -> Result<Vec<u8>> {
        self.fetch_bytes(url, referer, "*/*").await
    }

    async fn fetch_bytes(&self, url: &str, referer: &str, accept: &str) -> Result<Vec<u8>> {
        let req = self
            .http
            .get(url)
            .header("Referer", referer)
            .header("Accept", accept);
        let resp = req
            .header("Cookie", self.cookie_header())
            .send()
            .await
            .map_err(|e| send_error(&e, url))?;
        {
            let mut map = self.cookies.lock().unwrap();
            for (name, value) in set_cookie_entries(resp.headers()) {
                if value.is_empty() {
                    map.remove(&name);
                } else {
                    map.insert(name, value);
                }
            }
        }
        let status = resp.status();
        if !status.is_success() {
            return Err(AppError::Http(format!("HTTP {status} [{url}]")));
        }
        let bytes = resp.bytes().await.map_err(|e| {
            AppError::Transient(
                TransientKind::Broken,
                format!("读取资源内容失败: {}", error_chain(&e)),
            )
        })?;
        Ok(bytes.to_vec())
    }

    /// 拉文本并同时返回最终地址（跟随重定向后的 URL）
    ///
    /// 作业页是否「已提交」不靠页面文案判断：学习通会 302 到
    /// `selectWorkQuestionYiPiYue`，只有最终 URL 是权威信号。
    pub async fn get_text_with_url(&self, url: &str) -> Result<(String, String)> {
        let req = self.http.get(url).header("Accept", "*/*");
        self.fetch_with_url(req, url).await
    }

    /// 发请求并保留最终地址（跟随重定向）
    async fn fetch_with_url(
        &self,
        req: reqwest::RequestBuilder,
        url: &str,
    ) -> Result<(String, String)> {
        let resp = req
            .header("Cookie", self.cookie_header())
            .send()
            .await
            .map_err(|e| send_error(&e, url))?;
        {
            let mut map = self.cookies.lock().unwrap();
            for (name, value) in set_cookie_entries(resp.headers()) {
                if value.is_empty() {
                    map.remove(&name);
                } else {
                    map.insert(name, value);
                }
            }
        }
        let status = resp.status();
        let final_url = resp.url().to_string();
        let text = resp.text().await.map_err(|e| {
            AppError::Transient(
                TransientKind::Broken,
                format!("读取响应体失败: {}", error_chain(&e)),
            )
        })?;
        if !status.is_success() {
            if status == reqwest::StatusCode::FORBIDDEN && text.contains(NO_PERMISSION_TEXT) {
                return Err(AppError::Api(format!(
                    "接口拒绝访问（HTTP 403）[{url}]：该接口不接受当前登录凭证，请重新登录后再试"
                )));
            }
            return Err(AppError::Http(format!("HTTP {status} [{url}]: {text}")));
        }
        if text.contains(RISK_CONTROL_TEXT) {
            return Err(AppError::Api("触发账号级风控页，请暂停请求等待消散".into()));
        }
        Ok((text, final_url))
    }

    /// 统一发请求：带 Cookie、回写 Set-Cookie、非 2xx 直接报错、检测风控页
    async fn send(&self, req: reqwest::RequestBuilder, url: &str) -> Result<String> {
        let t0 = crate::diag::now_ms();
        let out = self.send_inner(req, url).await;
        let cost = crate::diag::now_ms() - t0;
        if cost >= 200 || out.is_err() {
            crate::diag::log(
                "web",
                &format!(
                    "[接口] {cost}ms {}{}",
                    url.chars().take(120).collect::<String>(),
                    if out.is_err() { " 失败" } else { "" }
                ),
            );
        }
        out
    }

    async fn send_inner(&self, req: reqwest::RequestBuilder, url: &str) -> Result<String> {
        let resp = req
            .header("Cookie", self.cookie_header())
            .send()
            .await
            .map_err(|e| send_error(&e, url))?;

        // 服务端可能下发新 Cookie（会话轮换），同步回本地
        {
            let mut map = self.cookies.lock().unwrap();
            for (name, value) in set_cookie_entries(resp.headers()) {
                if value.is_empty() {
                    map.remove(&name);
                } else {
                    map.insert(name, value);
                }
            }
        }

        let status = resp.status();
        let text = resp
            .text()
            .await
            // 读 body 阶段断链只可能是传输层问题：连接在传回响应途中死掉了，
            // 请求本身已被服务端处理，重发是安全的（心跳写的是「当前进度」这一状态）
            .map_err(|e| {
                AppError::Transient(
                    TransientKind::Broken,
                    format!("读取响应体失败: {}", error_chain(&e)),
                )
            })?;

        // 非 2xx 必须带上 URL：人脸流程有四步，不带 URL 无法判断是哪一步被网关拒绝
        if !status.is_success() {
            // 权限网关拒绝时返回的是整页 HTML（约 3KB 的 CSS + 文案）。原样拼进错误信息
            // 会把界面顶爆，也把「哪一步被拒」这个真正有用的信息淹掉。这里改成一句可诊断的话。
            if status == reqwest::StatusCode::FORBIDDEN && text.contains(NO_PERMISSION_TEXT) {
                return Err(AppError::Api(format!(
                    "接口拒绝访问（HTTP 403）[{url}]：该接口不接受当前登录凭证，请重新登录后再试"
                )));
            }
            return Err(AppError::Http(format!("HTTP {status} [{url}]: {text}")));
        }
        if text.contains(RISK_CONTROL_TEXT) {
            return Err(AppError::Api("触发账号级风控页，请暂停请求等待消散".into()));
        }
        Ok(text)
    }
}

/// reqwest 的失败属于哪一类传输层中断；`None` 表示不是传输层问题
///
/// 用 reqwest 自己的分类，不靠匹配错误字符串：文案随库和系统版本变，
/// 而 `is_connect/is_timeout/is_request/is_body` 是库内部按 Kind 判定的稳定语义。
///
/// 判断顺序有讲究：建连超时会同时满足 `is_timeout()` 和 `is_connect()`，
/// 但「连不上」才是准确诊断——这两类的重发节奏是相反的（等 vs 立刻重发）。
fn transient_kind(e: &reqwest::Error) -> Option<TransientKind> {
    if e.is_connect() {
        // TCP/TLS 建连失败：切网后旧路由/旧 DNS 不可用、当前无网络
        Some(TransientKind::Connect)
    } else if e.is_timeout() {
        // 发出了但没等到响应（或建连后响应超时）
        Some(TransientKind::Timeout)
    } else if e.is_request() {
        // 请求写出途中失败；日志里的 ECONNABORTED(103) 落在这一类，
        // 说明 socket 在发之前就已经死了
        Some(TransientKind::Broken)
    } else if e.is_body() {
        // 响应体读到一半断链
        Some(TransientKind::Broken)
    } else {
        None
    }
}

/// 把发送阶段的失败归到对应的错误类
fn send_error(e: &reqwest::Error, url: &str) -> AppError {
    let msg = format!("请求失败 [{url}]: {}", error_chain(e));
    match transient_kind(e) {
        Some(kind) => AppError::Transient(kind, msg),
        None => AppError::Http(msg),
    }
}

/// 按中断类型决定下一次重发前等多久
///
/// - `Broken`：连接已经死了，等待没有任何意义 → 0 秒，立刻用新连接重发；
/// - `Timeout`：网络通但慢 → 1 秒，避免连着把唤醒窗口烧完；
/// - `Connect`：当前很可能没有可用网络 → 2s / 5s / 10s，给系统切换网络的时间。
fn retry_delay(kind: TransientKind, attempt: u32) -> Duration {
    match kind {
        TransientKind::Broken => Duration::ZERO,
        TransientKind::Timeout => Duration::from_secs(1),
        TransientKind::Connect => match attempt {
            0 => Duration::from_secs(2),
            1 => Duration::from_secs(5),
            _ => Duration::from_secs(10),
        },
    }
}

/// 对一过性传输失败做有界重试
///
/// `task` 必须每次重新构造请求：心跳 URL 里的 `_t` 是当次发送的真实毫秒，
/// 重发旧 URL 会被服务端当成过期请求。
/// 只认 `AppError::Transient`：HTTP 状态码、风控页、参数错误重发不会变好，只会放大风控特征。
///
/// `budget` 是整条重试链的总预算，而不只是次数上限。手机后台的唤醒窗口通常只有
/// 10~30 秒，如果只限次数（比如 4 次 × 单次 10 秒），链尾几次注定在半冻结状态里
/// 白跑一遍；超出预算就立刻放弃，把结果交回上层（上层会保留进度、稍后重跑）。
pub async fn retry_transient<T, F, Fut>(attempts: u32, budget: Duration, mut task: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let started = Instant::now();
    let mut attempt = 1u32;
    loop {
        match task().await {
            Ok(v) => return Ok(v),
            Err(AppError::Transient(kind, msg)) if attempt < attempts => {
                let delay = retry_delay(kind, attempt - 1);
                let spent = started.elapsed();
                if spent + delay > budget {
                    diag::log(
                        "http-retry",
                        &format!(
                            "放弃重发：{kind}，已用 {}ms + 待等 {}ms 超出总预算 {}ms: {msg}",
                            spent.as_millis(),
                            delay.as_millis(),
                            budget.as_millis()
                        ),
                    );
                    return Err(AppError::Transient(kind, msg));
                }
                diag::log(
                    "http-retry",
                    &format!(
                        "第 {attempt}/{attempts} 次 {kind}，{}ms 后重发: {msg}",
                        delay.as_millis()
                    ),
                );
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// 取 scheme + host + port，作为表单 POST 的 Origin / 播放页 Referer 前缀
pub(crate) fn origin_of(url: &str) -> String {
    match url.parse::<reqwest::Url>() {
        Ok(u) => {
            let host = u.host_str().unwrap_or_default();
            match u.port() {
                Some(p) => format!("{}://{}:{}", u.scheme(), host, p),
                None => format!("{}://{}", u.scheme(), host),
            }
        }
        Err(_) => String::new(),
    }
}

/// 解析响应里的全部 Set-Cookie → (name, value)
///
/// 只取 `name=value` 段，忽略 Path / Domain / Expires 等属性。
/// value 为空表示服务端下发删除（Expires 置过去时间）。
pub(crate) fn set_cookie_entries(headers: &reqwest::header::HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for value in headers.get_all(reqwest::header::SET_COOKIE) {
        let Ok(s) = value.to_str() else { continue };
        let Some((name, rest)) = s.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let v = rest.split(';').next().unwrap_or("").trim();
        out.push((name.to_string(), v.to_string()));
    }
    out
}

/// 解析 p_auth_token（JWT）的 exp 字段 → unix 秒
///
/// JWT 结构: header.payload.signature，payload 是 base64url 编码的 JSON
pub fn jwt_exp(token: &str) -> Option<i64> {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    json.get("exp")?.as_i64()
}

/// 网页通道抖动：取系统时间的纳秒位做 0~WEB_JITTER_MS 的随机偏移
fn now_jitter() -> u64 {
    now_jitter_capped(WEB_JITTER_MS)
}

/// 按上限取抖动，两条通道共用一个实现
fn now_jitter_capped(max_ms: u64) -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    if max_ms == 0 {
        return 0;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 % max_ms)
        .unwrap_or(0)
}
