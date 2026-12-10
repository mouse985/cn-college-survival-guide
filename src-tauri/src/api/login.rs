//! 网页登录：手机号 + 密码 → 官方 fanyalogin → 整套 Cookie
//!
//! 网页登录的身份来源。学习通网页登录只做账号密码校验（实测本次无验证码、
//! 无设备指纹校验），下发的 Cookie 作用域是 `.chaoxing.com`，与学习通 APP
//! 内的凭证同域同权限，因此课程/活动/签到等原生接口都能直接复用这套凭证
//! （实测 55 门课、17 条活动、presign 页均正常，见 docs/api.md §1.1）。

use crate::api::client::{RISK_CONTROL_TEXT, WEB_UA, error_chain, set_cookie_entries};
use crate::error::{AppError, Result};
use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::Engine;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

/// 官方 login.js 里的固定密钥（同时也是 IV），16 字节 ASCII
const LOGIN_KEY: [u8; 16] = *b"u2oh6Vu^HWe4_AES";

const LOGIN_URL: &str = "https://passport2.chaoxing.com/fanyalogin";
const LOGIN_REFERER: &str =
    "https://passport2.chaoxing.com/login?refer=http%3A%2F%2Fi.chaoxing.com";

/// 原生接口真正校验的 5 个 Cookie（消融实验结论，见 docs/api.md §1.1）。
/// 缺任意一个都会表现为「请登录后再试」或课程列表返 0 门，
/// 所以登录成功必须当场校验，不能等后续接口报错才发现。
const REQUIRED_COOKIES: [&str; 5] = ["UID", "_uid", "uf", "_d", "vc3"];

/// 网页登录结果：整套 Cookie + 账号昵称
pub struct WebCredential {
    pub cookies: BTreeMap<String, String>,
    pub name: Option<String>,
}

/// 学通登录表单的字段加密：AES-128-CBC + PKCS7，输出 Base64
///
/// 手机号和密码都用同一把密钥（也是 IV），这是官方 login.js 里的固定值，
/// 不是每个会话协商出来的——所以可以硬编码，服务端认的就是这对常量。
pub fn encrypt(plain: &str) -> Result<String> {
    let cipher = Aes128CbcEnc::new((&LOGIN_KEY).into(), (&LOGIN_KEY).into());
    let ciphertext = cipher.encrypt_padded_vec_mut::<Pkcs7>(plain.as_bytes());
    Ok(base64::engine::general_purpose::STANDARD.encode(ciphertext))
}

/// 用手机号 + 密码走官方网页登录，拿回会话凭证
///
/// 失败一律直接报错（密码错误 / 需要验证码 / 风控页），不做任何降级。
pub async fn fanyalogin(uname: &str, password: &str) -> Result<WebCredential> {
    let form: Vec<(&str, String)> = vec![
        ("fid", "-1".to_string()),
        ("uname", encrypt(uname)?),
        ("password", encrypt(password)?),
        // 业务来源：手机端 mooc 站点
        ("refer", "http%3A%2F%2Fi.mooc.chaoxing.com".to_string()),
        // t=true 表示密码已加密
        ("t", "true".to_string()),
        ("forbidotherlogin", "0".to_string()),
        ("validate", String::new()),
        ("doubleFactorLogin", "0".to_string()),
        ("independentId", "0".to_string()),
        ("independentNameId", "0".to_string()),
    ];

    let http = reqwest::Client::builder()
        .user_agent(WEB_UA)
        .timeout(Duration::from_secs(20))
        // 登录结果与 Set-Cookie 全部在这一个 POST 的响应里，不需要跟着跳转
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| AppError::Http(format!("构建登录客户端失败: {e}")))?;

    let resp = http
        .post(LOGIN_URL)
        .header("Referer", LOGIN_REFERER)
        .header("Origin", "https://passport2.chaoxing.com")
        .form(&form)
        .send()
        .await
        .map_err(|e| AppError::Http(format!("登录请求失败: {}", error_chain(&e))))?;

    let status = resp.status();
    // 先摘 Cookie 再读 body：body 会消费响应
    let cookies: BTreeMap<String, String> = set_cookie_entries(resp.headers())
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let body = resp
        .text()
        .await
        .map_err(|e| AppError::Http(format!("读取登录响应失败: {}", error_chain(&e))))?;

    if !status.is_success() {
        return Err(AppError::Http(format!("登录接口 HTTP {status}: {body}")));
    }
    if body.contains(RISK_CONTROL_TEXT) {
        return Err(AppError::Api(
            "登录被风控页拦截，请等待一段时间后重试".into(),
        ));
    }

    let json: Value = serde_json::from_str(&body).map_err(|e| {
        let snippet: String = body.chars().take(160).collect();
        AppError::Login(format!("登录响应不是 JSON: {e}；原文: {snippet}"))
    })?;

    // 成功是 {"status":true,...}；失败是 {"result":false,"errorMsg":"..."}
    if json.get("status") != Some(&Value::Bool(true)) {
        let msg = json
            .get("errorMsg")
            .and_then(|v| v.as_str())
            .unwrap_or("账号或密码不正确");
        return Err(AppError::Login(msg.to_string()));
    }

    for name in REQUIRED_COOKIES {
        if !cookies.contains_key(name) {
            return Err(AppError::Login(format!(
                "登录响应缺少关键凭证 {name}（账号可能被限制网页登录）"
            )));
        }
    }

    let name = json
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());

    Ok(WebCredential { cookies, name })
}

#[cfg(test)]
mod tests {
    use super::encrypt;

    /// 与官方 login.js 的参考实现逐字节对齐（参考密文由 Python cryptography 生成）
    #[test]
    fn encrypt_matches_reference() {
        assert_eq!(encrypt("13800138000").unwrap(), "yYcVatS+4J+JGnm88UM56A==");
    }
}
