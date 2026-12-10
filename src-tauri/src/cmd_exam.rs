//! 入口 7「考试直达」：把学生自己那门课的考试直接顶到答题页，答题仍走入口 6。
//!
//! 两步：① `exam_tasks` 列出这门课的考试（只读 task-list）；② `exam_enter` 打开
//! 任务页 → 点掉「我已阅读并同意」+「继续考试」→ 停在答题页，之后由页内小点
//! 触发入口 6 的通用识别/写回。
//!
//! 需要考试码或人脸的考试不点，只报 `need`，让人自己处理。

use regex::Regex;
use serde::Serialize;
use std::path::PathBuf;

use crate::error::{AppError, Result};
use crate::state::AppState;

const TASK_LIST: &str = "https://mooc1-api.chaoxing.com/mooc-ans/exam/phone/task-list?";
const TASK_PAGE_REF: &str = "https://mooc1-api.chaoxing.com/exam-ans/exam/phone/task-list";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExamTask {
    pub url: String,
    pub taskref_id: String,
    pub enc_task: String,
    pub title: String,
    pub status: String,
    pub remain: String,
    pub open: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExamTaskList {
    pub url: String,
    pub chars: usize,
    pub items: Vec<ExamTask>,
    pub raw_path: String,
    pub sample: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExamTaskPage {
    pub url: String,
    pub chars: usize,
    pub raw_path: String,
    pub paper_ids: Vec<String>,
    pub app_only: bool,
    pub notice: String,
    pub sample: String,
}

fn re(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|e| AppError::Page(format!("正则编译失败: {e}")))
}

fn text_of(html: &str) -> String {
    let br = Regex::new(r"(?i)<\s*br\s*/?>").expect("br 正则");
    let block = Regex::new(r"(?i)</\s*(p|div|li|tr|h\d)\s*>").expect("块级正则");
    let tag = Regex::new(r"(?s)<[^>]*>").expect("标签正则");
    let mut s = br.replace_all(html, "\n").into_owned();
    s = block.replace_all(&s, "\n").into_owned();
    s = tag.replace_all(&s, "").into_owned();
    s = s
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    s.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_task_list(html: &str) -> Vec<ExamTask> {
    let mut out: Vec<ExamTask> = Vec::new();
    let Ok(item) = re(r#"(?is)<li[^>]*onclick="goTask\(this\);"([^>]*)>(.*?)</li>"#) else {
        return out;
    };
    let attr = |attrs: &str, name: &str| -> String {
        let pat = format!(r#"{name}="([^"]*)""#);
        re(&pat)
            .ok()
            .and_then(|r| r.captures(attrs).map(|c| c[1].to_string()))
            .unwrap_or_default()
    };
    let label = |body: &str| -> String {
        re(r#"(?s)aria-label='([^']*)'"#)
            .ok()
            .and_then(|r| r.captures(body).map(|c| c[1].to_string()))
            .unwrap_or_default()
    };
    let field = |label: &str, key: &str| -> String {
        let flat = label.split_whitespace().collect::<Vec<_>>().join(" ");
        flat.split(';')
            .map(str::trim)
            .filter_map(|part| part.split_once('：'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .unwrap_or_default()
    };

    for caps in item.captures_iter(html) {
        let attrs = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let body = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let url = attr(attrs, "data");
        if url.is_empty() {
            continue;
        }
        let text = label(body);
        let enc_task = re(r"[?&]enc_task=([0-9a-zA-Z]+)")
            .ok()
            .and_then(|r| r.captures(&url).map(|c| c[1].to_string()))
            .unwrap_or_default();
        let taskref_id = re(r"[?&]taskrefId=(\d+)")
            .ok()
            .and_then(|r| r.captures(&url).map(|c| c[1].to_string()))
            .unwrap_or_default();
        if out
            .iter()
            .any(|t| t.taskref_id == taskref_id && !taskref_id.is_empty())
        {
            continue;
        }
        out.push(ExamTask {
            url,
            taskref_id,
            enc_task,
            title: field(&text, "考试名称"),
            status: field(&text, "考试状态"),
            remain: field(&text, "剩余时间"),
            open: attr(attrs, "data-stopexam") != "1",
        });
    }
    out
}

/// 学生视角：这门课有哪些考试（只读）
#[tauri::command]
pub(crate) async fn exam_tasks(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    course_id: String,
    class_id: String,
    cpi: String,
) -> Result<ExamTaskList> {
    let session = state.session(&uid)?;
    let url = format!("{TASK_LIST}courseId={course_id}&classId={class_id}&cpi={cpi}");
    let (html, _final_url) = session.client.get_page_app(&url, TASK_PAGE_REF).await?;
    let raw_path = exam_dir(&app, &uid)?.join("task-list.html");
    std::fs::write(&raw_path, html.as_bytes())?;

    let items = parse_task_list(&html);
    let flat = html.split_whitespace().collect::<Vec<_>>().join(" ");
    let anchor = flat.find("goTask(").unwrap_or(0);
    let start = anchor.saturating_sub(200);
    let sample: String = flat.chars().skip(start).take(2400).collect();

    Ok(ExamTaskList {
        url,
        chars: html.chars().count(),
        items,
        raw_path: raw_path.to_string_lossy().into_owned(),
        sample,
    })
}

/// 学生视角：打开考试任务页（只 GET，不点开始）
#[tauri::command]
pub(crate) async fn exam_task_page(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    url: String,
    ua: Option<String>,
) -> Result<ExamTaskPage> {
    let session = state.session(&uid)?;
    let (html, _final_url) = match ua.as_deref() {
        Some(custom) if !custom.trim().is_empty() => {
            session.client.get_page_ua(&url, TASK_PAGE_REF, custom).await?
        }
        _ => session.client.get_page_app(&url, TASK_PAGE_REF).await?,
    };
    let name = format!(
        "task-{}.html",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    let raw_path = exam_dir(&app, &uid)?.join(&name);
    std::fs::write(&raw_path, html.as_bytes())?;

    let mut paper_ids: Vec<String> = Vec::new();
    if let Ok(r) = re(r#"(?:testPaperId|paperId|examId)["'\s:=&]+(\d+)"#) {
        for caps in r.captures_iter(&html) {
            if let Some(m) = caps.get(1) {
                let id = m.as_str().to_string();
                if !paper_ids.contains(&id) {
                    paper_ids.push(id);
                }
            }
        }
    }
    let flat = html.split_whitespace().collect::<Vec<_>>().join(" ");
    let anchor = flat
        .find("testPaperId")
        .or_else(|| flat.find("examId"))
        .or_else(|| flat.find("captcha"))
        .unwrap_or(0);
    let start = anchor.saturating_sub(400);
    let sample: String = flat.chars().skip(start).take(2400).collect();

    let notice = text_of(&html)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let notice: String = notice.chars().take(200).collect();
    let app_only = paper_ids.is_empty()
        && (notice.contains("只允许手机学习通APP考试")
            || notice.contains("请在手机学习通APP")
            || notice.contains("仅限APP"));

    Ok(ExamTaskPage {
        url,
        chars: html.chars().count(),
        raw_path: raw_path.to_string_lossy().into_owned(),
        paper_ids,
        app_only,
        notice,
        sample,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExamEnter {
    /// 停在哪个窗口上（入口 6 的页内小点就在这个窗口里）
    pub label: String,
    /// 页面最终地址
    pub page_url: String,
    /// 是否已经进到答题页
    pub entered: bool,
    /// 挡住直入的原因：`code`（要考试码）/ `face`（要人脸）/ `unknown`（没认出来）
    pub need: String,
    /// 给人看的一句话
    pub note: String,
    /// 答题页里认到的题块数
    pub questions: usize,
    /// 题目所在的内层框架地址（学习通考试页是两层壳）
    pub inner: String,
}

/// 打开考试任务页并把「继续考试」点掉
///
/// 只在「不需要考试码、不需要人脸」时点；点完轮询到答题页出现题块才返回成功。
/// 学习通考试页是两层壳：外壳 `task-exam` → 内层 `reVersionTestStartNew#INNER`，
/// 内层再按 `start=1..N` 逐屏预加载。所以这里能认到外层 iframe 也算「已到位」，
/// 真正的题目识别交给入口 6（`run_cert_fill` 自己会跳进内层）。
#[cfg(target_os = "windows")]
#[tauri::command]
pub(crate) async fn exam_enter(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    uid: String,
    url: String,
) -> Result<ExamEnter> {
    use tauri::Manager;

    if !url.contains("chaoxing.com") || !url.contains("taskrefId=") {
        return Err(AppError::Api(
            "这不是一条考试任务链接（缺少 taskrefId 或不是学习通域名）".into(),
        ));
    }
    if !uid.is_empty() {
        crate::diag::log("exam", &format!("[{uid}] 考试直达：{url}"));
    }
    // 多账号共用同一个 WebView2 配置目录：先把这个账号的 Cookie 注入浏览器窗口，
    // 否则窗口里可能还留着上一个账号的登录态，考试页会跳登录/提示无权。
    let cookies = {
        let session = state.session(&uid)?;
        session
            .client
            .cookie_map()
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    crate::platform::open_browser_web_authed(&app, &url, &cookies, &uid).await?;
    let label = crate::platform::BROWSER_WINDOW.to_string();

    let mut page_url = String::new();
    let mut title = String::new();
    let mut questions = 0usize;
    let mut frames = 0usize;
    let mut inner = String::new();
    let mut entered = false;
    let mut need = String::new();
    let mut note = String::new();
    let mut last_url = String::new();
    let mut eval_fails = 0usize;

    // 上限 120 秒：手机版考试页按 start=1..N 逐屏预加载，真机 85 题要一两分钟。
    for _round in 0..240usize {
        if app.get_webview_window(&label).is_none() {
            return Err(AppError::Platform("答题窗口被关闭了，考试直达中止".into()));
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let raw = match crate::platform::page_eval(&app, &label, ENTER_JS) {
            Ok(v) => {
                eval_fails = 0;
                v
            }
            Err(e) => {
                // 逐屏预加载期间整页导航，eval 会连续失败；窗口还在就继续等。
                // 连续 30 秒都读不到才判定窗口已经不可用。
                eval_fails += 1;
                if eval_fails >= 60 {
                    return Err(AppError::Platform(format!("读考试页失败：{e}")));
                }
                continue;
            }
        };
        let info: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| AppError::Platform(format!("考试页状态解析失败：{e}；原文：{raw}")))?;
        page_url = info
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        title = info
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        questions = info
            .get("questions")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        frames = info
            .get("frames")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        inner = info
            .get("inner")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if page_url != last_url {
            crate::diag::log(
                "exam",
                &format!(
                    "[{label}] 页面 {}（题块={questions} 框架={frames}）",
                    brief(&page_url, 120)
                ),
            );
            last_url = page_url.clone();
        }
        if questions > 0 {
            entered = true;
            note = "答题页已就绪".into();
            break;
        }
        let blocked = info
            .get("need")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if !blocked.is_empty() {
            need = blocked;
            note = info
                .get("note")
                .and_then(|v| v.as_str())
                .unwrap_or("这场考试有前置门槛，没有替你点")
                .to_string();
            break;
        }
        // 外壳上认不到题块、但已经定位到考试内层框架：算「到位」。
        // 入口 6 识别时会自己按同源框架跳进去，这里再等外层永远等不到题。
        if !inner.is_empty() {
            entered = true;
            note = "已到考试外壳，题目在内层框架里；点页内小圆点开始".into();
            break;
        }
        let page_note = info
            .get("note")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        if !page_note.is_empty() {
            note = page_note;
        }
    }

    if !entered && need.is_empty() {
        if note.is_empty() {
            note = format!("等了 120 秒没进到答题页（最后地址：{}）", brief(&page_url, 120));
        } else {
            note = format!("{note}（最后地址：{}）", brief(&page_url, 120));
        }
    }

    crate::diag::log(
        "exam",
        &format!(
            "[{label}] 结果 entered={entered} questions={questions} frames={frames} need={} title={} note={}",
            if need.is_empty() { "无" } else { &need },
            brief(&title, 40),
            note
        ),
    );

    Ok(ExamEnter {
        label,
        page_url,
        entered,
        need,
        note,
        questions,
        inner,
    })
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub(crate) async fn exam_enter(
    _app: tauri::AppHandle,
    _state: tauri::State<'_, AppState>,
    _uid: String,
    _url: String,
) -> Result<ExamEnter> {
    Err(AppError::Platform(
        "考试直达依赖桌面端内置浏览器，手机端请直接用学习通 App".into(),
    ))
}

#[cfg(target_os = "windows")]
fn brief(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

/// 在考试页里做一次判定：认出作答控件就报「到了」；否则看有没有门槛、点不点得动
///
/// 判「到了」不能只认外层：学习通考试是两层壳，外层 `task-exam` 里嵌
/// `reVersionTestStartNew#INNER`，题目全在内层。这里对同源内层直接读 DOM，
/// 跨域读不到时退化成「有内层框架就算到位」，由入口 6 自己跳进去识别。
const ENTER_JS: &str = r#"(function () {
  var out = { url: location.href, title: document.title, questions: 0, need: "", note: "", clicked: false, inner: "", frames: 0, text: "" };
  var doc = document;
  function visible(el) {
    if (!el) return false;
    try { return !!(el.offsetWidth || el.offsetHeight || el.getClientRects().length); } catch (e) { return false; }
  }
  function countIn(d) {
    if (!d) return 0;
    var n = d.querySelectorAll(".questionLi").length;
    if (n === 0) n = d.querySelectorAll("div[id^=sigleQuestionDiv_]").length;
    if (n === 0) n = d.querySelectorAll(".answerBg").length;
    if (n === 0) n = d.querySelectorAll("input[id^=answer], textarea[name^=answer], [contenteditable=true]").length;
    return n;
  }
  var blocks = countIn(doc);
  var frames = doc.querySelectorAll("iframe");
  out.frames = frames.length;
  if (blocks === 0) {
    for (var i = 0; i < frames.length; i++) {
      var f = frames[i];
      var src = f.src || f.getAttribute("src") || "";
      if (!src || src.indexOf("javascript:") === 0 || src === "about:blank") continue;
      if (!/chaoxing\.com/i.test(src)) continue;
      if (!/exam|preview|test/i.test(src)) continue;
      out.inner = src;
      try {
        var idoc = f.contentDocument;
        if (idoc) blocks = Math.max(blocks, countIn(idoc));
      } catch (e) {}
      break;
    }
  }
  out.questions = blocks;
  if (blocks > 0) {
    out.note = out.inner ? "题目在内层框架里" : "答题页已就绪";
    return JSON.stringify(out);
  }
  out.text = String((doc.body && doc.body.innerText) || "").replace(/\s+/g, " ").slice(0, 80);

  var codeBox = doc.getElementById("code");
  var faceBox = doc.getElementById("faceDetection");
  var faceOn = faceBox && String(faceBox.value || "") === "1";
  var start = doc.getElementById("start");
  var bodyText = String((doc.body && doc.body.innerText) || "");
  if (faceOn || /人脸识别|人脸验证|请完成人脸/.test(bodyText)) {
    out.need = "face";
    out.note = "这场考试要人脸识别，需要你自己先采集一次，之后我再接手";
    return JSON.stringify(out);
  }
  var codeVisible = codeBox && visible(codeBox) && String(codeBox.type || "").toLowerCase() !== "hidden";
  if (codeVisible || /(请输入|输入)考试码|考试码[:：]|考试验证码/.test(bodyText)) {
    out.need = "code";
    out.note = "这场考试要考试码，把码填进去点继续，再按答题小点";
    return JSON.stringify(out);
  }
  if (!start) {
    out.note = out.inner ? "已到考试外壳，题目在内层框架里" : "这一页没有「继续考试」按钮（可能还在加载）";
    return JSON.stringify(out);
  }
  if (!window.__qqExamStartClicked) {
    var agree = doc.getElementById("agreeRules");
    try {
      if (agree) {
        var cls = String(agree.className || "");
        var on = /check|on|active|selected/i.test(cls) || agree.checked === true || agree.getAttribute("aria-checked") === "true";
        if (!on) {
          agree.click();
          var lab = doc.querySelector("label[for=agreeRules]");
          if (lab) lab.click();
        }
      }
    } catch (e) {}
    try {
      start.click();
    } catch (e) {
      out.note = "点「继续考试」抛错：" + e;
      return JSON.stringify(out);
    }
    window.__qqExamStartClicked = true;
    out.clicked = true;
    out.note = "已点「继续考试」";
    return JSON.stringify(out);
  }
  out.clicked = true;
  out.note = "已点过「继续考试」，等答题页加载";
  return JSON.stringify(out);
})()"#;

fn exam_dir(app: &tauri::AppHandle, uid: &str) -> Result<PathBuf> {
    use tauri::Manager;
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Io(format!("取应用数据目录失败: {e}")))?;
    let safe: String = uid
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = base.join("exam").join(safe);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
