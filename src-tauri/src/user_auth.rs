//! 青签用户账号：复用 Moonlight 的登录服务器与用户库
//!
//! 与 `api::login`（学习通手机号登录）完全无关：这里登录的是**青签自己的用户**，
//! 服务端 `https://www.moonlightaiserver.online`，用户表与 moonlight labels studio 同一套。
//!
//! 为什么是「邮箱 + 密码直连」而不是 moonlight 桌面端的浏览器授权：
//! 那套流程依赖本机 `127.0.0.1:随机端口` 接回调，手机上浏览器与 App 之间的
//! 端口保活不可控；直连接口在 Android / Windows 上是同一条代码路径。
//!
//! 令牌是 JWT：访问令牌 7 天、刷新令牌 30 天。`exp` 只用来在本地判断何时续期，
//! 签名校验交给服务端——客户端验签没有安全收益（本地代码可以被改）。

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::Manager;

use crate::api::client::error_chain;
use crate::diag_codes::{self, Event};
use crate::entitlement::{self, EntitlementStore, Feature, FeatureEntitlementView};
use crate::error::{AppError, Result};
use crate::store::now_unix;

/// 与 moonlight labels studio 共用的登录服务器
const API_BASE: &str = "https://www.moonlightaiserver.online";

/// 提前续期窗口：访问令牌剩余不足 1 天就换新，避免用户正在用的时候刚好过期
const REFRESH_AHEAD_SECS: i64 = 86_400;

/// 登录类请求的超时：注册/登录要等服务端查库与发信，20 秒足够，又不至于让用户干等
const HTTP_TIMEOUT_SECS: u64 = 20;

/// 用户信息（服务端 `user` 对象的子集，只取界面要用的字段）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthUser {
    pub id: i64,
    pub username: String,
    pub email: String,
    #[serde(default)]
    pub avatar: String,
}

/// 前端看到的登录态
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    pub logged_in: bool,
    pub user: Option<AuthUser>,
}

impl AuthStatus {
    fn of(user: Option<AuthUser>) -> Self {
        Self {
            logged_in: user.is_some(),
            user,
        }
    }
}

/// `POST /api/user/login` 的响应：user + 访问令牌 + 刷新令牌
#[derive(Debug, Deserialize)]
struct LoginResponse {
    user: AuthUser,
    token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: String,
}

/// `POST /api/user/auth/refresh` 的响应：只有一对新令牌
#[derive(Debug, Deserialize)]
struct RefreshResponse {
    token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: String,
}

/// `GET /api/qingqian/v2/entitlements` 的响应：服务端是授权的唯一来源
#[derive(Debug, Deserialize)]
struct EntitlementsResponse {
    account_id: i64,
    fetched_at: i64,
    #[serde(default)]
    grants: Vec<entitlement::FeatureGrant>,
    #[serde(default)]
    runtime: Option<RuntimeInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct RuntimeInfo {
    #[serde(default)]
    stall: bool,
    #[serde(default)]
    stall_delay_ms: Option<String>,
}

/// `POST /api/qingqian/v2/challenge`
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Debug, Deserialize)]
struct ChallengeResponse {
    nonce: String,
}

/// `POST /api/qingqian/v2/token`
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Debug, Deserialize)]
struct TokenResponse {
    cap_token: String,
    expires_at: i64,
    key_generation: u32,
    /// 16 位 hex，与本地 envelope 里的 8 字节一一对应
    key_id: String,
    /// 用设备公钥加密的 32 字节 material
    wrapped_key: String,
}

/// `GET /api/qingqian/v2/capability`
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Debug, Deserialize)]
struct CapabilityResponse {
    version: u32,
    expires_at: i64,
    iv: String,
    tag: String,
    payload: String,
}

/// `POST /api/user/register` 的响应：注册页只消费 success / error，
/// 令牌形状随注册响应变化不在契约里，所以注册成功后统一再走一次登录
#[derive(Debug, Deserialize)]
struct RegisterResponse {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    error: String,
}

/// 服务端错误体：`{ "error": "...", "code": "..." }`
#[derive(Debug, Deserialize)]
struct ErrorBody {
    #[serde(default)]
    error: String,
}

/// 本地会话快照（`auth.json`）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    user: AuthUser,
    token: String,
    refresh_token: String,
    /// 访问令牌到期时间（unix 秒），从 JWT 的 exp 段解出
    expires_at: i64,
}

struct SessionStore {
    path: PathBuf,
}

impl SessionStore {
    fn new(dir: &Path) -> Self {
        Self {
            path: dir.join("auth.json"),
        }
    }

    fn load(&self) -> Result<Option<Session>> {
        // 加密文件：直接解密
        if let Some(bytes) = crate::secret::open(&self.path)? {
            let session = serde_json::from_slice(&bytes)
                .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", self.path.display())))?;
            return Ok(Some(session));
        }
        if !self.path.exists() {
            return Ok(None);
        }
        // 旧明文：解析成功后再立即加密重写，不保留双份
        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| AppError::Store(format!("读取 {} 失败: {e}", self.path.display())))?;
        let session: Session = serde_json::from_str(&text)
            .map_err(|e| AppError::Store(format!("解析 {} 失败: {e}", self.path.display())))?;
        crate::secret::seal(&self.path, text.as_bytes())?;
        Ok(Some(session))
    }

    fn save(&self, session: &Session) -> Result<()> {
        let text = serde_json::to_string_pretty(session)
            .map_err(|e| AppError::Store(format!("序列化登录态失败: {e}")))?;
        crate::secret::seal(&self.path, text.as_bytes())
    }

    fn clear(&self) -> Result<()> {
        if self.path.exists() {
            std::fs::remove_file(&self.path)
                .map_err(|e| AppError::Store(format!("删除 {} 失败: {e}", self.path.display())))?;
        }
        Ok(())
    }
}

fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Store(format!("取应用数据目录失败: {e}")))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| AppError::Store(format!("创建 {} 失败: {e}", dir.display())))?;
    Ok(dir)
}

fn store_of(app: &tauri::AppHandle) -> Result<SessionStore> {
    Ok(SessionStore::new(&data_dir(app)?))
}

fn http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .build()
        .map_err(|e| AppError::Http(format!("创建 HTTP 客户端失败: {e}")))
}

/// 发出请求并取回响应体；非 2xx 一律转成带有服务端文案的错误
///
/// 所有青签服务端请求都经过这里，因此身份头在这里统一注入：
/// 少写一处就会让服务端把该请求当成"无标识流量"，排查时无从归属。
async fn send(request: reqwest::RequestBuilder, what: &str) -> Result<String> {
    let request = crate::identity::apply(request)?;
    let resp = request
        .send()
        .await
        .map_err(|e| AppError::Http(format!("{what}：连接登录服务器失败: {}", error_chain(&e))))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| AppError::Http(format!("{what}：读取响应失败: {}", error_chain(&e))))?;
    if status.is_success() {
        return Ok(text);
    }

    let message = serde_json::from_str::<ErrorBody>(&text)
        .ok()
        .map(|b| b.error)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("服务端返回 HTTP {}", status.as_u16()));

    // 401 / 403 是「凭证无效」，其余是服务端异常。
    // 两者必须分开：续期时前者要把本地会话清掉，后者只是网络/服务端抖动，
    // 不能因为一次 500 就把用户登出。
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        Err(AppError::Auth(message))
    } else {
        Err(AppError::Api(message))
    }
}

fn parse_json<T: for<'de> Deserialize<'de>>(text: &str, what: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|e| AppError::Api(format!("{what}：解析响应失败: {e}")))
}

/// 从 JWT 的 payload 段取 `exp`（不验签，只做本地续期排程）
fn jwt_exp(token: &str) -> Result<i64> {
    let payload = token
        .split('.')
        .nth(1)
        .ok_or_else(|| AppError::Auth("登录令牌格式异常（缺少 payload 段）".into()))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|e| AppError::Auth(format!("登录令牌 payload 解码失败: {e}")))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::Auth(format!("登录令牌 payload 解析失败: {e}")))?;
    value
        .get("exp")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| AppError::Auth("登录令牌里没有 exp 字段".into()))
}

fn session_from(data: LoginResponse) -> Result<Session> {
    let expires_at = jwt_exp(&data.token)?;
    Ok(Session {
        user: data.user,
        token: data.token,
        refresh_token: data.refresh_token,
        expires_at,
    })
}

/// 用刷新令牌换一对新令牌，并写回快照
async fn refresh(session: &mut Session, store: &SessionStore) -> Result<()> {
    let request = http()?
        .post(format!("{API_BASE}/api/user/auth/refresh"))
        .bearer_auth(&session.refresh_token);
    let text = send(request, "续期").await?;
    let data: RefreshResponse = parse_json(&text, "续期")?;
    let expires_at = jwt_exp(&data.token)?;
    session.token = data.token;
    session.refresh_token = data.refresh_token;
    session.expires_at = expires_at;
    store.save(session)?;
    Ok(())
}

/// 16 位 hex → 8 字节 key_id
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn hex_to_key_id(text: &str) -> Result<[u8; 8]> {
    if text.len() != 16 {
        return Err(AppError::Api(format!("key_id 长度异常: {}", text.len())));
    }
    let mut out = [0u8; 8];
    for index in 0..8 {
        out[index] = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
            .map_err(|e| AppError::Api(format!("key_id 格式错误: {e}")))?;
    }
    Ok(out)
}

/// 取会话密钥：内存中有未过期的 cap_token 且本地会话未过期时直接复用，
/// 否则依次完成绑定、挑战、签名、换票与解封。
///
/// 任一步失败都向上返回错误，由调用方决定是否继续，失败原因只记事件码。
///
/// 桌面端与安卓走同一条链路：桌面没有 Keystore，签名与解封由
/// `attest` 里的软件 RSA 承担，私钥经 DPAPI 绑定到本机。
async fn ensure_session(
    app: &tauri::AppHandle,
    session: &Session,
) -> Result<Option<crate::session::SessionKeys>> {
    use base64::Engine;

    let identity = crate::identity::get()?;
    let now = now_unix();

    if crate::session::cap_token(now).is_some() {
        if let Some(keys) = crate::session::load(app)? {
            if !keys.expired(now) {
                return Ok(Some(keys));
            }
        }
    }

    let pubkey = crate::attest::public_key(app)?;
    // 绑定是幂等的：公钥不变时只刷新 last_seen_at，不会多占设备名额
    let bind = http()?
        .post(format!("{API_BASE}/api/qingqian/v2/devices/bind"))
        .bearer_auth(&session.token)
        .json(&serde_json::json!({
            "device_id": identity.device_id,
            "platform": platform_name(),
            "app_version": identity.version,
            "model": "",
            "build_id": identity.build_id,
            "sign_pubkey": pubkey,
        }));
    send(bind, "绑定设备").await?;

    let challenge = http()?
        .post(format!("{API_BASE}/api/qingqian/v2/challenge"))
        .bearer_auth(&session.token)
        .json(&serde_json::json!({ "device_id": identity.device_id }));
    let text = send(challenge, "获取挑战").await?;
    let nonce = parse_json::<ChallengeResponse>(&text, "获取挑战")?.nonce;

    // 服务端验签的是 `nonce|device_id|build_id`，三段必须与这里完全一致
    let payload = format!("{}|{}|{}", nonce, identity.device_id, identity.build_id);
    let signature = crate::attest::sign(app, payload.as_bytes())?;
    let signature_b64 = base64::engine::general_purpose::STANDARD.encode(signature);

    let request = http()?
        .post(format!("{API_BASE}/api/qingqian/v2/token"))
        .bearer_auth(&session.token)
        .json(&serde_json::json!({
            "device_id": identity.device_id,
            "nonce": nonce,
            "signature": signature_b64,
            "build_id": identity.build_id,
        }));
    let text = send(request, "获取会话凭证").await?;
    let data = parse_json::<TokenResponse>(&text, "获取会话凭证")?;

    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(&data.wrapped_key)
        .map_err(|e| AppError::Api(format!("wrapped_key 格式错误: {e}")))?;
    let material_raw = crate::attest::decrypt(app, &wrapped)?;
    let material: [u8; 32] = material_raw
        .try_into()
        .map_err(|v: Vec<u8>| AppError::Api(format!("material 长度异常: {}", v.len())))?;

    let keys = crate::session::SessionKeys {
        generation: data.key_generation,
        key_id: hex_to_key_id(&data.key_id)?,
        material,
        cap_expires_at: data.expires_at,
    };
    crate::session::save(app, &keys)?;
    crate::session::set_cap_token(data.cap_token, data.expires_at);
    Ok(Some(keys))
}

// 上报给服务端的平台名：设备列表与排查日志用，不参与任何判定
#[cfg(target_os = "android")]
const PLATFORM: &str = "android";
#[cfg(windows)]
const PLATFORM: &str = "windows";
#[cfg(all(not(windows), not(target_os = "android")))]
const PLATFORM: &str = "desktop";

fn platform_name() -> &'static str {
    PLATFORM
}

/// 拉取服务端权益（v2）。
///
/// 有会话密钥时附带 `x-cap-token` 与 `x-client-key` 两个请求头。
async fn fetch_entitlements(
    session: &Session,
    keys: Option<&crate::session::SessionKeys>,
) -> Result<EntitlementsResponse> {
    let mut request = http()?
        .get(format!("{API_BASE}/api/qingqian/v2/entitlements"))
        .bearer_auth(&session.token);

    if let Some(keys) = keys {
        if let Some(token) = crate::session::cap_token(now_unix()) {
            request = request
                .header("x-cap-token", token)
                .header("x-client-key", crate::session::client_key(keys));
        }
    }

    let text = send(request, "拉取权益").await?;
    parse_json(&text, "拉取权益")
}

/// 拉取并解密参数包（技能卡等内容）。
async fn fetch_capability(
    session: &Session,
    keys: &crate::session::SessionKeys,
) -> Result<crate::params::CachedParams> {
    let token = crate::session::cap_token(now_unix())
        .ok_or_else(|| AppError::Auth("缺少会话凭证".into()))?;

    let request = http()?
        .get(format!("{API_BASE}/api/qingqian/v2/capability"))
        .bearer_auth(&session.token)
        .header("x-cap-token", token)
        .header("x-client-key", crate::session::client_key(keys));
    let text = send(request, "获取参数包").await?;
    let data: CapabilityResponse = parse_json(&text, "获取参数包")?;

    let (version, document) = crate::params::decrypt(
        &keys.material,
        keys.generation,
        &data.iv,
        &data.tag,
        &data.payload,
    )?;

    Ok(crate::params::CachedParams {
        version,
        expires_at: data.expires_at,
        document,
    })
}

/// 付费功能启动前的统一闸门：登录态 + 功能权益。
///
/// 顺序固定：
/// 1. 本地必须有青签会话（cookie / 令牌快照）；
/// 2. 服务端必须承认会话仍然有效（`auth/refresh`，顺带续期）；
/// 3. 当前账号必须拥有该功能权益，且此刻落在开放时间段内。
///
/// 第 3 步不能和第 2 步合并：会话失效要提示「重新登录」，
/// 没开通要提示「未开通 / 未到时间 / 已到期」，两者给用户的处置完全不同。
///
/// 校验只挂在「启动」命令上——功能运行中的后续调用（切换注入坐标、轮询队列、
/// 追加任务点）不会再走一次，语义正好是「一次通过，停止后重新启动才重验」。
///
/// 用 `auth/refresh` 当会话校验接口：服务端验签失败返回 401，
/// 成功则顺带换一对新令牌并落盘。
///
/// 失败时**不清本地会话**：清掉会让前端进入登出态、跳回登录页，
/// 而这里要的是「功能锁定 + 显示原因」，登录入口本身仍由正常登录流程守着。
pub async fn ensure_feature_access(app: &tauri::AppHandle, feature: Feature) -> Result<()> {
    // 先确认安装包没被重打包：签名异常时，登录态与权益都不再重要
    crate::integrity::check(app)?;

    let store = store_of(app)?;
    let Some(mut session) = store.load()? else {
        diag_codes::emit(Event::AccessRejected, None);
        return Err(AppError::Auth(format!(
            "{}：未检测到青签登录状态，功能已锁定",
            feature.label()
        )));
    };

    match refresh(&mut session, &store).await {
        Ok(()) => {}
        Err(AppError::Auth(message)) => {
            diag_codes::emit(Event::AccessRejected, None);
            return Err(AppError::Auth(format!(
                "{}：青签登录已失效，请重新登录后再试（{message}）",
                feature.label()
            )));
        }
        // 网络不通 / 服务端异常同样不放行：这是付费功能的启动闸门，
        // 不能因为连不上服务器就默认用户是合法的
        Err(e) => {
            diag_codes::emit(Event::AccessCheckFailed, Some(&e));
            return Err(e);
        }
    }

    // 登录有效之后再查权益：顺序反了会把「会话过期」误报成「未开通」
    //
    // 权益以服务端返回为准并落盘为展示缓存。拉取失败时继续用上次缓存，
    // 但缓存本身有 24 小时有效期——"拉不到"不等于"继续可用"。
    let dir = data_dir(app)?;
    let entitlements = EntitlementStore::new(&dir);

    // 会话密钥：失败不阻断本次启动，只记录事件码。
    let keys = match ensure_session(app, &session).await {
        Ok(value) => value,
        Err(e) => {
            diag_codes::emit(Event::SessionKeyUnavailable, Some(&e));
            None
        }
    };

    // 参数包（技能卡）两端都要：桌面端同样从这里取提示词，不再依赖内置文案
    if let Some(keys) = keys.as_ref() {
        match fetch_capability(&session, keys).await {
            Ok(cached) => {
                if let Err(e) = crate::params::save(&cached) {
                    diag_codes::emit(Event::ParamsUnavailable, Some(&e));
                }
            }
            Err(e) => diag_codes::emit(Event::ParamsUnavailable, Some(&e)),
        }
    }

    match fetch_entitlements(&session, keys.as_ref()).await {
        Ok(data) => {
            if let Some(runtime) = &data.runtime {
                let (min_ms, max_ms) = crate::runtime_policy::parse_range(
                    runtime.stall_delay_ms.as_deref().unwrap_or("45000-180000"),
                );
                crate::runtime_policy::save(runtime.stall, min_ms, max_ms);
            }
            if let Err(e) = entitlements.save(data.account_id, data.fetched_at, data.grants) {
                diag_codes::emit(Event::EntitlementCacheWriteFailed, Some(&e));
            }
        }
        Err(e) => {
            diag_codes::emit(Event::EntitlementSyncFailed, Some(&e));
            // 核心功能必须联网拿到服务端授权：拉取失败不再回退本地缓存。
            return Err(AppError::Auth(format!(
                "{}：无法联网校验功能授权，请检查网络后重试（{e}）",
                feature.label()
            )));
        }
    }

    // 运行节奏受控时停在启动阶段：不返回、不报错
    crate::runtime_policy::hold_if_stalled().await;

    match entitlements.check(session.user.id, feature, entitlement::now()) {
        Ok(()) => Ok(()),
        Err(e) => {
            diag_codes::emit(Event::EntitlementDenied, None);
            Err(e)
        }
    }
}

/// 只保证「会话密钥 + 参数包」就绪，不校验付费权益。
///
/// 桌面端的作业/考试 AI 作答按约定不走青签权益闸门，但技能卡与提示词来自
/// 服务端下发的参数包——没有它 agent 拼不出 system prompt，整题会直接报
/// 「参数包未就绪」。这里复用同一套绑定/换票/取包流程，只跳过权益判定。
pub async fn ensure_params(app: &tauri::AppHandle) -> Result<()> {
    crate::integrity::check(app)?;

    let store = store_of(app)?;
    let Some(mut session) = store.load()? else {
        diag_codes::emit(Event::AccessRejected, None);
        return Err(AppError::Auth("未检测到青签登录状态".into()));
    };

    refresh(&mut session, &store).await?;

    let keys = ensure_session(app, &session)
        .await
        .map_err(|e| {
            diag_codes::emit(Event::SessionKeyUnavailable, Some(&e));
            e
        })?
        .ok_or_else(|| AppError::Auth("会话密钥不可用，请重新登录".into()))?;

    let cached = fetch_capability(&session, &keys).await?;
    crate::params::save(&cached)?;

    // 与手机端一致：被判定的设备在真正开始干活之前停住，不报错也不执行
    crate::runtime_policy::hold_if_stalled().await;
    Ok(())
}

/// 邮箱 + 密码登录
#[tauri::command]
pub async fn user_login(
    app: tauri::AppHandle,
    email: String,
    password: String,
) -> Result<AuthStatus> {
    let email = email.trim().to_string();
    if email.is_empty() {
        return Err(AppError::Auth("请输入邮箱".into()));
    }
    if password.is_empty() {
        return Err(AppError::Auth("请输入密码".into()));
    }

    let request = http()?
        .post(format!("{API_BASE}/api/user/login"))
        .json(&serde_json::json!({ "email": email, "password": password }));
    let text = send(request, "登录").await?;
    let session = session_from(parse_json::<LoginResponse>(&text, "登录")?)?;
    store_of(&app)?.save(&session)?;
    Ok(AuthStatus::of(Some(session.user)))
}

/// 注册：先发验证码（`user_send_code`），再带验证码注册。
///
/// 注册成功后立刻用同一份凭证调一次登录：登录响应（user/token/refreshToken）
/// 是已确认的契约，注册响应只保证 `success`，不在它身上猜令牌字段。
#[tauri::command]
pub async fn user_register(
    app: tauri::AppHandle,
    username: String,
    email: String,
    password: String,
    code: String,
) -> Result<AuthStatus> {
    let username = username.trim().to_string();
    let email = email.trim().to_string();
    let code = code.trim().to_string();
    if username.is_empty() {
        return Err(AppError::Auth("请输入用户名".into()));
    }
    if email.is_empty() {
        return Err(AppError::Auth("请输入邮箱".into()));
    }
    if code.is_empty() {
        return Err(AppError::Auth("请输入邮箱验证码".into()));
    }
    if password.is_empty() {
        return Err(AppError::Auth("请输入密码".into()));
    }

    let request = http()?
        .post(format!("{API_BASE}/api/user/register"))
        .json(&serde_json::json!({
            "username": username,
            "email": email,
            "password": password,
            "code": code,
        }));
    let text = send(request, "注册").await?;
    let data: RegisterResponse = parse_json(&text, "注册")?;
    if !data.success {
        return Err(AppError::Auth(if data.error.is_empty() {
            "注册失败".into()
        } else {
            data.error
        }));
    }

    user_login(app, email, password).await
}

/// 发送邮箱验证码。
///
/// 服务端用 `type` 区分验证码用途：注册是 `register`，重置密码是
/// `reset_password`。两类验证码在服务端按用途隔离——注册码不能拿去重置密码，
/// 反之亦然，所以这里必须把用途显式传下去，不能共用一个万能验证码。
async fn send_verify_code(email: &str, kind: &str, what: &str) -> Result<()> {
    let email = email.trim();
    if email.is_empty() {
        return Err(AppError::Auth("请输入邮箱".into()));
    }
    let request = http()?
        .post(format!("{API_BASE}/api/user/verify-email"))
        .json(&serde_json::json!({ "email": email, "type": kind }));
    // 2xx 即视为已发送；响应体形状不属于需要消费的契约
    send(request, what).await?;
    Ok(())
}

/// 发送注册用的邮箱验证码
#[tauri::command]
pub async fn user_send_code(email: String) -> Result<()> {
    send_verify_code(&email, "register", "发送验证码").await
}

/// 发送重置密码用的邮箱验证码
#[tauri::command]
pub async fn user_send_reset_code(email: String) -> Result<()> {
    send_verify_code(&email, "reset_password", "发送验证码").await
}

/// 用邮箱验证码重置密码（无需登录态）
///
/// 服务端契约：`POST /api/user/reset-password`
/// body `{ email, newPassword, code }`，验证码必须是 `reset_password` 用途。
#[tauri::command]
pub async fn user_reset_password(email: String, new_password: String, code: String) -> Result<()> {
    let email = email.trim().to_string();
    let code = code.trim().to_string();
    if email.is_empty() {
        return Err(AppError::Auth("请输入邮箱".into()));
    }
    if code.is_empty() {
        return Err(AppError::Auth("请输入邮箱验证码".into()));
    }
    if new_password.is_empty() {
        return Err(AppError::Auth("请输入新密码".into()));
    }

    let request = http()?
        .post(format!("{API_BASE}/api/user/reset-password"))
        .json(&serde_json::json!({
            "email": email,
            "newPassword": new_password,
            "code": code,
        }));
    // 成功返回 { success: true, message }；非 2xx 的错误文案由 send 提取
    send(request, "重置密码").await?;
    Ok(())
}

/// 当前登录态。顺带在访问令牌快到期时静默续期。
#[tauri::command]
pub async fn user_status(app: tauri::AppHandle) -> Result<AuthStatus> {
    let store = store_of(&app)?;
    let Some(mut session) = store.load()? else {
        return Ok(AuthStatus::of(None));
    };

    if session.expires_at - now_unix() > REFRESH_AHEAD_SECS {
        return Ok(AuthStatus::of(Some(session.user)));
    }

    match refresh(&mut session, &store).await {
        Ok(()) => Ok(AuthStatus::of(Some(session.user))),
        // 刷新令牌已被服务端判定失效：本地会话没有意义，清掉让用户重新登录
        Err(AppError::Auth(_)) => {
            diag_codes::emit(Event::RefreshTokenInvalid, None);
            store.clear()?;
            Ok(AuthStatus::of(None))
        }
        // 网络不通 / 服务端异常：不能把用户登出，保留会话，下次启动再续
        Err(e) => {
            diag_codes::emit(Event::RefreshFailed, Some(&e));
            Ok(AuthStatus::of(Some(session.user)))
        }
    }
}

/// 退出登录：只删本地会话，云端账号与学习通/博思凭证都不动
#[tauri::command]
pub fn user_logout(app: tauri::AppHandle) -> Result<()> {
    store_of(&app)?.clear()
}

/// 当前账号的全部功能权益（前端「功能中心」用）
///
/// 不做登录态复核：这是展示接口，真正的启动闸门在每个功能命令里；
/// 它也不会触发续期，避免用户只是打开一眼就多打一次鉴权请求。
#[tauri::command]
pub fn list_feature_entitlements(app: tauri::AppHandle) -> Result<Vec<FeatureEntitlementView>> {
    let Some(session) = store_of(&app)?.load()? else {
        return Err(AppError::Auth("未检测到青签登录状态".into()));
    };
    EntitlementStore::new(&data_dir(&app)?).views(session.user.id, entitlement::now())
}
