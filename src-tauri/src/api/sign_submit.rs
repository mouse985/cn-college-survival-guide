//! 位置签到「网络直发」：坐标直接写进签到报文，完全不经过系统定位
//!
//! 为什么需要单独一条路：
//!
//! 安卓端注入定位只能走系统的 test provider。`Location.isMock` 是
//! `LocationManagerService` 在**分发时**置位的——青签作为发送方既没有权限也没有
//! 时机去清除它，学习通读到 `isMock=true` 后原样打进签到报文，平台侧据此就能打
//! 「疑似虚拟定位」，跟坐标准不准无关。
//!
//! 直发不碰 `LocationManager`：`latitude` / `longitude` / `address` 只是普通表单
//! 字段，由青签自己拼出来，报文里不存在任何 mock 痕迹。
//!
//! 与 `cmd_location.rs` 里的「位置同步」互不影响——那条路往系统定位写坐标，
//! 这条路只发一次 HTTP，两条可以同时开着，也可以一条都不开。

use crate::api::client::ChaoxingClient;
use crate::error::Result;
use md5::{Digest, Md5};
use serde::Serialize;
use std::time::{Duration, Instant};

/// 签到提交入口（学生端 presign 页「签到」按钮打的就是这里）
const SIGN_URL: &str = "https://mobilelearn.chaoxing.com/pptSign/stuSignajax";
/// 签到页：既用来取同源 Referer，也用来捞服务端可能下发的 `enc`
const PRESIGN_URL: &str = "https://mobilelearn.chaoxing.com/newsign/preSign";

/// 两次尝试之间的间隔：连发会被判「请勿频繁操作」，把重试节奏压到人类手速
const ATTEMPT_GAP: Duration = Duration::from_millis(700);

/// 一次直发里最多发几个请求
///
/// 签名候选 × 两种提交方法，5 个候选就有 10 种组合；全试一遍等于拿账号试错，
/// 6 次已经是上限——再往后成功概率不涨，风控计数只涨。
const MAX_ATTEMPTS: usize = 6;

/// 提交通道
///
/// `stuSignajax` 在不同版本上接受的方法不一样：APP 客户端走表单 POST，网页版走
/// XHR GET。两种都是学习通自己的正常通道，换方法不会多留一条异常记录。
#[derive(Clone, Copy)]
enum Transport {
    Post,
    Get,
}

impl Transport {
    /// 只给旧的「按签名算法逐个试」路径用；测距定位只用 POST。
    #[allow(dead_code)]
    fn name(self) -> &'static str {
        match self {
            Transport::Post => "POST",
            Transport::Get => "GET",
        }
    }

    async fn send(
        self,
        client: &ChaoxingClient,
        params: &[(String, String)],
        referer: &str,
    ) -> Result<String> {
        match self {
            Transport::Post => client.post_form_app(SIGN_URL, params, referer).await,
            Transport::Get => {
                let mut url = String::from(SIGN_URL);
                url.push('?');
                for (i, (k, v)) in params.iter().enumerate() {
                    if i > 0 {
                        url.push('&');
                    }
                    url.push_str(k);
                    url.push('=');
                    url.push_str(&urlencoding::encode(v));
                }
                client.get_ajax_web(&url, referer).await
            }
        }
    }
}

/// 签到表单：学习通 App 自己会带的字段一个不少
///
/// `ifTiJiao=1` 是「提交」标记，缺了会被服务端当成预检而不落签到记录；
/// 经纬度保留 6 位小数（约 0.1 米）——再多只是浮点噪声，反而比真机更像算出来的。
fn sign_params(
    active_id: i64,
    uid: &str,
    fid: &str,
    name: &str,
    address: &str,
    lat: f64,
    lng: f64,
    enc: &str,
) -> Vec<(String, String)> {
    vec![
        ("activeId".to_string(), active_id.to_string()),
        ("uid".to_string(), uid.to_string()),
        ("fid".to_string(), fid.to_string()),
        ("name".to_string(), name.to_string()),
        ("clientip".to_string(), String::new()),
        ("latitude".to_string(), format!("{lat:.6}")),
        ("longitude".to_string(), format!("{lng:.6}")),
        ("address".to_string(), address.to_string()),
        ("appType".to_string(), "15".to_string()),
        ("ifTiJiao".to_string(), "1".to_string()),
        ("general".to_string(), "1".to_string()),
        ("sys".to_string(), "1".to_string()),
        ("ls".to_string(), "1".to_string()),
        ("objectId".to_string(), String::new()),
        ("cid".to_string(), String::new()),
        ("tid".to_string(), String::new()),
        ("roleId".to_string(), String::new()),
        ("appRole".to_string(), String::new()),
        ("enc".to_string(), enc.to_string()),
    ]
}

/// 一次直发的结果
///
/// `attempts` 逐条记录每种签名算法的尝试结果——直发的签名规则是服务端下发的，
/// 不同活动/不同版本可能不一样，把每次尝试的原文摆在界面上，比在日志里捞快得多。
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DirectSignOutcome {
    /// 服务端是否接受了这次签到
    pub ok: bool,
    /// 给用户看的一句话结论
    pub message: String,
    /// 服务端最后一次的原始响应
    pub raw: String,
    /// 每种签名算法的尝试记录（`算法 → 结果`）
    pub attempts: Vec<String>,
    /// 实际发出的坐标
    pub lat: f64,
    pub lng: f64,
    /// 实际发出的地址文案
    pub address: String,
}

/// 直发一次位置签到
///
/// 流程：拉一次 presign 页（判定状态 + 取 Referer + 捞 `enc`）→ 按候选签名算法逐个
/// 提交 → 命中成功立刻返回。全部失败时把最后一次原文和尝试记录一起带回界面。
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub async fn submit_location_sign(
    client: &ChaoxingClient,
    uid: &str,
    name: &str,
    fid: &str,
    active_id: i64,
    course_id: i64,
    class_id: i64,
    lat: f64,
    lng: f64,
    address: &str,
) -> Result<DirectSignOutcome> {
    let referer = format!(
        "{PRESIGN_URL}?courseId={course_id}&classId={class_id}&activePrimaryId={active_id}\
         &general=1&sys=1&ls=1&appType=15&uid={uid}&isTeacherViewOpen=0"
    );

    // 1) 先看签到页状态：已签到/已过期就不该再发提交请求（只会换来一条风控记录）。
    //    页面拉不到不阻断直发——提交本身不依赖它，拿不到只意味着 Referer 为空。
    let html = client.get_web(&referer).await.unwrap_or_default();
    if !html.is_empty() {
        if let Some(status) = element_text(&html, "statuscontent") {
            if status.contains("已签到") {
                return Ok(DirectSignOutcome {
                    ok: true,
                    message: "该活动此前已经签到，无需直发".into(),
                    raw: String::new(),
                    attempts: Vec::new(),
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
            if status.contains("已过教师设置的截止时间") {
                return Ok(DirectSignOutcome {
                    ok: false,
                    message: "该活动已过教师设置的截止时间，服务端不再接受签到".into(),
                    raw: String::new(),
                    attempts: Vec::new(),
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
        }
    }

    // 2) 姓名兜底：有些账号登录时只回了 uid，而签到报文必须有姓名。
    //    签到页一般把姓名放在隐藏域里，顺手取一次；真取不到就交空串让服务端回话。
    let mut resolved_name = name.trim().to_string();
    if resolved_name.is_empty() {
        for key in ["name", "userName"] {
            if let Some(found) = hidden_value(&html, key) {
                let found = found.trim().to_string();
                if !found.is_empty() {
                    crate::diag::log("sign", &format!("签到页隐藏域取到姓名（{key}）: {found}"));
                    resolved_name = found;
                    break;
                }
            }
        }
    }
    let name = resolved_name.as_str();

    // 3) 组装候选签名。页面里真下发了 `enc` 就先用它——那是服务端自己算的，
    //    一定对；没有才退回几个已知的拼法逐一试。
    let candidates = enc_candidates(&html, active_id, uid, name, fid, address);

    let mut attempts: Vec<String> = Vec::new();
    let mut last_raw = String::new();
    let mut last_msg = String::new();
    let mut sent = 0usize;

    'probe: for (label, enc) in candidates.iter() {
        // 同一个签名先用 APP 表单 POST，再用网页 XHR GET 走一遍：
        // stuSignajax 在不同版本上接受的方法不一样，而两种方法都属于学习通自己的
        // 正常通道，不会因为换方法多留一条异常记录。
        for transport in [Transport::Post, Transport::Get] {
            if sent >= MAX_ATTEMPTS {
                break 'probe;
            }
            if sent > 0 {
                tokio::time::sleep(ATTEMPT_GAP).await;
            }
            sent += 1;
            let tag = format!("{label}·{}", transport.name());
            let params = sign_params(active_id, uid, fid, name, address, lat, lng, enc);
            let text = match transport.send(client, &params, &referer).await {
                Ok(t) => t,
                Err(e) => {
                    // 网络层失败不再换算法重试：换一个签名也发不出去
                    attempts.push(format!("{tag} → 请求失败: {e}"));
                    return Ok(DirectSignOutcome {
                        ok: false,
                        message: format!("直发请求未发出: {e}"),
                        raw: String::new(),
                        attempts,
                        lat,
                        lng,
                        address: address.to_string(),
                    });
                }
            };
            let (ok, msg) = parse_result(&text);
            attempts.push(format!("{tag} → {}", short(&msg, 80)));
            crate::diag::log(
                "sign",
                &format!("直发尝试 {tag} (activeId={active_id}) → {msg}"),
            );
            last_raw = text;
            last_msg = msg;
            if ok {
                return Ok(DirectSignOutcome {
                    ok: true,
                    message: if last_msg.is_empty() {
                        "签到成功".into()
                    } else {
                        last_msg
                    },
                    raw: last_raw,
                    attempts,
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
            // 「已签到」也当成功收工：目标状态已经达成，继续换算法只会把账号往风控推
            if last_msg.contains("已签到") {
                return Ok(DirectSignOutcome {
                    ok: true,
                    message: "服务端记录该活动已签到".into(),
                    raw: last_raw,
                    attempts,
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
        }
    }

    Ok(DirectSignOutcome {
        ok: false,
        message: if last_msg.is_empty() {
            "签到未通过：服务端没有给出原因".into()
        } else {
            format!("签到未通过：{last_msg}")
        },
        raw: last_raw,
        attempts,
        lat,
        lng,
        address: address.to_string(),
    })
}

/// 组装候选签名，去重后按「可信度从高到低」排列
///
/// 空串（不带 enc）放最后：老版本服务端不校验 enc，一次就成；新版本会直接拒，
/// 也就多花一次请求。
/// 组装候选签名，去重后按「可信度从高到低」排列
#[allow(dead_code)]
fn enc_candidates(
    html: &str,
    active_id: i64,
    uid: &str,
    name: &str,
    fid: &str,
    address: &str,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |label: &str, enc: String| {
        if !out.iter().any(|(_, e)| *e == enc) {
            out.push((label.to_string(), enc));
        }
    };

    if let Some(enc) = hidden_value(html, "enc") {
        if !enc.is_empty() {
            push("签到页下发 enc", enc);
        }
    }
    push(
        "md5(activeId+uid+name)",
        md5_hex(&format!("{active_id}{uid}{name}")),
    );
    push(
        "md5(uid+activeId+name)",
        md5_hex(&format!("{uid}{active_id}{name}")),
    );
    push(
        "md5(activeId+uid+name+address)",
        md5_hex(&format!("{active_id}{uid}{name}{address}")),
    );
    push(
        "md5(activeId+uid+fid+name)",
        md5_hex(&format!("{active_id}{uid}{fid}{name}")),
    );
    push("不带 enc", String::new());
    out
}

/// 解析签到响应
///
/// 正常形状是 `{"status":true,"msg":"签到成功"}`；部分版本直接回纯文本
/// `success` / `签到成功`，所以 JSON 失败要能退回文本判定。
fn parse_result(text: &str) -> (bool, String) {
    let trimmed = text.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        let ok = v
            .get("status")
            .and_then(|s| s.as_bool())
            .or_else(|| {
                v.get("status")
                    .and_then(|s| s.as_i64())
                    .map(|n| n == 1)
            })
            .unwrap_or(false);
        let msg = v
            .get("msg")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string();
        return (ok, msg);
    }
    if trimmed.contains("签到成功") || trimmed.eq_ignore_ascii_case("success") {
        return (true, trimmed.to_string());
    }
    (false, trimmed.to_string())
}

/// 取 `<input ... id="{id}" ... value="…">` 的 value
///
/// 只在**同一个标签内**找 value：直接在 marker 之后全文搜索会抓到后面别的表单域
/// （属性顺序一变就取到错值）。
fn hidden_value(html: &str, id: &str) -> Option<String> {
    let marker = format!("id=\"{id}\"");
    let idx = html.find(&marker)?;
    let tag_start = html[..idx].rfind('<')?;
    let tag_end = html[idx..].find('>')? + idx;
    let tag = &html[tag_start..tag_end];
    let vidx = tag.find("value=\"")?;
    let rest = &tag[vidx + "value=\"".len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// 取 `<p id="{id}">…</p>` 的纯文本
fn element_text(html: &str, id: &str) -> Option<String> {
    let marker = format!("id=\"{id}\"");
    let idx = html.find(&marker)?;
    let start = html[idx..].find('>')? + idx + 1;
    let end = html[start..].find("</")? + start;
    Some(html[start..end].trim().to_string())
}

/// 截断到 n 个字符（按字符，不按字节）
fn short(s: &str, n: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(n) {
        out.push(ch);
    }
    out
}

/// 32 位小写十六进制 MD5
fn md5_hex(raw: &str) -> String {
    let digest = Md5::digest(raw.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

// ───────────────────── 测距定位：把服务端当尺子 ─────────────────────

/// 一次探针的观察值：在 `(lat, lng)` 处，服务端说离签到点多远
#[derive(Clone, Copy)]
struct Obs {
    lat: f64,
    lng: f64,
    dist: f64,
}

/// 探针需要的固定上下文
struct ProbeCtx<'a> {
    referer: &'a str,
    active_id: i64,
    uid: &'a str,
    fid: &'a str,
    name: &'a str,
    address: &'a str,
    enc: &'a str,
}

/// 探针累计状态
struct Search {
    sent: usize,
    obs: Vec<Obs>,
    attempts: Vec<String>,
    last_raw: String,
    last_msg: String,
    best: Option<Obs>,
    /// 上一发被「人机验证 / 人脸识别」拦住了：验证没过，坐标再准也没用
    need_verify: bool,
    /// 上一发被「环境异常，请重新打开页面」拒了：页面态凭据（enc）过期，
    /// 这不是闸门也没开，是手续过期了，得回签到页重新领一份
    env_error: bool,
}

/// 服务端这一发是被「认证闸门」挡的，还是被「距离围栏」挡的
///
/// 两者对流程的意义完全不同：认证没过只能等（人在 APP 里做验证），
/// 距离不对可以靠测距探针纠正。混成一类会让逻辑卡死。
fn looks_need_verify(msg: &str) -> bool {
    ["人机验证", "人脸", "验证码", "身份认证", "请先完成", "需完成", "未通过认证"]
        .iter()
        .any(|k| msg.contains(k))
}

/// 「环境异常，请重新打开页面」：页面态凭据失效，重开页面就能再来
///
/// 超星这句报错跟位置、跟认证都没关系——它校验的是「这一发是不是从当前有效的
/// 签到页发出来的」。签到页的 `enc` 是带时效的，页面放久了、或者同一活动的页面
/// 被另一个端顶掉，就会变成这句。
fn looks_env_error(msg: &str) -> bool {
    msg.contains("环境异常") || msg.contains("重新打开页面") || msg.contains("重新进入")
}

/// 一轮定位最多发几次探针（3 + 1 + 3 + 1 = 8），别把账号往风控里推
const MAX_PROBES: usize = 8;
const M_PER_DEG_LAT: f64 = 110_540.0;
const M_PER_DEG_LNG: f64 = 111_320.0;

/// 从话术里抠出「距教师指定签到地点1447.0米」的距离（米）
///
/// 这条报错是**服务端算好的精确距离**，比我们本地地理编码可信得多：
/// 拿它当测距仪，三次探针就能反解出教师点的真实坐标，不需要猜坐标系。
fn parse_distance(msg: &str) -> Option<f64> {
    if !msg.contains('距') {
        return None;
    }
    let idx = msg.find('米')?;
    let head = &msg[..idx];
    let mut digits = String::new();
    for ch in head.chars().rev() {
        if ch.is_ascii_digit() || ch == '.' {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    let num: String = digits.chars().rev().collect();
    if num.is_empty() || num == "." {
        return None;
    }
    num.parse::<f64>().ok()
}

/// 经纬度 → 以 `(lat0, lng0)` 为原点的平面米坐标（小范围等距投影，误差厘米级）
fn to_meters(lat0: f64, lng0: f64, lat: f64, lng: f64) -> (f64, f64) {
    let x = (lng - lng0) * M_PER_DEG_LNG * lat0.to_radians().cos();
    let y = (lat - lat0) * M_PER_DEG_LAT;
    (x, y)
}

/// 平面米坐标 → 经纬度
fn from_meters(lat0: f64, lng0: f64, x: f64, y: f64) -> (f64, f64) {
    let lat = lat0 + y / M_PER_DEG_LAT;
    let lng = lng0 + x / (M_PER_DEG_LNG * lat0.to_radians().cos());
    (lat, lng)
}

/// 三边定位：已知三个点的距离，反解圆心（教师点）
///
/// 两点式：`2·C·B = ra² + |B|² - rb²`，两条联立解 2×2 线性方程组。
/// 三个探针在经纬度上构成直角三角形，不会共线；退化时返回 `None` 让上层收手。
fn trilaterate(a: &Obs, b: &Obs, c: &Obs) -> Option<(f64, f64)> {
    let (bx, by) = to_meters(a.lat, a.lng, b.lat, b.lng);
    let (cx, cy) = to_meters(a.lat, a.lng, c.lat, c.lng);
    let det = bx * cy - by * cx;
    let scale = (bx * bx + by * by).sqrt() * (cx * cx + cy * cy).sqrt();
    if scale < 1.0 || det.abs() < scale * 0.2 {
        return None;
    }
    let bb = a.dist * a.dist + bx * bx + by * by - b.dist * b.dist;
    let cc = a.dist * a.dist + cx * cx + cy * cy - c.dist * c.dist;
    let x = (bb * cy - cc * by) / (2.0 * det);
    let y = (cc * bx - bb * cx) / (2.0 * det);
    if !x.is_finite() || !y.is_finite() || (x * x + y * y).sqrt() > 50_000.0 {
        return None;
    }
    let (lat, lng) = from_meters(a.lat, a.lng, x, y);
    if !lat.is_finite() || !lng.is_finite() || lat.abs() > 90.0 || lng.abs() > 180.0 {
        return None;
    }
    Some((lat, lng))
}

/// 发一次探针；成功或「已签到」返回 `Some(结局)`，可继续测距返回 `None`
async fn probe_step(
    s: &mut Search,
    client: &ChaoxingClient,
    ctx: &ProbeCtx<'_>,
    lat: f64,
    lng: f64,
) -> Result<Option<DirectSignOutcome>> {
    if s.sent >= MAX_PROBES {
        return Ok(None);
    }
    if s.sent > 0 {
        tokio::time::sleep(ATTEMPT_GAP).await;
    }
    s.sent += 1;
    let tag = format!("探针{s}", s = s.sent);
    let params = sign_params(
        ctx.active_id,
        ctx.uid,
        ctx.fid,
        ctx.name,
        ctx.address,
        lat,
        lng,
        ctx.enc,
    );
    let text = Transport::Post.send(client, &params, ctx.referer).await?;
    let (ok, msg) = parse_result(&text);
    crate::diag::log(
        "sign",
        &format!("{tag} ({lat:.6},{lng:.6}) → {msg}"),
    );
    s.attempts
        .push(format!("{tag} ({lat:.6},{lng:.6}) → {}", short(&msg, 80)));
    s.last_raw = text;
    s.last_msg = msg.clone();

    if ok || msg.contains("已签到") {
        return Ok(Some(DirectSignOutcome {
            ok: true,
            message: if msg.is_empty() { "签到成功".into() } else { msg },
            raw: s.last_raw.clone(),
            attempts: s.attempts.clone(),
            lat,
            lng,
            address: ctx.address.to_string(),
        }));
    }
    match parse_distance(&msg) {
        Some(dist) => {
            let obs = Obs { lat, lng, dist };
            s.obs.push(obs);
            if s.best.map(|b| dist < b.dist).unwrap_or(true) {
                s.best = Some(obs);
            }
            Ok(None)
        }
        None => {
            // 「环境异常，请重新打开页面」：手续过期，回签到页重新领 enc 就能再来
            if looks_env_error(&msg) {
                s.env_error = true;
                return Ok(None);
            }
            // 「请先完成人机验证/人脸识别」：这不是目的地问题，是闸门没开。
            // 标记出来让上层决定是继续等（等待模式）还是直接收工（一次模式）。
            if looks_need_verify(&msg) {
                s.need_verify = true;
                return Ok(None);
            }
            // 其余拒绝（已截止、不在名单…）测距链没有意义，收工让用户看原文
            Ok(Some(DirectSignOutcome {
                ok: false,
                message: if msg.is_empty() {
                    "签到未通过：服务端没有给出原因".into()
                } else {
                    format!("签到未通过：{msg}")
                },
                raw: s.last_raw.clone(),
                attempts: s.attempts.clone(),
                lat,
                lng,
                address: ctx.address.to_string(),
            }))
        }
    }
}

/// 直发位置签到（测距定位版）
///
/// 和 `submit_location_sign` 的区别只有一处：不再盲目信任本地地理编码出来的坐标，
/// 而是拿服务端每次返回的「距教师指定签到地点 X 米」当测距仪——
/// 在起点发一次、往北和往东各挪 200 米再各发一次，三边定位反解出教师点，
/// 第四发落在解出来的点上。坐标系对不对都不影响：解出来的就是服务端自己那套坐标。
#[allow(clippy::too_many_arguments)]
pub async fn submit_location_sign_located(
    client: &ChaoxingClient,
    uid: &str,
    name: &str,
    fid: &str,
    active_id: i64,
    course_id: i64,
    class_id: i64,
    lat: f64,
    lng: f64,
    address: &str,
) -> Result<DirectSignOutcome> {
    let referer = format!(
        "{PRESIGN_URL}?courseId={course_id}&classId={class_id}&activePrimaryId={active_id}\
         &general=1&sys=1&ls=1&appType=15&uid={uid}&isTeacherViewOpen=0"
    );

    // 1) 页面状态：已签到/已截止就别再发请求（只会多一条风控记录）
    let html = client.get_web(&referer).await.unwrap_or_default();
    if !html.is_empty() {
        crate::diag::dump(&format!("presign-located-{active_id}"), &html);
    }
    if !html.is_empty() {
        if let Some(status) = element_text(&html, "statuscontent") {
            if status.contains("已签到") {
                return Ok(DirectSignOutcome {
                    ok: true,
                    message: "该活动此前已经签到，无需直发".into(),
                    raw: String::new(),
                    attempts: Vec::new(),
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
            if status.contains("已过教师设置的截止时间") {
                return Ok(DirectSignOutcome {
                    ok: false,
                    message: "该活动已过教师设置的截止时间，服务端不再接受签到".into(),
                    raw: String::new(),
                    attempts: Vec::new(),
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
        }
    }

    // 2) 姓名兜底（同 `submit_location_sign`）
    let mut resolved_name = name.trim().to_string();
    if resolved_name.is_empty() {
        for key in ["name", "userName"] {
            if let Some(found) = hidden_value(&html, key) {
                let found = found.trim().to_string();
                if !found.is_empty() {
                    resolved_name = found;
                    break;
                }
            }
        }
    }

    // 3) enc 只挑一个：页面下发过就用它，没有就用实测能过的 md5(activeId+uid+name)。
    //    探针的钱要花在测距上，不再拿签名算法去碰运气——签名错了服务端根本不会回距离。
    let enc = hidden_value(&html, "enc")
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| md5_hex(&format!("{active_id}{uid}{resolved_name}")));

    let ctx = ProbeCtx {
        referer: &referer,
        active_id,
        uid,
        fid,
        name: &resolved_name,
        address,
        enc: &enc,
    };
    let mut s = Search {
        sent: 0,
        obs: Vec::new(),
        attempts: Vec::new(),
        last_raw: String::new(),
        last_msg: String::new(),
        best: None,
        need_verify: false,
        env_error: false,
    };

    // 4) 先把坐标换成百度坐标再发一发。
    //    实测证据：瓦片上教师点明明就在圈里，服务端却回「距教师指定签到地点1447.0米」，
    //    这个量级正是 WGS84 与 BD09 在长春的差值（约 1.2~1.4 公里）。
    //    服务端存的是教师用百度地图选的点，校验也按百度坐标算，所以这里必须换坐标系。
    let mut cur = (lat, lng);
    let (bd_lng, bd_lat) = crate::api::geo::wgs84_to_bd09(lng, lat);
    crate::diag::log(
        "sign",
        &format!("直发坐标系：WGS84 ({lat:.6},{lng:.6}) → BD09 ({bd_lat:.6},{bd_lng:.6})"),
    );
    if let Some(out) = probe_step(&mut s, client, &ctx, bd_lat, bd_lng).await? {
        return Ok(out);
    }
    // 闸门没开：坐标再准也没用，交给上层（等待模式会继续轮，一次模式直接报给用户）
    if s.need_verify {
        return Ok(DirectSignOutcome {
            ok: false,
            message: format!("需要先在学习通里完成认证：{}", s.last_msg),
            raw: s.last_raw,
            attempts: s.attempts,
            lat,
            lng,
            address: address.to_string(),
        });
    }
    // 页面态过期：跟位置无关，重进签到页换一份 enc 才行（等待模式会自动换）
    if s.env_error {
        return Ok(DirectSignOutcome {
            ok: false,
            message: format!("签到页凭据过期（{}）：重新进入签到页再发", s.last_msg),
            raw: s.last_raw,
            attempts: s.attempts,
            lat,
            lng,
            address: address.to_string(),
        });
    }
    // 记下更近的一发，测距链从这里起步
    if let Some(b) = s.best {
        cur = (b.lat, b.lng);
    }

    // 5) 两轮：每轮「北偏 + 东偏」两点探针 → 三边定位 → 落到解上再探
    for offset in [0.0020_f64, 0.0006_f64] {
        let base = cur;
        if let Some(out) =
            probe_step(&mut s, client, &ctx, base.0 + offset, base.1).await?
        {
            return Ok(out);
        }
        if let Some(out) =
            probe_step(&mut s, client, &ctx, base.0, base.1 + offset * 1.3).await?
        {
            return Ok(out);
        }
        let n = s.obs.len();
        let solved = trilaterate(&s.obs[n - 3], &s.obs[n - 2], &s.obs[n - 1]);
        let Some((s_lat, s_lng)) = solved else {
            crate::diag::log("sign", "测距三点退化，反解失败，停止探针");
            break;
        };
        crate::diag::log(
            "sign",
            &format!(
                "测距反解教师点 ({s_lat:.6},{s_lng:.6})，三点距离 {:.1}/{:.1}/{:.1} 米",
                s.obs[n - 3].dist, s.obs[n - 2].dist, s.obs[n - 1].dist
            ),
        );
        cur = (s_lat, s_lng);
        if let Some(out) = probe_step(&mut s, client, &ctx, cur.0, cur.1).await? {
            return Ok(out);
        }
        if s.sent >= MAX_PROBES {
            break;
        }
    }

    // 6) 收工：给出最接近的一次和原文，界面能直接看到差多少米
    let (f_lat, f_lng) = s.best.map(|b| (b.lat, b.lng)).unwrap_or(cur);
    Ok(DirectSignOutcome {
        ok: false,
        message: if s.last_msg.is_empty() {
            "签到未通过：服务端没有给出原因".into()
        } else {
            format!("签到未通过：{}", s.last_msg)
        },
        raw: s.last_raw,
        attempts: s.attempts,
        lat: f_lat,
        lng: f_lng,
        address: address.to_string(),
    })
}

/// 等待认证后直发（抢在 APP 前面把提交发出去）
///
/// 教师开了「人机验证 / 人脸识别」时，服务端拦的是**接收**：认证没过，坐标再准也只是
/// 换来一条「请先完成认证」。所以这里只做一件事——一直敲：每秒一发，闸门一开
/// （用户刚在 APP 里做完滑块/人脸），我们这一发就先到，服务端记下的位置就是我们的。
///
/// 不担心 APP 抢先：实测人脸完成到 APP 提交之间有 26 秒（13:57:44 → 13:58:10），
/// 我们 1 秒一发，正常必然先到；真被抢到，服务端会回「已签到」，这里立刻收工。
///
/// 闸门开了却提示「距离不符」，说明坐标还有偏差，直接转测距定位去纠正。
#[allow(clippy::too_many_arguments)]
pub async fn submit_location_sign_watch(
    client: &ChaoxingClient,
    uid: &str,
    name: &str,
    fid: &str,
    active_id: i64,
    course_id: i64,
    class_id: i64,
    lat: f64,
    lng: f64,
    address: &str,
    wait_secs: u64,
) -> Result<DirectSignOutcome> {
    let referer = format!(
        "{PRESIGN_URL}?courseId={course_id}&classId={class_id}&activePrimaryId={active_id}\
         &general=1&sys=1&ls=1&appType=15&uid={uid}&isTeacherViewOpen=0"
    );

    let html = client.get_web(&referer).await.unwrap_or_default();
    // 签到页被服务端判「环境异常」时，唯一能查清的就是它到底下发了什么，留个档
    if !html.is_empty() {
        crate::diag::dump(&format!("presign-{active_id}"), &html);
    }
    if !html.is_empty() {
        if let Some(status) = element_text(&html, "statuscontent") {
            if status.contains("已签到") {
                return Ok(DirectSignOutcome {
                    ok: true,
                    message: "该活动此前已经签到，无需直发".into(),
                    raw: String::new(),
                    attempts: Vec::new(),
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
        }
    }

    let mut resolved_name = name.trim().to_string();
    if resolved_name.is_empty() {
        for key in ["name", "userName"] {
            if let Some(found) = hidden_value(&html, key) {
                let found = found.trim().to_string();
                if !found.is_empty() {
                    resolved_name = found;
                    break;
                }
            }
        }
    }
    let mut enc = hidden_value(&html, "enc")
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| md5_hex(&format!("{active_id}{uid}{resolved_name}")));
    let mut s = Search {
        sent: 0,
        obs: Vec::new(),
        attempts: Vec::new(),
        last_raw: String::new(),
        last_msg: String::new(),
        best: None,
        need_verify: false,
        env_error: false,
    };

    let (bd_lng, bd_lat) = crate::api::geo::wgs84_to_bd09(lng, lat);
    crate::diag::log(
        "sign",
        &format!(
            "等待认证模式下直发：BD09 ({bd_lat:.6},{bd_lng:.6})，最多等 {wait_secs} 秒"
        ),
    );
    let deadline = Instant::now() + Duration::from_secs(wait_secs.max(1));
    let mut rounds = 0usize;
    let mut env_hits = 0usize;
    loop {
        rounds += 1;
        // 每一轮都是独立的「一发」：探针计数清零，否则会被 MAX_PROBES 挡住
        s.sent = 0;
        s.need_verify = false;
        s.env_error = false;
        // ctx 借了 enc，所以每轮现搭一次——「环境异常」时要能把 enc 换掉重来
        let step = {
            let ctx = ProbeCtx {
                referer: &referer,
                active_id,
                uid,
                fid,
                name: &resolved_name,
                address,
                enc: &enc,
            };
            probe_step(&mut s, client, &ctx, bd_lat, bd_lng).await?
        };
        if let Some(out) = step {
            crate::diag::log(
                "sign",
                &format!(
                    "等待模式收到回包：{} → {}",
                    if out.ok { "接受" } else { "拒绝" },
                    out.message
                ),
            );
            return Ok(out);
        }
        if s.env_error {
            // 页面态过期：回签到页重新领一份 enc，别拿旧凭据硬撞
            if let Ok(fresh) = client.get_web(&referer).await {
                if let Some(found) = hidden_value(&fresh, "enc").filter(|e| !e.trim().is_empty()) {
                    enc = found;
                }
            }
            env_hits += 1;
            crate::diag::log(
                "sign",
                &format!(
                    "第 {rounds} 次探针环境异常（第 {env_hits} 回，已重新取签到页换 enc）：{}",
                    s.last_msg
                ),
            );
            // 换过两回新凭据还是一样，就别再空等了：服务端要的不是 enc，是「App 那个页面」
            if env_hits >= 2 {
                return Ok(DirectSignOutcome {
                    ok: false,
                    message: "这条签到要求在学习通 App 内提交：服务端把认证绑在 App 的签到页上，\
                              换新的页面凭据也没用。请用「位置同步」把坐标注进去，再在学习通里点签到。"
                        .into(),
                    raw: s.last_raw,
                    attempts: s.attempts,
                    lat,
                    lng,
                    address: address.to_string(),
                });
            }
        } else if !s.need_verify {
            crate::diag::log(
                "sign",
                &format!("第 {rounds} 次探针闸门已开（不是认证拦截），转测距定位"),
            );
            return submit_location_sign_located(
                client, uid, name, fid, active_id, course_id, class_id, lat, lng, address,
            )
            .await;
        }
        if Instant::now() >= deadline {
            return Ok(DirectSignOutcome {
                ok: false,
                message: format!(
                    "等了 {rounds} 次仍是「{}」：请在学习通 APP 里完成人机验证/人脸后重试",
                    s.last_msg
                ),
                raw: s.last_raw,
                attempts: s.attempts,
                lat,
                lng,
                address: address.to_string(),
            });
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 计算md5() {
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn 解析json响应() {
        assert_eq!(
            parse_result(r#"{"status":true,"msg":"签到成功"}"#),
            (true, "签到成功".to_string())
        );
        assert_eq!(
            parse_result(r#"{"status":false,"msg":"签到失败"}"#),
            (false, "签到失败".to_string())
        );
        assert_eq!(parse_result("success"), (true, "success".to_string()));
    }

    #[test]
    fn 取隐藏域只在本标签内找value() {
        let html = r#"<input type="hidden" id="enc" value="a1b2" /><input id="x" value="zzz" />"#;
        assert_eq!(hidden_value(html, "enc"), Some("a1b2".to_string()));
        assert_eq!(hidden_value(html, "nope"), None);
    }

    #[test]
    fn 候选签名去重且页面enc优先() {
        let html = r#"<input id="enc" value="deadbeef" />"#;
        let c = enc_candidates(html, 1, "9", "张三", "100", "体育馆");
        assert_eq!(c[0].1, "deadbeef");
        // 同一个 enc 值不重复出现
        let values: Vec<_> = c.iter().map(|(_, e)| e.clone()).collect();
        let mut uniq = values.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(values.len(), uniq.len());
        // 空 enc 始终兜在最后
        assert_eq!(c.last().map(|(_, e)| e.as_str()), Some(""));
    }

    #[test]
    fn 解析服务端给的距离() {
        assert_eq!(
            parse_distance("距教师指定签到地点1447.0米，不在可签到范围内。"),
            Some(1447.0)
        );
        assert_eq!(parse_distance("距教师指定签到地点87米"), Some(87.0));
        assert_eq!(parse_distance("签到成功"), None);
        assert_eq!(parse_distance("不在可签到范围内"), None);
    }

    #[test]
    fn 三边定位能反解出圆心() {
        // 教师点在 (43.9169, 125.4004)，三个探针在它东南 500 米处
        let c_lat = 43.9169_f64;
        let c_lng = 125.4004_f64;
        let mk = |lat: f64, lng: f64| {
            let (x, y) = to_meters(lat, lng, c_lat, c_lng);
            Obs {
                lat,
                lng,
                dist: (x * x + y * y).sqrt(),
            }
        };
        let a = mk(43.9124, 125.3956);
        let b = mk(43.9144, 125.3956);
        let cc = mk(43.9124, 125.3990);
        let (lat, lng) = trilaterate(&a, &b, &cc).expect("应当有解");
        assert!((lat - c_lat).abs() < 1e-4, "lat={lat}");
        assert!((lng - c_lng).abs() < 1e-4, "lng={lng}");
    }

    #[test]
    fn 三边定位拒绝退化输入() {
        let a = Obs { lat: 43.9, lng: 125.4, dist: 100.0 };
        let b = Obs { lat: 43.9, lng: 125.4, dist: 100.0 };
        let c = Obs { lat: 43.9, lng: 125.4, dist: 100.0 };
        assert!(trilaterate(&a, &b, &c).is_none());
    }
}
