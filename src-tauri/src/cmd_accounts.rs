use crate::api;
use crate::error::{AppError, Result};
use crate::models::{AccountInfo, Platform, StoredAccount};
use crate::platform;
use crate::state::{AccountSession, AppState};
use crate::store;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// 学习通账号在 AccountInfo.package 里的固定标识（前端据此显示「网页登录」）
pub(crate) const WEB_SOURCE: &str = "web";

/// 博思账号在 AccountInfo.package 里的固定标识
const RENCAIYA_SOURCE: &str = "rencaiya";

/// 扫描账号：把账号库里的学习通 Cookie 全部建成会话（博思账号走独立命令）
///
/// 顺带做一次资料补齐：老的 store.json 里可能只有 uid、没有姓名（早年登录接口
/// 不回 `name`），这里对「姓名还空着」的账号现场问一次服务端，拿到就写回库，
/// 用户下次刷新账号列表就能看到真人姓名/学校/学号，不用重新登录。
#[tauri::command]
pub(crate) async fn list_accounts(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<AccountInfo>> {
    let data = state.store.load()?;
    let mut accounts: Vec<AccountInfo> = Vec::new();
    let mut sessions: HashMap<String, Arc<AccountSession>> = HashMap::new();
    let mut filled: Vec<(String, api::profile::Profile)> = Vec::new();

    for stored in &data.accounts {
        if stored.platform != Platform::Chaoxing {
            continue;
        }
        let saved = stored_profile(stored);
        match build_session(
            WEB_SOURCE,
            stored.cookies.clone(),
            stored.name.clone(),
            Platform::Chaoxing,
        ) {
            Ok(mut session) => {
                apply_profile(&mut session, saved);
                let missing = session
                    .info
                    .name
                    .as_deref()
                    .map(|n| n.trim().is_empty())
                    .unwrap_or(true);
                if missing {
                    let uid = session.info.uid.clone();
                    let profile = api::profile::fetch_profile(&session.client, &uid).await;
                    if !profile.is_empty() {
                        crate::diag::log(
                            "profile",
                            &format!("刷新列表时补齐账号 {uid} 的资料：{}", profile.summary()),
                        );
                        apply_profile(&mut session, profile.clone());
                        filled.push((uid, profile));
                    }
                }
                accounts.push(session.info.clone());
                sessions.insert(session.info.uid.clone(), Arc::new(session));
            }
            Err(e) => accounts.push(AccountInfo {
                uid: stored.uid.clone(),
                platform: Platform::Chaoxing,
                fid: stored.fid.clone(),
                package: WEB_SOURCE.to_string(),
                name: stored.name.clone(),
                school: stored.school.clone(),
                dept: stored.dept.clone(),
                stu_no: stored.stu_no.clone(),
                cookie_count: 0,
                auth_expires_at: None,
                error: Some(e.to_string()),
            }),
        }
    }

    if !filled.is_empty() {
        if let Ok(mut db) = state.store.load() {
            for (uid, profile) in &filled {
                if let Some(acc) = db
                    .accounts
                    .iter_mut()
                    .find(|a| a.platform == Platform::Chaoxing && &a.uid == uid)
                {
                    if acc.name.as_deref().map(|n| n.trim().is_empty()).unwrap_or(true) {
                        acc.name = profile.name.clone();
                    }
                    if acc.school.is_none() {
                        acc.school = profile.school.clone();
                    }
                    if acc.dept.is_none() {
                        acc.dept = profile.dept.clone();
                    }
                    if acc.stu_no.is_none() {
                        acc.stu_no = profile.stu_no.clone();
                    }
                    if acc.fid.trim().is_empty() {
                        if let Some(fid) = &profile.fid {
                            acc.fid = fid.clone();
                        }
                    }
                }
            }
            if let Err(e) = state.store.save(&db) {
                crate::diag::log("profile", &format!("补齐的资料写回账号库失败: {e}"));
            }
        }
    }

    state.replace_sessions(sessions);
    Ok(accounts)
}

pub(crate) fn build_session(
    package: &str,
    cookies: BTreeMap<String, String>,
    name: Option<String>,
    platform: Platform,
) -> Result<AccountSession> {
    let uid = cookies
        .get("UID")
        .or_else(|| cookies.get("_uid"))
        .ok_or_else(|| AppError::Login("登录信息里没有账号标识（可能未完成登录）".into()))?
        .clone();
    let fid = cookies.get("fid").cloned().unwrap_or_default();
    let auth_expires_at = cookies
        .get("p_auth_token")
        .and_then(|t| api::client::jwt_exp(t));

    let info = AccountInfo {
        uid,
        platform,
        fid,
        package: package.to_string(),
        name,
        school: None,
        dept: None,
        stu_no: None,
        cookie_count: cookies.len(),
        auth_expires_at,
        error: None,
    };
    let client = api::client::ChaoxingClient::new(cookies)?;
    Ok(AccountSession::new(info, client))
}

/// 账号库里存着的那份资料，用于启动时直接复原卡片显示（不再打网络）
fn stored_profile(stored: &StoredAccount) -> api::profile::Profile {
    api::profile::Profile {
        name: stored.name.clone(),
        school: stored.school.clone(),
        dept: stored.dept.clone(),
        stu_no: stored.stu_no.clone(),
        fid: Some(stored.fid.clone()).filter(|f| !f.trim().is_empty()),
    }
}

/// 把资料补进会话快照：只填空位，不覆盖已有值
///
/// 快照本身是 `Arc<AccountSession>` 共享的，改完之后要重新 `upsert_session`
/// 让前端的账号列表看到新资料——所以这里改的是 `&mut` 的独占引用，
/// 在 `upsert` 之前完成。
pub(crate) fn apply_profile(session: &mut AccountSession, profile: api::profile::Profile) {
    let info = &mut session.info;
    if info.name.as_deref().map(|n| n.trim().is_empty()).unwrap_or(true) {
        if profile.name.is_some() {
            info.name = profile.name;
        }
    }
    if info.school.is_none() {
        info.school = profile.school;
    }
    if info.dept.is_none() {
        info.dept = profile.dept;
    }
    if info.stu_no.is_none() {
        info.stu_no = profile.stu_no;
    }
    if info.fid.trim().is_empty() {
        if let Some(fid) = profile.fid {
            info.fid = fid;
        }
    }
}

/// 学习通登录：手机号 + 密码走官方网页登录，账号存进应用私有目录
#[tauri::command]
pub(crate) async fn web_login(
    state: tauri::State<'_, AppState>,
    uname: String,
    password: String,
) -> Result<AccountInfo> {
    let credential = api::login::fanyalogin(&uname, &password).await?;
    let mut session = build_session(
        WEB_SOURCE,
        credential.cookies.clone(),
        credential.name.clone(),
        Platform::Chaoxing,
    )?;

    // 登录成功那一刻就把真实资料取回来：姓名/学校/院系/学号。
    // 不做「等到要签到才发现没姓名」的懒加载——那时候用户已经点完了按钮，
    // 只能看到一句报错，还把失败的请求白打了一遍。
    let profile = {
        let client = &session.client;
        let uid = session.info.uid.clone();
        api::profile::fetch_profile(client, &uid).await
    };
    apply_profile(&mut session, profile);

    // 同一 uid 重复登录直接覆盖旧凭证（只动学习通平台，避免误删同号博思账号）
    let mut data = state.store.load()?;
    data.accounts
        .retain(|a| !(a.platform == Platform::Chaoxing && a.uid == session.info.uid));
    data.accounts.push(StoredAccount {
        platform: Platform::Chaoxing,
        uid: session.info.uid.clone(),
        fid: session.info.fid.clone(),
        name: session.info.name.clone(),
        school: session.info.school.clone(),
        dept: session.info.dept.clone(),
        stu_no: session.info.stu_no.clone(),
        cookies: credential.cookies,
        local_storage: BTreeMap::new(),
        saved_at: store::now_unix(),
    });
    state.store.save(&data)?;

    let info = session.info.clone();
    state.upsert_session(session);
    Ok(info)
}

/// 在内置浏览器中打开外部网页：独立 Activity 承载，返回键可正常回到青签
#[tauri::command]
pub(crate) async fn open_web_page(app: tauri::AppHandle, url: String) -> Result<()> {
    // 地址来自前端，只接受网页协议，避免 file:// 之类的本地路径被误打开
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(AppError::Platform("网页地址必须以 http(s) 开头".into()));
    }
    platform::browse_web(&app, &url).await
}

/// 打开青签内置浏览器：地址栏 + 广告拦截 + 页内常驻 AI 答题
///
/// 不传地址时进必应首页。地址可以为空、可以是域名、也可以直接是搜索词，
/// 具体怎么解释由 `platform::normalize_target` 决定（宿主侧统一一份规则）。
#[tauri::command]
pub(crate) async fn open_browser(app: tauri::AppHandle, url: Option<String>) -> Result<()> {
    platform::open_browser_web(&app, url.as_deref().unwrap_or_default()).await
}

/// 取走安卓内置浏览器地址栏关键字（qq学习通 / qq博思）留下的平台；桌面端恒为 null
#[tauri::command]
pub(crate) async fn take_pending_browser_platform(
    app: tauri::AppHandle,
) -> Result<Option<String>> {
    platform::take_pending_browser_platform(&app).await
}

/// 退出学习通账号：删除本地保存的凭证与内存会话
#[tauri::command]
pub(crate) fn logout_account(state: tauri::State<'_, AppState>, uid: String) -> Result<()> {
    let mut data = state.store.load()?;
    data.accounts
        .retain(|a| !(a.platform == Platform::Chaoxing && a.uid == uid));
    state.store.save(&data)?;
    state.remove_session(&uid);
    Ok(())
}

/// 博思账号列表：读库里的博思凭证并为每个账号建 token 会话
#[tauri::command]
pub(crate) fn list_rencaiya_accounts(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<AccountInfo>> {
    let data = state.store.load()?;
    let mut accounts: Vec<AccountInfo> = Vec::new();
    let mut tokens: HashMap<String, String> = HashMap::new();

    for stored in data.accounts {
        if stored.platform != Platform::RenCaiYa {
            continue;
        }
        match stored.cookies.get("token") {
            Some(token) => {
                tokens.insert(stored.uid.clone(), token.clone());
                accounts.push(AccountInfo {
                    uid: stored.uid,
                    platform: Platform::RenCaiYa,
                    fid: stored.fid,
                    package: RENCAIYA_SOURCE.to_string(),
                    name: stored.name,
                    school: stored.school,
                    dept: stored.dept,
                    stu_no: stored.stu_no,
                    cookie_count: stored.cookies.len(),
                    auth_expires_at: None,
                    error: None,
                });
            }
            None => accounts.push(AccountInfo {
                uid: stored.uid,
                platform: Platform::RenCaiYa,
                fid: stored.fid,
                package: RENCAIYA_SOURCE.to_string(),
                name: stored.name,
                school: stored.school,
                dept: stored.dept,
                stu_no: stored.stu_no,
                cookie_count: stored.cookies.len(),
                auth_expires_at: None,
                error: Some("本地凭证缺少 token，请重新登录".into()),
            }),
        }
    }

    state.replace_rencaiya_tokens(tokens);
    Ok(accounts)
}

/// 通过原始网页登录博思、抓取 Cookie，再用 token 校验并入库。
///
/// 服务端强制图形验证码，所以这里不尝试静默登录；网页登录成功后
/// Activity 会立刻关闭并回传整串 Cookie。
#[tauri::command]
pub(crate) async fn add_rencaiya_account(
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<AccountInfo> {
    // 直连 SSO 登录页：跳过 ims 首页的 SPA，避免华为 WebView 拦截 https→http 跳转后卡在 logo
    let login_url = platform::rencaiya_login_url();
    let (cookie_text, local_storage) = platform::login_web(&app, &login_url).await?;
    let cookies = parse_cookie_string(&cookie_text);
    let token = cookies
        .get("token")
        .cloned()
        .ok_or_else(|| AppError::Login("网页登录没有取到登录状态，请重新登录".into()))?;

    // 用 token 调 getInfo：既校验凭证有效，也拿到 uid 与昵称
    let client = api::rencaiya::RenCaiYaClient::new(token.clone())?;
    let (uid, name) = client
        .user_info()
        .await
        .map_err(|e| AppError::Login(format!("博思凭证校验失败: {e}")))?;

    // 登录完成、uid 已知：把登录用的临时浏览器身份整体归入平台账号节点。
    // 之后认证/考试窗口直接用节点身份，登录态不再丢失。
    platform::adopt_login_web(&app, &uid).await?;

    let mut data = state.store.load()?;
    data.accounts
        .retain(|a| !(a.platform == Platform::RenCaiYa && a.uid == uid));
    data.accounts.push(StoredAccount {
        platform: Platform::RenCaiYa,
        uid: uid.clone(),
        fid: String::new(),
        name: name.clone(),
        school: None,
        dept: None,
        stu_no: None,
        cookies: cookies.clone(),
        local_storage,
        saved_at: store::now_unix(),
    });
    state.store.save(&data)?;
    state.upsert_rencaiya_token(&uid, token);

    Ok(AccountInfo {
        uid,
        platform: Platform::RenCaiYa,
        fid: String::new(),
        package: RENCAIYA_SOURCE.to_string(),
        name,
        school: None,
        dept: None,
        stu_no: None,
        cookie_count: cookies.len(),
        auth_expires_at: None,
        error: None,
    })
}

/// 内置浏览器里登录了人才呀：把整套 cookie 回写到对应平台账号节点。
///
/// 平台账号节点是凭据唯一来源；这里不关心窗口来自哪次操作，只要是人才呀的
/// 登录态就按 token 核实 uid，覆盖该账号节点（账号不在库里就补一条）。
/// 每次页面加载都会调到这里，所以先拿 token 和库里比一遍，已同步就立刻返回，
/// 不重复打网络。
pub(crate) fn sync_browser_rencaiya_login(list: Vec<(String, String)>) -> Result<()> {
    let cookies: BTreeMap<String, String> = list.into_iter().collect();
    let token = cookies.get("token").cloned().unwrap_or_default();
    if token.is_empty() {
        return Ok(());
    }
    let store = crate::store::AccountStore::new();
    let mut data = store.load()?;
    if data
        .accounts
        .iter()
        .any(|a| a.platform == Platform::RenCaiYa && a.cookies.get("token") == Some(&token))
    {
        return Ok(());
    }
    let client = api::rencaiya::RenCaiYaClient::new(token.clone())?;
    let (uid, name) = tauri::async_runtime::block_on(client.user_info())
        .map_err(|e| AppError::Login(format!("内置浏览器登录核实失败: {e}")))?;
    if let Some(acc) = data
        .accounts
        .iter_mut()
        .find(|a| a.platform == Platform::RenCaiYa && a.uid == uid)
    {
        acc.cookies = cookies;
        acc.saved_at = store::now_unix();
    } else {
        data.accounts.push(StoredAccount {
            platform: Platform::RenCaiYa,
            uid: uid.clone(),
            fid: String::new(),
            name,
            school: None,
            dept: None,
            stu_no: None,
            cookies,
            local_storage: BTreeMap::new(),
            saved_at: store::now_unix(),
        });
    }
    store.save(&data)?;
    crate::diag::log(
        "rencaiya",
        &format!("内置浏览器登录已回写平台账号节点：uid={uid}"),
    );
    Ok(())
}

/// 退出博思账号：删除本地凭证与内存 token
#[tauri::command]
pub(crate) fn logout_rencaiya_account(
    state: tauri::State<'_, AppState>,
    uid: String,
) -> Result<()> {
    let mut data = state.store.load()?;
    data.accounts
        .retain(|a| !(a.platform == Platform::RenCaiYa && a.uid == uid));
    state.store.save(&data)?;
    state.remove_rencaiya_token(&uid);
    Ok(())
}

/// Cookie 字符串（`k=v; k2=v2`）→ map；空段与无 `=` 的段直接丢弃
pub(crate) fn parse_cookie_string(raw: &str) -> BTreeMap<String, String> {
    raw.split(';')
        .filter_map(|part| {
            let part = part.trim();
            let (k, v) = part.split_once('=')?;
            let k = k.trim();
            if k.is_empty() {
                return None;
            }
            Some((k.to_string(), v.trim().to_string()))
        })
        .collect()
}
