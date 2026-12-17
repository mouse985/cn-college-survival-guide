use crate::api::client::ChaoxingClient;
use crate::error::{AppError, Result};
use crate::models::{SurveyPaper, WorkOption, WorkQuestion};
use scraper::{ElementRef, Html, Selector};
use std::collections::BTreeMap;

/// 问卷页的 Referer：入口来自活动列表，翻页/提交都当作用户从那里点进来
const REFERER: &str = "https://mobilelearn.chaoxing.com/ppt/activeAPI/taskactivelist";

/// 提交答案
const SUBMIT_PATH: &str = "https://mobilelearn.chaoxing.com/pptTestPaperStu/doQuestion";

/// 提交前的活动状态检查
const STATUS_PATH: &str = "https://mobilelearn.chaoxing.com/pptTestPaperStu/checkActiveStatus";

/// 拉取并解析一份问卷
///
/// 页面是服务端渲染的：`#formId` 里除了题目还有十几个隐藏字段（实测 13 个），
/// 题目直接写在 `#question{n}` 里。走 APP 通道（`get_page_app`），与活动列表
/// 同一个身份；用浏览器 UA 拿会掉到别的视图。
pub async fn fetch_paper(client: &ChaoxingClient, url: &str) -> Result<SurveyPaper> {
    let (html, _final_url) = client.get_page_app(url, REFERER).await?;
    parse_paper(&html)
}

/// 解析问卷页 HTML
///
/// 题目的答案控件决定了字段名：简答/填空是 `textarea[name="answer_<qid>"]`，
/// 选择/判断是 `input[name="answer_<qid>"]`。两者都以 `answer_` 前缀出现，
/// 所以按这个前缀反查题目，比按容器 id 反查更稳——容器类名在版本之间改过。
pub fn parse_paper(html: &str) -> Result<SurveyPaper> {
    let document = Html::parse_document(html);

    // 三个状态由页面结构区分，别混在一起：
    //   ended   —— `zre_end` 提示卡，活动已结束（本人没交过）
    //   answered—— `Prompt color_green` 的「已提交」条，本人已经交过
    //   其余    —— 进行中，正常下发题目与完整表单
    let ended = html.contains("zre_end");
    let answered = !ended && html.contains("Prompt color_green");

    // 表单字段原样抓取：页面提交就是 `$("#formId").serialize()`，
    // 字段全集由服务端决定（courseId / activeId / clientip / useragent / answeredNum
    // 这些都在里面）。只排除题目相关字段，它们按 questions 重新生成。
    let form_sel = selector("#formId");
    let input_sel = selector("input[name]");
    let mut fields: Vec<(String, String)> = Vec::new();
    let Some(form) = document.select(&form_sel).next() else {
        return Err(AppError::Api("问卷页缺少 #formId 表单".into()));
    };
    for input in form.select(&input_sel) {
        let Some(name) = input.value().attr("name") else {
            continue;
        };
        if name.starts_with("answer_") || name == "qId" {
            continue;
        }
        fields.push((
            name.to_string(),
            input.value().attr("value").unwrap_or("").to_string(),
        ));
    }
    // 只有「进行中」的页面才是完整表单（含 courseId）；终态页面字段是残缺的，
    // 拿它的字段集合去做必填校验只会误报
    if !ended && !answered {
        for required in ["activePrimaryId", "testPaperId", "classId", "courseId"] {
            if !fields.iter().any(|(key, _)| key == required) {
                return Err(AppError::Api(format!("问卷页表单缺少字段 {required}")));
            }
        }
    }

    let mut questions = Vec::new();
    let container_sel = selector("#answerQues [id^=question]");
    let answer_sel = selector("[name^=answer_]");
    let stem_sel = selector(".zsh_intitle h2, h2");
    let option_sel = selector(".zse_row");
    let option_text_sel = selector(".zse_opt_name, .zse_row_text, p");
    let textarea_sel = selector("textarea[name^=answer_]");
    let img_sel = selector("img");

    for container in document.select(&container_sel) {
        let id = container.value().attr("id").unwrap_or("");
        // 只认 question1 / question2 这种纯数字后缀，避免把 questionList 之类的节点算进来
        let Some(_n) = id
            .strip_prefix("question")
            .and_then(|n| n.parse::<usize>().ok())
        else {
            continue;
        };

        let Some(control) = container.select(&answer_sel).next() else {
            // 没有答案控件说明这题不需要作答（例如纯说明块）
            continue;
        };
        let Some(name) = control.value().attr("name") else {
            continue;
        };
        let qid = name
            .strip_prefix("answer_")
            .unwrap_or("")
            .trim()
            .to_string();
        if qid.is_empty() {
            continue;
        }

        let type_code = container
            .value()
            .attr("type")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);

        let (label, stem) = container
            .select(&stem_sel)
            .next()
            .map(|h| split_stem(&node_text(&h)))
            .unwrap_or_default();

        let options = container
            .select(&option_sel)
            .enumerate()
            .map(|(i, row)| WorkOption {
                label: option_label(i),
                text: row
                    .select(&option_text_sel)
                    .next()
                    .map(|e| clean_text(&node_text(&e)))
                    .unwrap_or_else(|| clean_text(&node_text(&row))),
                // 选择题的提交值就是选项字母；页面上的 input value 不一定可靠，
                // 但顺序稳定，按 A/B/C 生成不会错位
                value: option_label(i),
                images: row
                    .select(&img_sel)
                    .filter_map(|img| img.value().attr("src").map(|s| s.to_string()))
                    .filter(|s| !s.trim().is_empty())
                    .collect(),
            })
            .collect::<Vec<_>>();

        let blanks = container.select(&textarea_sel).count().max(1);
        let images = container
            .select(&img_sel)
            .filter_map(|img| img.value().attr("src").map(|s| s.to_string()))
            .filter(|s| !s.trim().is_empty())
            .collect();

        questions.push(WorkQuestion {
            qid,
            index: questions.len(),
            kind: kind_of(&label, type_code),
            type_code,
            label,
            stem,
            options,
            blanks,
            images,
            attachments: Vec::new(),
            course: None,
        });
    }

    if questions.is_empty() && !ended && !answered {
        return Err(AppError::Api(
            "问卷页里没有解析到任何题目：页面结构可能已变更".into(),
        ));
    }

    Ok(SurveyPaper {
        fields,
        ended,
        answered,
        questions,
    })
}

/// 提交前检查活动是否仍然开放
///
/// 页面自己的流程是：先 `checkActiveStatus`，`status == 1` 才允许提交。
/// 跳过这一步直接交，服务端回的东西和「提交成功」难以区分，所以必须先问一次。
pub async fn check_active(client: &ChaoxingClient, paper: &SurveyPaper) -> Result<()> {
    // 页面自己的 confirmSubmit 用的就是这两个字段 + appType，原样复刻
    let form = vec![
        ("classId".to_string(), paper_field(paper, "classId")?),
        (
            "activePrimaryId".to_string(),
            paper_field(paper, "activePrimaryId")?,
        ),
        ("appType".to_string(), "15".to_string()),
    ];
    let text = client.post_form_app(STATUS_PATH, &form, REFERER).await?;
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("活动状态响应不是 JSON: {e}")))?;
    match json.get("status").and_then(|v| v.as_i64()) {
        Some(1) => Ok(()),
        Some(2) => Err(AppError::Api("问卷已结束，无法提交".into())),
        Some(other) => Err(AppError::Api(format!("问卷状态异常（status={other}）"))),
        None => Err(AppError::Api(format!(
            "活动状态响应缺少 status 字段: {}",
            text.chars().take(160).collect::<String>()
        ))),
    }
}

/// 提交整份问卷
///
/// 页面的提交是 `$("#formId").serialize()`，即 urlencoded。
/// 表单元素上虽然写着 `enctype="multipart/form-data"`，但 jQuery 的 serialize
/// 走的是 `application/x-www-form-urlencoded`，以实际抓到的请求为准。
///
/// 字段基底直接用 `parse_paper` 抓到的原始表单，不在代码里另列白名单：
/// 服务端下发什么就交什么（`courseId` / `activeId` / `clientip` / `useragent`
/// 这些漏一个都会被拒）。页面上的 `#answeredNum` 没有 `name` 属性，`serialize()`
/// 本来就不会带它，所以这里也不臆造。
pub async fn submit_paper(
    client: &ChaoxingClient,
    paper: &SurveyPaper,
    answers: &BTreeMap<String, String>,
) -> Result<String> {
    let mut form = paper.fields.clone();

    // 每题的 qId 隐藏字段必须一起交，服务端按它核对题目范围
    for question in &paper.questions {
        form.push(("qId".into(), question.qid.clone()));
    }
    for question in &paper.questions {
        let value = answers.get(&question.qid).cloned().unwrap_or_default();
        form.push((format!("answer_{}", question.qid), value));
    }

    let text = client.post_form_app(SUBMIT_PATH, &form, REFERER).await?;
    // 提交成功与「状态异常」都是 JSON，必须看字段而不是只看 HTTP 200。
    // 注意这里的判定是 `status == 0`——与 checkActiveStatus 的 `1 == 进行中`
    // 不是同一套语义，页面自己的 success 回调就是按 0 判成功的。
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Api(format!("交卷响应不是 JSON: {e}")))?;
    match json.get("status").and_then(|v| v.as_i64()) {
        Some(0) => Ok(text),
        Some(other) => {
            let msg = json.get("msg").and_then(|v| v.as_str()).unwrap_or("");
            Err(AppError::Api(format!(
                "问卷提交被拒绝（status={other}）: {msg}"
            )))
        }
        None => Err(AppError::Api(format!(
            "交卷响应缺少 status 字段: {}",
            text.chars().take(160).collect::<String>()
        ))),
    }
}

/// 取表单里的必需字段（缺失说明页面结构和预期不符）
fn paper_field(paper: &SurveyPaper, name: &str) -> Result<String> {
    paper
        .field(name)
        .map(|v| v.to_string())
        .ok_or_else(|| AppError::Api(format!("问卷表单缺少字段 {name}")))
}

/// 解析 `#question{n}` 里的 `type` 与题干上的 `[题型]` 标签
fn split_stem(raw: &str) -> (String, String) {
    let text = clean_text(raw);
    let Some(start) = text.find('[') else {
        return (String::new(), text);
    };
    let Some(end) = text[start..].find(']') else {
        return (String::new(), text);
    };
    let label = text[start + 1..start + end].trim().to_string();
    let stem = text[start + end + 1..].trim().to_string();
    (label, stem)
}

/// 题型归一化：以题干上的中文标签为准，缺失时退回学习通的数字编码
fn kind_of(label: &str, type_code: i32) -> String {
    let by_label = match label {
        "单选题" | "单选" => Some("single"),
        "多选题" | "多选" => Some("multiple"),
        "判断题" | "判断" => Some("judge"),
        "填空题" | "填空" => Some("blank"),
        "简答题" | "简答" => Some("short"),
        "论述题" | "论述" => Some("essay"),
        _ => None,
    };
    if let Some(kind) = by_label {
        return kind.to_string();
    }
    match type_code {
        1 => "single",
        2 => "multiple",
        3 => "judge",
        4 | 5 | 6 => "short",
        7 => "blank",
        _ => "other",
    }
    .to_string()
}

fn option_label(index: usize) -> String {
    char::from(b'A' + (index as u8 % 26)).to_string()
}

fn selector(value: &str) -> Selector {
    Selector::parse(value).expect("选择器写死在代码里，不应当解析失败")
}

fn node_text(el: &ElementRef<'_>) -> String {
    el.text().collect::<Vec<_>>().join(" ")
}

/// 合并连续空白：题干里常有 `&nbsp;` 与换行，直接展示会出现大段空白
fn clean_text(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
