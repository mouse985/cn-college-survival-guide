//! 学生真实资料：登录成功那一刻就取回来，姓名/学校/院系/学号一次到位
//!
//! 网页登录（`api::login::fanyalogin`）的响应里**并不总有** `name` 字段，
//! 手机号登录尤其常见——于是账号库里只剩 uid，等到要发签到时才发现少一个字段。
//! 这里按「越接近登录态越优先」的顺序问几个官方接口，第一个读出非空姓名的就用它，
//! 顺带把学校、院系、学号也捞回来；拿不到的字段一律留空，不影响登录。
//!
//! 全都拿不到也不算失败：`sign_submit` 还有第二条路——签到页 HTML 里的隐藏域。

use crate::api::client::ChaoxingClient;
use serde_json::Value;

/// 这些接口都以「站内已登录页」为 Referer，否则部分接口会 302 到登录页
const REFERER: &str = "https://i.chaoxing.com/base";

/// 候选资料接口，按实测成功率排序
///
/// 1. `sso .../userLogin4Uname.do`：网页登录态下最稳，直接给 `msg.name`；
/// 2. `i.chaoxing.com/base`：个人中心页，退化时用 HTML 里的 `<input id="name">`；
/// 3. `mobilelearn .../getUserInfo`：APP 侧接口，前两个都被改版时才轮到它。
fn candidates(uid: &str) -> Vec<String> {
    vec![
        "https://sso.chaoxing.com/apis/login/userLogin4Uname.do".to_string(),
        "https://i.chaoxing.com/base".to_string(),
        format!("https://mobilelearn.chaoxing.com/v2/apis/user/getUserInfo?uid={uid}"),
    ]
}

/// 一个账号能拿到的真实资料；字段全空表示这次什么都没取到
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    /// 真名（签到报文必须带这个，不是昵称）
    pub name: Option<String>,
    /// 学校名，例如「长春师范大学」
    pub school: Option<String>,
    /// 院系/学院
    pub dept: Option<String>,
    /// 学号
    pub stu_no: Option<String>,
    /// 学校 ID：登录响应里常有，Cookie 里没有时才用它补
    pub fid: Option<String>,
}

impl Profile {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.school.is_none()
            && self.dept.is_none()
            && self.stu_no.is_none()
            && self.fid.is_none()
    }

    /// 把 `other` 里非空、而自己没有的字段补进来
    fn merge_missing(&mut self, other: Profile) {
        if self.name.is_none() {
            self.name = other.name;
        }
        if self.school.is_none() {
            self.school = other.school;
        }
        if self.dept.is_none() {
            self.dept = other.dept;
        }
        if self.stu_no.is_none() {
            self.stu_no = other.stu_no;
        }
        if self.fid.is_none() {
            self.fid = other.fid;
        }
    }

    /// 资料够用了吗：姓名是必需的，学校/学校ID 任意一个到位就收工，
    /// 免得登录时白打三个请求
    fn enough(&self) -> bool {
        self.name.is_some() && (self.school.is_some() || self.fid.is_some())
    }
}

/// 问服务端要整套资料；全都拿不到返回全空结构（不报错，让调用方走兜底）
pub async fn fetch_profile(client: &ChaoxingClient, uid: &str) -> Profile {
    let mut got = Profile::default();
    for url in candidates(uid) {
        match client.get_ajax_web(&url, REFERER).await {
            Ok(text) => {
                let part = pick_profile(&text);
                if !part.is_empty() {
                    crate::diag::log(
                        "profile",
                        &format!("从 {} 取到资料 {}", short_url(&url), part.summary()),
                    );
                } else {
                    crate::diag::log(
                        "profile",
                        &format!(
                            "{} 里没读出资料（{} 字符）",
                            short_url(&url),
                            text.chars().count()
                        ),
                    );
                }
                got.merge_missing(part);
                if got.enough() {
                    break;
                }
            }
            Err(e) => {
                crate::diag::log("profile", &format!("{} 取资料失败: {e}", short_url(&url)));
            }
        }
    }
    got
}

/// 只要姓名的老入口（签到直发用它，逻辑与 `fetch_profile` 共用一套解析）
pub async fn fetch_name(client: &ChaoxingClient, uid: &str) -> Option<String> {
    fetch_profile(client, uid).await.name
}

impl Profile {
    /// 日志里用的紧凑描述，别把整份资料写进日志
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(v) = &self.name {
            parts.push(format!("姓名={v}"));
        }
        if let Some(v) = &self.school {
            parts.push(format!("学校={v}"));
        }
        if let Some(v) = &self.dept {
            parts.push(format!("院系={v}"));
        }
        if let Some(v) = &self.stu_no {
            parts.push(format!("学号={v}"));
        }
        if let Some(v) = &self.fid {
            parts.push(format!("fid={v}"));
        }
        if parts.is_empty() {
            "（空）".to_string()
        } else {
            parts.join(" ")
        }
    }
}

/// 从 JSON 或 HTML 里抠资料
///
/// 服务端不同入口的返回结构完全不统一（`msg` / `data` / 顶层扁平 / 直接是 HTML 页），
/// 写死一种路径必然在某个入口上失效，所以这里做的是「按字段名深度搜索」。
pub(crate) fn pick_profile(text: &str) -> Profile {
    let mut profile = Profile::default();
    if let Ok(json) = serde_json::from_str::<Value>(text) {
        profile.name = json_field(&json, NAME_KEYS, 20);
        profile.school = json_field(&json, SCHOOL_KEYS, 60);
        profile.dept = json_field(&json, DEPT_KEYS, 60);
        profile.stu_no = json_field(&json, STU_NO_KEYS, 32);
        profile.fid = json_field(&json, FID_KEYS, 12).filter(|v| v.chars().all(|c| c.is_ascii_digit()));
    }
    // 文本扫描：JSON 片段里直接找键，HTML 里找隐藏域/属性
    if profile.name.is_none() {
        for key in ["\"name\":\"", "\"realName\":\"", "\"uname\":\""] {
            if let Some(rest) = text.split(key).nth(1) {
                if let Some(v) = rest.split('"').next() {
                    if let Some(name) = clean_field(v, 20) {
                        profile.name = Some(name);
                        break;
                    }
                }
            }
        }
    }
    // 个人中心页把资料放在隐藏域里：id="name" / id="school" / id="fid" …
    for (field, ids, max) in [
        (&mut profile.name, &["name", "userName", "userNameText"][..], 20usize),
        (&mut profile.school, &["schoolname", "schoolName", "school"][..], 60),
        (&mut profile.dept, &["deptName", "dept", "department"][..], 60),
        (&mut profile.stu_no, &["stuNo", "studentNo", "studentno"][..], 32),
        (&mut profile.fid, &["fid", "schoolid"][..], 12),
    ] {
        if field.is_some() {
            continue;
        }
        for id in ids {
            if let Some(v) = attr_value(text, id) {
                if let Some(clean) = clean_field(&v, max) {
                    *field = Some(clean);
                    break;
                }
            }
        }
    }
    profile
}

const NAME_KEYS: &[&str] = &["name", "realName", "uname"];
const SCHOOL_KEYS: &[&str] = &["schoolname", "schoolName", "unitName"];
const DEPT_KEYS: &[&str] = &["deptName", "dept", "department", "college", "faculty"];
const STU_NO_KEYS: &[&str] = &["stuNo", "studentNo", "stuno", "sno", "studentCode"];
const FID_KEYS: &[&str] = &["fid", "schoolid", "schoolId"];

/// 在 JSON 里按字段名深度搜索，返回第一个合法值
///
/// 不做「先猜路径」：同一份响应在不同学校/版本上层级会变，
/// 而字段名反而稳定。深度限 6 层，避免递归进大数组。
fn json_field(json: &Value, keys: &[&str], max: usize) -> Option<String> {
    fn walk(node: &Value, keys: &[&str], max: usize, depth: usize) -> Option<String> {
        if depth > 6 {
            return None;
        }
        match node {
            Value::Object(map) => {
                for key in keys {
                    if let Some(v) = map.get(*key) {
                        let raw = match v {
                            Value::String(s) => Some(s.clone()),
                            // fid / schoolid 这类常常是数字
                            Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        };
                        if let Some(raw) = raw {
                            if let Some(clean) = clean_field(&raw, max) {
                                return Some(clean);
                            }
                        }
                    }
                }
                for (_, v) in map {
                    if let Some(hit) = walk(v, keys, max, depth + 1) {
                        return Some(hit);
                    }
                }
                None
            }
            Value::Array(items) => {
                for v in items {
                    if let Some(hit) = walk(v, keys, max, depth + 1) {
                        return Some(hit);
                    }
                }
                None
            }
            _ => None,
        }
    }
    walk(json, keys, max, 0)
}

/// 只在 `<input id="…">` 自己的标签里找 `value="…"`，避免抓到隔壁字段
fn attr_value(html: &str, id: &str) -> Option<String> {
    let marker = format!("id=\"{id}\"");
    let pos = html.find(&marker)?;
    let start = html[..pos].rfind('<')?;
    let end = pos + html[pos..].find('>')?;
    let tag = &html[start..end];
    let vpos = tag.find("value=\"")? + "value=\"".len();
    let rest = &tag[vpos..];
    Some(rest[..rest.find('"')?].to_string())
}

/// 字段合法性：非空、不像 HTML/占位符、长度合理
///
/// 服务端有些入口会把「null」「undefined」原样当字符串吐出来，
/// 也有把整段 JSON 塞进 value 的，这些都不能当资料用。
fn clean_field(raw: &str, max: usize) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() || value.chars().count() > max {
        return None;
    }
    if value.contains('<') || value.contains('{') || value.contains('\\') || value.contains('"') {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "null" | "undefined" | "none" | "false" | "true" | "0"
    ) {
        return None;
    }
    Some(value.to_string())
}

fn short_url(url: &str) -> String {
    let trimmed = url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    trimmed.chars().take(48).collect()
}

#[cfg(test)]
mod tests {
    use super::{pick_profile, Profile};

    fn name_of(text: &str) -> Option<String> {
        pick_profile(text).name
    }

    #[test]
    fn 从用户信息接口读姓名() {
        let json = r#"{"result":true,"msg":{"uid":360238207,"name":"蔡光豪","fid":7016}}"#;
        assert_eq!(name_of(json).as_deref(), Some("蔡光豪"));
    }

    #[test]
    fn 从扁平结构读姓名() {
        let json = r#"{"status":"success","data":{"realName":"李三"}}"#;
        assert_eq!(name_of(json).as_deref(), Some("李三"));
    }

    #[test]
    fn 从个人中心页的隐藏域读姓名() {
        let html = r#"<form><input type="text" id="school" value="长春师范大学"><input id="name" value="王五" /><input id="email" value="a@b.c"></form>"#;
        assert_eq!(name_of(html).as_deref(), Some("王五"));
    }

    #[test]
    fn 空值和占位符不算姓名() {
        assert_eq!(name_of(r#"{"msg":{"name":""}}"#), None);
        assert_eq!(name_of(r#"{"msg":{"name":"null"}}"#), None);
        assert_eq!(name_of("<html>not logged in</html>"), None);
    }

    #[test]
    fn 一次取全姓名学校院系学号() {
        let json = r#"{"result":true,"msg":{"uid":360238207,"name":"蔡光豪","fid":7016,
            "schoolname":"长春师范大学","deptName":"计算机科学与技术学院","stuNo":"2415010106"}}"#;
        let p = pick_profile(json);
        assert_eq!(
            p,
            Profile {
                name: Some("蔡光豪".into()),
                school: Some("长春师范大学".into()),
                dept: Some("计算机科学与技术学院".into()),
                stu_no: Some("2415010106".into()),
                fid: Some("7016".into()),
            }
        );
    }

    #[test]
    fn 嵌套再深也能找到学号() {
        let json = r#"{"data":{"student":{"info":{"stuNo":"2021001"}}}}"#;
        assert_eq!(pick_profile(json).stu_no.as_deref(), Some("2021001"));
    }

    #[test]
    fn fid只认数字() {
        let json = r#"{"fid":"这是学校名不是ID"}"#;
        assert_eq!(pick_profile(json).fid, None);
    }

    #[test]
    fn 个人中心页能读出学校与学号() {
        let html = r#"<input id="school" value="长春师范大学"><input id="stuNo" value="2415010106"><input id="fid" value="7016">"#;
        let p = pick_profile(html);
        assert_eq!(p.school.as_deref(), Some("长春师范大学"));
        assert_eq!(p.stu_no.as_deref(), Some("2415010106"));
        assert_eq!(p.fid.as_deref(), Some("7016"));
    }
}
