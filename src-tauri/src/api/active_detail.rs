//! 签到活动详情：presign 页判定签到类型 + 解析教师位置

use crate::api::client::ChaoxingClient;
use crate::api::geo;
use crate::error::{AppError, Result};

/// 教师设置的位置（地址 + WGS84 坐标）
pub struct TeacherLocation {
    pub address: String,
    pub lat: f64,
    pub lng: f64,
    /// 坐标估算误差半径（米），前端据此提示「该点可能偏差多少」
    pub accuracy: f64,
    /// 命中的 POI 名称，便于用户核对是不是那栋楼
    pub label: String,
}

/// presign 页的四种状态
///
/// 关键点：活动列表里的 nameOne 是**老师自定义的签到标题**（如「第六章2」），
/// 不是签到类型。位置/普通/手势/二维码必须靠 presign 页本身判定，否则
/// 老师一改标题，按名字过滤就永远扫不到。
pub enum SignPage {
    /// 位置签到，且页面带出了教师设置的地址（或至少带出了坐标）
    Location(TeacherLocation),
    /// 位置签到，但页面既没给地址也没给坐标
    ///
    /// 老师只在地图上圈了点、或页面改版后字段换了名字就会这样。活动本身
    /// 仍然要列出来——坐标由用户手动选点补，不因为解析不到地址就整条消失。
    LocationUnknown,
    /// 手势签到，附带教师设置的手势编码（如 "12357"）
    Gesture(String),
    /// 签到码签到，附带四位数字码
    SignCode(String),
    /// 可签，但不是位置签到（普通/二维码/拍照）
    NotLocation,
    /// 页面提示已签到
    AlreadySigned,
    /// 页面提示已过教师设置的截止时间
    Expired,
}

/// 拉取 presign 签到页，判定类型；位置签到顺带地理编码成 WGS84 坐标
pub async fn inspect_sign_page(
    client: &ChaoxingClient,
    course_id: i64,
    class_id: i64,
    active_id: i64,
    uid: &str,
) -> Result<SignPage> {
    let url = format!(
        "https://mobilelearn.chaoxing.com/newsign/preSign?courseId={course_id}&classId={class_id}\
         &activePrimaryId={active_id}&general=1&sys=1&ls=1&appType=15&uid={uid}&isTeacherViewOpen=0"
    );
    let html = client.get_web(&url).await?;

    // 每拉到一次签到页就重新解析百度 AK：它是超星的，随时可能轮换。
    // 解析的是已经抓下来的 HTML，不额外发请求。
    let _ = geo::observe_baidu_ak(&html);

    // 1) 状态页优先：签到已过期 / 已经签到过，页面会换成极简提示页，
    //    此时页面上根本没有 locationText，必须先判状态再判类型。
    if let Some(text) = extract_status_text(&html) {
        if text.contains("已过教师设置的截止时间") {
            return Ok(SignPage::Expired);
        }
        if text.contains("已签到") {
            return Ok(SignPage::AlreadySigned);
        }
    }

    // 2) 类型标题：presign 页把签到类型写在 <p id="selectionTitle"> 里，
    //    手势签到页就是「手势签到」。位置签到同样有该节点，所以先判手势再判位置。
    if let Some(title) = extract_selection_title(&html) {
        if title.contains("手势") {
            let code = fetch_active_sign_code(client, active_id).await?;
            return Ok(SignPage::Gesture(code));
        }
        // 学生端标题是「签到码」；部分版本写作「验证码签到」。
        // 取码失败不让整条活动消失：类型已经判出来了，码留空由界面提示重试。
        if is_sign_code_title(&title) {
            let code = fetch_active_sign_code(client, active_id)
                .await
                .unwrap_or_default();
            return Ok(SignPage::SignCode(code));
        }
    }

    // 3) 位置签到页一定有隐藏 input#locationText（服务端渲染教师地址）。
    //    没有这个节点就不是位置签到页：普通/二维码/拍照都从这里分出去。
    let Some(raw_address) = extract_location_text(&html) else {
        return Ok(SignPage::NotLocation);
    };
    let address = raw_address.trim().to_string();
    let point = extract_page_point(&html);
    // 诊断：页面里的经纬度到底是哪来的。只标点不填地址的活动很少见，
    // 出问题时要能立刻看出是解析错了还是页面压根没给值。
    crate::diag::log(
        "sign",
        &format!(
            "位置签到页坐标 activeId={active_id} 地址空={} 解析={:?} lat候选={:?} lng候选={:?}",
            address.is_empty(),
            point,
            input_value(&html, "latitude").or_else(|| js_number(&html, "latitude")),
            input_value(&html, "longitude").or_else(|| js_number(&html, "longitude")),
        ),
    );

    // 3a) 地址是空串：老师只在地图上点了点，没填文字地址。
    //     这种情况页面通常还带着经纬度隐藏域，直接用坐标，别把活动丢掉。
    if address.is_empty() {
        if let Some((lat, lng)) = point {
            let (lng, lat) = geo::bd09_to_wgs84(lng, lat);
            return Ok(SignPage::Location(TeacherLocation {
                address: "教师在地图上标注的点".to_string(),
                lat,
                lng,
                // 没有文字地址就无从做楼栋级校正，按「教师点位」给一个保守半径
                accuracy: 60.0,
                label: "教师点位".to_string(),
            }));
        }
        //     两样都没有：仍然算位置签到，坐标留给用户手动选点。页面结构可能
        //     已经改版，把实际出现的 id 记一条，下次照着补解析规则。
        crate::diag::log(
            "sign",
            &format!(
                "位置签到页无地址无坐标 activeId={active_id} ids={}",
                id_list(&html)
            ),
        );
        return Ok(SignPage::LocationUnknown);
    }

    // 4) 地址 → BD09 → WGS84（Android GPS 用 WGS84）
    //    走「地理编码打底 + 楼栋级 POI 检索校正」，尽量把误差压到 30 米内
    let est = geo::geocode_address_precise(&address).await?;
    let (lng, lat) = geo::bd09_to_wgs84(est.lng, est.lat);
    Ok(SignPage::Location(TeacherLocation {
        address,
        lat,
        lng,
        accuracy: est.accuracy_m,
        label: est.label,
    }))
}

/// presign 页标题是不是签到码（验证码）签到
///
/// 「签到二维码」不含「签到码」这个子串，所以不会被误判；
/// 抽成独立函数是为了能单测——判错会把二维码签到塞进验证码桶。
fn is_sign_code_title(title: &str) -> bool {
    title.contains("签到码") || title.contains("验证码")
}

/// 取活动设置的数字码
///
/// 同一个字段承载两种语义：手势签到是连线顺序（"12357"），
/// 签到码签到是四位数字（"4821"）。学生端 presign 页里的
/// `<input id="signCode">` 在服务端渲染时是空串，真实值只能由
/// GET /v2/apis/active/getPPTActiveInfo?activeId= → data.signCode 下发。
async fn fetch_active_sign_code(client: &ChaoxingClient, active_id: i64) -> Result<String> {
    let url = format!(
        "https://mobilelearn.chaoxing.com/v2/apis/active/getPPTActiveInfo?activeId={active_id}"
    );
    let text = client.get(&url).await?;
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("签到详情响应不是 JSON: {e}")))?;

    let result = json.get("result").and_then(|v| v.as_i64()).unwrap_or(-1);
    if result != 1 {
        let msg = json.get("msg").and_then(|v| v.as_str()).unwrap_or("无消息");
        return Err(AppError::Api(format!(
            "获取签到数字码失败（result={result}）: {msg}，activeId={active_id}"
        )));
    }

    let code = json
        .pointer("/data/signCode")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if code.is_empty() {
        return Err(AppError::Api(format!(
            "签到活动未下发数字码（activeId={active_id}）"
        )));
    }
    Ok(code.to_string())
}

/// 提取 <p id="selectionTitle">…</p> 的纯文本（签到类型标题）；没有该节点返回 None
fn extract_selection_title(html: &str) -> Option<String> {
    let marker = "id=\"selectionTitle\"";
    let idx = html.find(marker)?;
    let start = html[idx..].find('>')? + idx + 1;
    let end = html[start..].find("</p>")? + start;
    Some(strip_tags(&html[start..end]))
}

/// 提取提示页 <h1 id="statuscontent">…</h1> 的纯文本；页面没有该节点返回 None
fn extract_status_text(html: &str) -> Option<String> {
    let marker = "id=\"statuscontent\"";
    let idx = html.find(marker)?;
    let start = html[idx..].find('>')? + idx + 1;
    let end = html[start..].find("</h1>")? + start;
    Some(strip_tags(&html[start..end]))
}

/// 去掉 HTML 标签并压缩空白（提示文案里夹着 <br/>）
fn strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join("")
}

/// 从 <input type="hidden" id="locationText" value="…"> 取地址
///
/// 只在**同一个 input 标签内**找 value：直接在 marker 之后全文找 `value="`
/// 会抓到后面其它表单域的值（标签属性顺序一变就取到错误地址）。
fn extract_location_text(html: &str) -> Option<String> {
    let marker = "id=\"locationText\"";
    let idx = html.find(marker)?;
    let tag_start = html[..idx].rfind('<')?;
    let tag_end = html[idx..].find('>')? + idx;
    let tag = &html[tag_start..tag_end];
    let vidx = tag.find("value=\"")?;
    let rest = &tag[vidx + "value=\"".len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// 页面里藏着的经纬度（有些活动只标点不填地址）
///
/// 依次试 `<input id="latitude" value="…">`、`id="longitude"`，以及脚本里的
/// `var latitude = 43.8` 写法。超星前端用的是百度地图，取到的按 BD09 处理。
fn extract_page_point(html: &str) -> Option<(f64, f64)> {
    let lat = input_value(html, "latitude").or_else(|| js_number(html, "latitude"))?;
    let lng = input_value(html, "longitude").or_else(|| js_number(html, "longitude"))?;
    let lat: f64 = lat.parse().ok()?;
    let lng: f64 = lng.parse().ok()?;
    // 0 是「没设置」的哨兵值，不是真坐标（几内亚湾）。
    // -1 也是哨兵：实测没在地图上标点的位置签到页会给 latitude=-1&longitude=-1，
    // 放过它就会算出 (-1.00914, -1.02266) 这种坐标，直接发给服务端等于瞎签。
    // 中国境内真实经纬度绝不会落到 |值| ≤ 1，所以按「1 度以内都不认」处理。
    if lat.abs() <= 1.0 || lng.abs() <= 1.0 || lat.abs() > 90.0 || lng.abs() > 180.0 {
        return None;
    }
    Some((lat, lng))
}

/// 取 `id="key"` 所在标签内的 value（只看同一个标签，避免串到后面的域）
fn input_value(html: &str, key: &str) -> Option<String> {
    let marker = format!("id=\"{key}\"");
    let idx = html.find(&marker)?;
    let tag_start = html[..idx].rfind('<')?;
    let tag_end = html[idx..].find('>')? + idx;
    let tag = &html[tag_start..tag_end];
    let vidx = tag.find("value=\"")?;
    let rest = &tag[vidx + "value=\"".len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// 脚本里 `latitude = 43.81` / `latitude: 43.81` 这类写法取值
fn js_number(html: &str, key: &str) -> Option<String> {
    let idx = html.find(key)?;
    let rest = &html[idx + key.len()..];
    let rest = rest.trim_start_matches([' ', '\t', '"', '\'']);
    let rest = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':'))?;
    let rest = rest.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .unwrap_or(rest.len());
    let num = rest[..end].trim();
    if num.is_empty() { None } else { Some(num.to_string()) }
}

/// 页面里出现过的 id 列表（诊断用：改版后靠它反推字段名）
fn id_list(html: &str) -> String {
    let mut ids: Vec<&str> = Vec::new();
    let mut rest = html;
    while let Some(idx) = rest.find("id=\"") {
        let tail = &rest[idx + 4..];
        let Some(end) = tail.find('"') else { break };
        let id = &tail[..end];
        if !ids.contains(&id) {
            ids.push(id);
        }
        if ids.len() >= 24 {
            break;
        }
        rest = &tail[end..];
    }
    ids.join(",")
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 识别签到码与验证码标题() {
        assert!(is_sign_code_title("签到码"));
        assert!(is_sign_code_title("验证码签到"));
        assert!(!is_sign_code_title("签到二维码"));
        assert!(!is_sign_code_title("位置签到"));
        assert!(!is_sign_code_title("手势签到"));
    }

    #[test]
    fn 地址为空时读页面坐标() {
        let html = r#"<input type="hidden" id="locationText" value="">
            <input type="hidden" id="latitude" value="43.8821">
            <input type="hidden" id="longitude" value="125.3245">"#;
        assert_eq!(extract_location_text(html).as_deref(), Some(""));
        assert_eq!(extract_page_point(html), Some((43.8821, 125.3245)));
    }

    #[test]
    fn 零坐标不当作真点位() {
        let html = r#"<input id="latitude" value="0"><input id="longitude" value="0">"#;
        assert_eq!(extract_page_point(html), None);
    }

    #[test]
    fn 负一哨兵不当作真点位() {
        // 实测：没在地图上标点的位置签到页下发 latitude=-1&longitude=-1
        let html = r#"<input type="hidden" id="latitude" value="-1">
            <input type="hidden" id="longitude" value="-1">"#;
        assert_eq!(extract_page_point(html), None);
    }

    #[test]
    fn 脚本里的经纬度也能读() {
        let html = "<script>var latitude = 43.8821, longitude = 125.3245;</script>";
        assert_eq!(extract_page_point(html), Some((43.8821, 125.3245)));
    }

    #[test]
    fn 只取本标签内的value() {
        // id 在前、value 在后是正常渲染顺序；value 后面跟别的域不能串
        let html = r#"<input id="locationText" name="x" value="长春师范大学"><input id="other" value="错的">"#;
        assert_eq!(
            extract_location_text(html).as_deref(),
            Some("长春师范大学")
        );
    }
}
