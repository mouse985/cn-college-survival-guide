use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::{Course, FaceLock, ScanVideoOutcome, VideoTask};
use percent_encoding::percent_decode_str;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

/// 章节树接口的 fields 参数（缺失该参数时服务端不返回 knowledge 节点）
const CHAPTER_FIELDS: &str = "id,bbsid,classscore,isstart,allowdownload,chatid,name,state,isfiled,visiblescore,hideclazz,begindate,forbidintoclazz,coursesetting.fields(id,courseid,hiddencoursecover,coursefacecheck),course.fields(id,belongschoolid,name,infocontent,objectid,app,bulletformat,mappingcourseid,imageurl,teacherfactor,jobcount,knowledge.fields(id,name,indexOrder,parentnodeid,status,isReview,layer,label,jobcount,begintime,endtime,attachment.fields(id,type,objectid,extension).type(video)))";

/// 章节卡片列表接口的 fields 参数
const CARD_FIELDS: &str = "id,parentnodeid,indexorder,label,layer,name,begintime,createtime,lastmodifytime,status,jobUnfinishedCount,clickcount,openlock,card.fields(id,knowledgeid,title,knowledgeTitile,description,cardorder).contentcard(all)";

/// 卡片列表接口固定 token（网页端 JS 写死的常量，与账号无关）
const CARD_TOKEN: &str = "4faa8662c59590c6f43ae9fe5b002b42";

/// 章节节点（gas/clazz 的 knowledge.data[]）
pub(crate) struct ChapterNode {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) label: String,
}

/// 章节里的一张卡片（gas/knowledge 的 card.data[]）
pub(crate) struct CardNode {
    pub(crate) title: String,
    /// 卡片描述 HTML，作业任务点的 iframe 就藏在这里
    pub(crate) description: String,
}

/// 扫描一门课全部章节的卡片级视频任务点（只读，不发任何播放上报）
///
/// 流程：章节树 → 每章卡片列表 → 每张卡片拉 SSR → 取 attachments 里的视频任务点。
/// 完成状态只认 `isPassed`，不根据 playTime / attDuration 推断。
/// 命中验证码立即停下，把已扫到的任务 + 触发地址一起返回。
///
/// `on_task` 每扫到一个任务点回调一次，用于后台扫描的「扫到即显示」；
/// `on_chapter` 每完成一章回调一次（已扫描章数, 总章数）。
/// `should_cancel` 在每次发请求前检查：用户点「重新扫描」时旧任务必须立刻停手，
/// 否则两轮扫描会同时打同一批接口。
pub async fn scan_video_tasks(
    client: &ChaoxingClient,
    course: &Course,
    mut should_cancel: impl FnMut() -> bool,
    mut on_chapter: impl FnMut(usize, usize),
    mut on_task: impl FnMut(&VideoTask),
) -> Result<ScanVideoOutcome> {
    let mut tasks = Vec::new();
    let mut face_locked = Vec::new();

    let chapters = match fetch_chapters(client, course).await {
        Ok(v) => v,
        Err(AppError::Captcha(url)) => {
            return Ok(ScanVideoOutcome {
                items: tasks,
                captcha_url: Some(url),
                face_locked,
            });
        }
        Err(e) => return Err(e),
    };
    let total = chapters.len();
    on_chapter(0, total);

    for (index, chapter) in chapters.iter().enumerate() {
        if should_cancel() {
            break;
        }
        let cards = match fetch_cards(client, course, chapter.id).await {
            Ok(v) => v,
            Err(AppError::Captcha(url)) => {
                return Ok(ScanVideoOutcome {
                    items: tasks,
                    captcha_url: Some(url),
                    face_locked,
                });
            }
            Err(e) => return Err(e),
        };
        for (card_index, card) in cards.iter().enumerate() {
            if should_cancel() {
                break;
            }
            let html = match fetch_card_html(client, course, chapter.id, card_index).await {
                Ok(v) => v,
                Err(AppError::Captcha(url)) => {
                    return Ok(ScanVideoOutcome {
                        items: tasks,
                        captcha_url: Some(url),
                        face_locked,
                    });
                }
                Err(e) => return Err(e),
            };
            // 人脸卡片里没有 AttachmentSetting，跳过并把卡片位置带回，
            // 用户完成官方人脸后重新扫描即可读到任务点
            if card_requires_face(&html) {
                face_locked.push(FaceLock {
                    chapter_id: chapter.id,
                    chapter_name: chapter_display_name(chapter),
                    card_index: card_index as i32,
                    card_title: card.title.clone(),
                });
                continue;
            }
            // 未开放的章节卡片返回的是「章节未开放！」提示页，没有 AttachmentSetting。
            // 这不是错误：整门课里往往只有部分章节开放，跳过该卡片继续扫后面的章节，
            // 否则一个未开放章节会让整门课的任务点全部扫不出来。
            let setting = match extract_attachment_setting(&html) {
                Ok(setting) => setting,
                Err(e) => {
                    if let Some(tip) = blank_tip(&html) {
                        crate::diag::log(
                            "study",
                            &format!(
                                "跳过未开放卡片：章节={} 卡片={} 提示={tip}",
                                chapter_display_name(chapter),
                                card.title
                            ),
                        );
                        continue;
                    }
                    return Err(e);
                }
            };
            let progress_tip = extract_tip_info(&html);
            let collected = collect_video_tasks(
                course,
                chapter,
                card_index,
                &card.title,
                &setting,
                progress_tip,
            )?;
            for task in &collected {
                on_task(task);
            }
            tasks.extend(collected);
        }
        on_chapter(index + 1, total);
    }
    Ok(ScanVideoOutcome {
        items: tasks,
        captcha_url: None,
        face_locked,
    })
}

/// 拉章节树
pub(crate) async fn fetch_chapters(
    client: &ChaoxingClient,
    course: &Course,
) -> Result<Vec<ChapterNode>> {
    let url = format!(
        "https://mooc1-api.chaoxing.com/gas/clazz?id={}&personid={}&fields={CHAPTER_FIELDS}&view=json",
        course.class_id, course.cpi
    );
    // gas/* 是客户端的原生接口，服务端按 UA 分流：浏览器 UA 一律返回 403 权限页
    // （「很抱歉，您没有权限访问这个页面」），APP UA 才 200。网页版根本不调这套接口
    // （HAR 里 338 个请求没有任何 gas/*），所以这里必须走 APP 通道，不能走 get_web。
    let text = client.get(&url).await?;
    ensure_not_captcha(&text, &url)?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("章节接口响应不是 JSON: {e}")))?;

    let knowledge = json
        .pointer("/data/0/course/data/0/knowledge/data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AppError::Api("章节接口缺少 data[0].course.data[0].knowledge.data".into())
        })?;

    let mut chapters = Vec::new();
    for item in knowledge {
        let id = item
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| AppError::Api("章节节点缺少 id 字段".into()))?;
        chapters.push(ChapterNode {
            id,
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            label: item
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(chapters)
}

/// 拉某章节的卡片列表
pub(crate) async fn fetch_cards(
    client: &ChaoxingClient,
    course: &Course,
    knowledge_id: i64,
) -> Result<Vec<CardNode>> {
    let time = unix_millis();
    let url = format!(
        "https://mooc1-api.chaoxing.com/gas/knowledge?id={knowledge_id}&courseid={}&fields={CARD_FIELDS}&view=json&token={CARD_TOKEN}&_time={time}",
        course.course_id
    );
    // 同 gas/clazz：浏览器 UA 会拿到 403 权限页，只有 APP UA 才返回 JSON
    let text = client.get(&url).await?;
    ensure_not_captcha(&text, &url)?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("卡片列表响应不是 JSON: {e}")))?;

    let data = json
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::Api("卡片列表缺少 data 字段".into()))?;
    // 章节目录里的父节点（如「第X章」标题行）本身没有卡片，这是合法状态
    if data.is_empty() {
        return Ok(Vec::new());
    }
    // 同上：空章节可能不返回 card 字段
    let empty = Vec::new();
    let card_data = data[0]
        .pointer("/card/data")
        .and_then(Value::as_array)
        .unwrap_or(&empty);

    // 顺序即 SSR 的 num 参数（参考实现直接按返回顺序取下标）
    let cards: Vec<CardNode> = card_data
        .iter()
        .map(|card| CardNode {
            title: card
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: card
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect();
    Ok(cards)
}

/// 拉单张卡片的 SSR 页（num = 卡片序号）
pub(crate) async fn fetch_card_html(
    client: &ChaoxingClient,
    course: &Course,
    knowledge_id: i64,
    card_index: usize,
) -> Result<String> {
    let url = format!(
        "https://mooc1-api.chaoxing.com/knowledge/cards?clazzid={}&courseid={}&knowledgeid={knowledge_id}&num={card_index}&isPhone=1&control=true&cpi={}",
        course.class_id, course.course_id, course.cpi
    );
    let text = client.get_web(&url).await?;
    ensure_not_captcha(&text, &url)?;
    Ok(text)
}

/// 从卡片 SSR 的 attachments 中筛出「视频 + 任务点 + 未完成」
fn collect_video_tasks(
    course: &Course,
    chapter: &ChapterNode,
    card_index: usize,
    card_title: &str,
    setting: &Value,
    progress_tip: Option<String>,
) -> Result<Vec<VideoTask>> {
    let attachments = setting
        .get("attachments")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::Api(format!("卡片缺少 attachments 字段（{}）", chapter.name)))?;

    let where_ = || format!("{} / 第 {card_index} 张卡片（{card_title}）", chapter.name);
    let mut tasks = Vec::new();

    for (i, a) in attachments.iter().enumerate() {
        let module = a
            .pointer("/property/module")
            .and_then(Value::as_str)
            .unwrap_or("");
        if module != "insertvideo" {
            continue;
        }
        // 非任务点的视频不在本次范围内（job 字段缺失也按非任务点处理）
        if !a.get("job").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        // 超星只在视频「已通过」时才下发 isPassed（真实样本：通过 => isPassed:true + playTime；
        // 未通过 => 两个字段都省略），所以缺失即未通过，与参考实现 `isPassed.(bool)` 的默认语义一致。
        let is_passed = match a.get("isPassed") {
            Some(v) => v.as_bool().ok_or_else(|| {
                AppError::Api(format!("isPassed 字段类型异常（{} 第 {i} 项）", where_()))
            })?,
            None => false,
        };
        if is_passed {
            continue;
        }

        let object_id = a
            .pointer("/property/objectid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppError::Api(format!(
                    "视频任务点缺少 objectid 字段（{} 第 {i} 项）",
                    where_()
                ))
            })?
            .to_string();
        let job_id = string_field(a.pointer("/property/jobid"))
            .or_else(|| string_field(a.pointer("/property/_jobid")))
            .ok_or_else(|| {
                AppError::Api(format!(
                    "视频任务点缺少 jobid 字段（{} 第 {i} 项）",
                    where_()
                ))
            })?;
        // attDuration 在附件顶层（真实样本），单位秒
        let duration = int_field(a.get("attDuration")).ok_or_else(|| {
            AppError::Api(format!(
                "视频任务点缺少 attDuration 字段（{} 第 {i} 项）",
                where_()
            ))
        })?;
        // playTime 只在有观看进度时下发，单位毫秒；从未播放过则缺失 => 0
        let play_time_ms = match a.get("playTime") {
            Some(v) => int_field(Some(v)).ok_or_else(|| {
                AppError::Api(format!("playTime 字段类型异常（{} 第 {i} 项）", where_()))
            })?,
            None => 0,
        };
        let name = a
            .pointer("/property/name")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AppError::Api(format!(
                    "视频任务点缺少 name 字段（{} 第 {i} 项）",
                    where_()
                ))
            })?;
        let title = percent_decode_str(name).decode_utf8_lossy().to_string();

        tasks.push(VideoTask {
            course_name: course.name.clone(),
            course_id: course.course_id,
            class_id: course.class_id,
            chapter_id: chapter.id,
            chapter_name: chapter_display_name(chapter),
            card_index: card_index as i32,
            card_title: card_title.to_string(),
            title,
            object_id,
            job_id,
            is_job: true,
            is_passed: false,
            duration,
            play_time_ms,
            progress_tip: progress_tip.clone(),
        });
    }
    Ok(tasks)
}

/// 章节展示名：标签 + 名称（服务端 label 可能是数字或「第X章」）
pub(crate) fn chapter_display_name(chapter: &ChapterNode) -> String {
    let label = chapter.label.trim();
    let name = chapter.name.trim();
    match (label.is_empty(), name.is_empty()) {
        (false, false) => format!("{label} {name}"),
        (true, false) => name.to_string(),
        (false, true) => label.to_string(),
        (true, true) => String::new(),
    }
}

/// 卡片 SSR 是否是学习通的人脸采集页
///
/// 普通卡片里也会内嵌人脸弹窗模板（协议文案等），不能只搜「人脸识别」四个字，
/// 否则会把所有视频都误判成需要人脸。可靠的标记只有三种：
/// 1. 参考实现里使用的 `title : "人脸识别"`；
/// 2. 独立人脸采集页的隐藏域 `<input ... value="1" id="faceBlockEnter"/>`；
/// 3. 卡片脚本里的 `var faceBlockEnter = 1;`（非 0 才拦截）。
pub(crate) fn card_requires_face(html: &str) -> bool {
    html.contains("title : \"人脸识别\"")
        || hidden_input_nonzero(html, "faceBlockEnter")
        || js_var_nonzero(html, "faceBlockEnter")
}

/// 隐藏域的值是否非 0：`<input type="hidden" value="1" id="faceBlockEnter"/>`
fn hidden_input_nonzero(html: &str, id: &str) -> bool {
    let marker = format!("id=\"{id}\"");
    let Some(pos) = html.find(&marker) else {
        return false;
    };
    let start = pos.saturating_sub(200);
    let window = &html[start..pos];
    let Some(value_pos) = window.rfind("value=\"") else {
        return false;
    };
    let rest = &window[value_pos + "value=\"".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<i64>().map(|v| v > 0).unwrap_or(false)
}

/// 脚本变量是否非 0：`var faceBlockEnter = 1;`（可能先声明 0、后续再赋值，逐处扫描）
fn js_var_nonzero(html: &str, name: &str) -> bool {
    let marker = format!("{name} = ");
    let mut from = 0;
    while let Some(rel) = html[from..].find(&marker) {
        let value_start = from + rel + marker.len();
        let rest = &html[value_start..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.parse::<i64>().map(|v| v > 0).unwrap_or(false) {
            return true;
        }
        from = value_start;
    }
    false
}

/// 从 SSR HTML 中提取 `window.AttachmentSetting = {...};`
pub(crate) fn extract_attachment_setting(html: &str) -> Result<Value> {
    // 人脸抽检页没有 AttachmentSetting，必须先明确报错，不能落到笼统的「缺少字段」
    if card_requires_face(html) {
        return Err(AppError::Api(
            "该卡片要求人脸识别，请先完成人脸后再扫描".into(),
        ));
    }
    let marker = "window.AttachmentSetting";
    let hint = blank_tip(html)
        .map(|t| format!("（页面提示：{t}）"))
        .unwrap_or_default();
    let pos = html
        .find(marker)
        .ok_or_else(|| AppError::Api(format!("章节卡片缺少 AttachmentSetting{hint}")))?;
    let after = pos + marker.len();
    let start = after
        + html[after..]
            .find('{')
            .ok_or_else(|| AppError::Api(format!("AttachmentSetting 后没有 JSON 对象{hint}")))?;
    let slice = json_object_slice(html, start)
        .ok_or_else(|| AppError::Api(format!("AttachmentSetting JSON 括号未闭合{hint}")))?;
    serde_json::from_str(slice)
        .map_err(|e| AppError::Api(format!("解析 AttachmentSetting 失败: {e}")))
}

/// 从 start（指向 `{`）开始做括号配对，返回完整的 JSON 对象文本
///
/// JSON 字符串里可能出现 `{` `}`（如 otherInfo 里的花括号），
/// 必须跳过字符串内容与转义字符，否则会提前截断。
fn json_object_slice(text: &str, start: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for i in start..bytes.len() {
        let ch = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == b'\\' {
                escaped = true;
            } else if ch == b'"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

/// 卡片上的学习进度控制提示（div.tipInfo），没有则返回 None
fn extract_tip_info(html: &str) -> Option<String> {
    let marker = html.find("class=\"tipInfo\"")?;
    let content_start = marker + html[marker..].find('>')? + 1;
    let close = content_start + html[content_start..].find("</div>")?;
    let text = collapse_ws(&strip_tags(&html[content_start..close]));
    if text.is_empty() { None } else { Some(text) }
}

/// 非正常页面的提示文案（`<p class="blankTips">章节未开放！</p>`）
fn blank_tip(html: &str) -> Option<String> {
    let marker = html.find("blankTips")?;
    let content_start = marker + html[marker..].find('>')? + 1;
    let close = content_start + html[content_start..].find("</p>")?;
    let text = collapse_ws(&strip_tags(&html[content_start..close]));
    (!text.is_empty()).then_some(text)
}

/// 去掉 HTML 标签，只保留文字
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

/// 把连续空白压成单空格并去掉首尾空白
fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 验证码页面必须立刻停下：阶段 0 不做任何自动验证。
///
/// 错误里带上触发验证码的 URL，上层据此拉起原生 WebView 让用户手动验证。
pub(crate) fn ensure_not_captcha(text: &str, url: &str) -> Result<()> {
    if text.contains("请输入验证码") || text.contains("请输入图片中的验证码") {
        return Err(AppError::Captcha(url.to_string()));
    }
    Ok(())
}

/// 字段可能是字符串也可能是数字（学习通两种混用）
pub(crate) fn string_field(v: Option<&Value>) -> Option<String> {
    let v = v?;
    if let Some(s) = v.as_str() {
        return (!s.is_empty()).then(|| s.to_string());
    }
    v.as_i64().map(|n| n.to_string())
}

/// 字段可能是数字也可能是数字字符串
fn int_field(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
