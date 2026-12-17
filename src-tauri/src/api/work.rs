use crate::api::client::{ChaoxingClient, origin_of, retry_transient};
use crate::api::study;
use crate::error::{AppError, Result};
use crate::models::{Course, WorkAttachment, WorkOption, WorkQuestion, WorkTask};
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// 题干/选项图片的真实地址属性顺序（站点用懒加载，src 常常是占位图）
const IMAGE_ATTRS: [&str; 4] = ["data-src", "data-original", "data-url", "src"];
const IMAGE_BASE: &str = "https://mooc1-api.chaoxing.com";
/// 站点图标/占位图，不属于题面
const IMAGE_PLACEHOLDER: [&str; 4] = ["loading", "blank.gif", "spacer", "grey.gif"];

/// 解析后的作业页
pub struct ParsedWork {
    pub hidden: BTreeMap<String, String>,
    pub questions: Vec<WorkQuestion>,
    /// 答题表单的 `action`（相对地址）。章节模板走固定字段拼 URL，
    /// 「作业/考试」模板则必须按这个 action 原样回放——它的 query 里带
    /// `token` / `totalQuestionNum`，自己拼一定漏参数。
    pub form_action: Option<String>,
}

/// 拉到的作业页（html + 最终地址 + 卡片 defaults.userid）
pub struct WorkPage {
    pub html: String,
    pub final_url: String,
    /// 卡片 defaults.userid：提交表单的 userId 必须用它，不能用 UID
    pub user_id: String,
}

/// 扫描一门课的全部作业任务点
///
/// 作业任务点不在卡片 SSR 的 attachments 里，而在 gas/knowledge 返回的
/// `description` HTML 的 iframe 数据中。这里只发章节/卡片两个只读接口，
/// 不碰任何作业页，所以扫描本身不会产生答题行为。
pub async fn list_work_tasks(
    client: &ChaoxingClient,
    course: &Course,
    mut on_chapter: impl FnMut(usize, usize, Vec<WorkTask>),
) -> Result<Vec<WorkTask>> {
    let chapters = study::fetch_chapters(client, course).await?;
    let total = chapters.len();
    on_chapter(0, total, Vec::new());

    let mut tasks = Vec::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let cards = study::fetch_cards(client, course, chapter.id).await?;
        // 本章扫到的任务点单独收集：既并入总结果，也整批交给回调，
        // 让界面在扫完这一章时就显示出来，不必等整门课扫完。
        let mut found = Vec::new();
        for (card_index, card) in cards.iter().enumerate() {
            for att in attachments_from_description(&card.description) {
                let module = att.get("module").and_then(Value::as_str).unwrap_or("");
                if module != "insertwork" && module != "work" {
                    continue;
                }
                // workid 必须是原始 hex，不能拼 schoolid 前缀：
                // 拼了服务端会把它当成另一个作业，直接回「此作业已被老师删除」
                let work_id = study::string_field(att.get("workid"))
                    .or_else(|| study::string_field(att.get("_workid")));
                let Some(work_id) = work_id else {
                    continue;
                };
                let job_id = study::string_field(att.get("jobid"))
                    .or_else(|| study::string_field(att.get("_jobid")))
                    .unwrap_or_else(|| format!("work-{work_id}"));
                found.push(WorkTask {
                    course_name: course.name.clone(),
                    course_id: course.course_id,
                    class_id: course.class_id,
                    chapter_id: chapter.id,
                    chapter_name: study::chapter_display_name(chapter),
                    card_index: card_index as i32,
                    card_title: card.title.clone(),
                    work_id,
                    job_id,
                    work_type: study::string_field(att.get("worktype")).unwrap_or_default(),
                });
            }
        }
        tasks.extend(found.iter().cloned());
        on_chapter(index + 1, total, found);
    }
    Ok(tasks)
}

/// 拉作业页：先取卡片 SSR 里的 enc/ktoken，再打开 mworkspecial
///
/// 返回 `(html, final_url)`：`final_url` 含 `selectWorkQuestionYiPiYue`
/// 表示这份作业已经交过，调用方必须跳过而不是重复提交。
pub async fn fetch_work_html(
    client: &ChaoxingClient,
    course: &Course,
    task: &WorkTask,
) -> Result<WorkPage> {
    let card_html =
        study::fetch_card_html(client, course, task.chapter_id, task.card_index as usize).await?;
    let setting = study::extract_attachment_setting(&card_html)?;

    let defaults = setting.get("defaults");
    let ktoken = defaults
        .and_then(|d| study::string_field(d.get("ktoken")))
        .unwrap_or_default();
    let user_id = defaults
        .and_then(|d| study::string_field(d.get("userid")))
        .unwrap_or_default();

    let mut enc = String::new();
    if let Some(list) = setting.get("attachments").and_then(Value::as_array) {
        for att in list {
            let prop = att.get("property");
            let module = prop
                .and_then(|p| p.get("module"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if module != "insertwork" && module != "work" {
                continue;
            }
            if study::string_field(prop.and_then(|p| p.get("workid"))).as_deref()
                != Some(task.work_id.as_str())
            {
                continue;
            }
            enc = att
                .get("enc")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            break;
        }
    }
    if enc.is_empty() {
        return Err(AppError::Api(format!(
            "卡片 SSR 里找不到 workid={} 的 enc，作业可能已被删除或改版",
            task.work_id
        )));
    }

    let url = format!(
        "https://mooc1-api.chaoxing.com/android/mworkspecial?courseid={}&workid={}&jobid={}&needRedirect=true&knowledgeid={}&userid={user_id}&ut=s&clazzId={}&cpi={}&ktoken={ktoken}&enc={enc}",
        course.course_id, task.work_id, task.job_id, task.chapter_id, course.class_id, course.cpi
    );
    let (html, final_url) = client.get_text_with_url(&url).await?;
    Ok(WorkPage {
        html,
        final_url,
        user_id,
    })
}

/// 解析作业页的题目、隐藏字段
///
/// 与网页端 DOM 严格对应：`.Py-mian1` 是题目块，`ul.answerList li` 是选项，
/// 隐藏 input 里有提交必需的 courseId/classId/workAnswerId 等。
pub fn parse_work(html: &str) -> Result<ParsedWork> {
    // 作业被老师关闭/已过截止时间时，服务端下发的是「信息提示」页而不是答题页，
    // 里面只有 `<p class="blankTips">已过时效，不能操作!</p>`。
    // 必须先于 form 查找识别，否则会被误报成「页面没有 form / 改版」。
    if let Some(tip) = blocked_tip(html) {
        return Err(AppError::Api(format!(
            "作业页无法作答（页面提示：{tip}），请刷新作业列表后重试"
        )));
    }

    let document = Html::parse_document(html);
    let form_sel = selector("form");
    // 「作业/考试」页里有两个 form：页头的搜索表单（#tpsubmit）和答题表单（#form1）。
    // 按「第几个」取会拿错，必须按内容取——答题表单一定有 answertype{qid} 隐藏域。
    let answer_type_sel = selector("input[name^=\"answertype\"]");
    let form = document
        .select(&form_sel)
        .find(|f| f.select(&answer_type_sel).next().is_some())
        .or_else(|| document.select(&form_sel).next())
        .ok_or_else(|| AppError::Api("作业页里没有 <form>，可能不是可作答页面".into()))?;

    let input_sel = selector("input[type=hidden]");
    let mut hidden = BTreeMap::new();
    for input in form.select(&input_sel) {
        let Some(name) = input.value().attr("name") else {
            continue;
        };
        // 答案字段由本地生成，不参与隐藏字段透传
        if is_answer_field(name) {
            continue;
        }
        hidden.insert(
            name.to_string(),
            input.value().attr("value").unwrap_or("").to_string(),
        );
    }

    let action = form.value().attr("action").map(|a| a.trim().to_string());

    // 两套模板的 DOM 完全不同：
    // - 章节测验/课后作业用 `.Py-mian1`
    // - 「作业/考试」伪活动用 `.TiMu`
    // 先按前者解析，一个题目块都没有再走后者，避免两套 selector 互相干扰。
    let mut questions = parse_py_questions(&document)?;
    if questions.is_empty() {
        questions = parse_timu_questions(&document)?;
    }

    Ok(ParsedWork {
        hidden,
        questions,
        form_action: action,
    })
}

/// 章节作业模板：`.Py-mian1` + `ul.answerList li`
fn parse_py_questions(document: &Html) -> Result<Vec<WorkQuestion>> {
    let block_sel = selector(".Py-mian1");
    let title_sel = selector(".Py-m1-title");
    let type_sel = selector("span.quesType");
    let wrap_sel = selector(".workTextWrap");
    let list_sel = selector("ul.answerList li");
    let em_sel = selector("em");
    let choose_opt_sel = selector(".choose-opt");
    let desc_sel = selector(".choose-desc");
    let p_sel = selector("p");
    let blank_sel = selector("ul.blankList2 textarea");
    let textarea_sel = selector("textarea[name^=\"answer\"]");
    let img_sel = selector("img");
    let attach_a_sel = selector("a[href]");
    let attach_span_sel = selector(".attachNew span, .attachUrl span, .attachZT span");
    let attach_iframe_sel = selector("iframe[module]");

    let mut questions = Vec::new();
    for (zero_index, block) in document.select(&block_sel).enumerate() {
        let qid = block.value().attr("data").unwrap_or("").trim().to_string();
        if qid.is_empty() {
            return Err(AppError::Api(format!(
                "第 {} 个题目块缺少 data(qid) 属性",
                zero_index + 1
            )));
        }
        let title = block
            .select(&title_sel)
            .next()
            .ok_or_else(|| AppError::Api(format!("题目 {qid} 缺少 .Py-m1-title")))?;

        let label_raw = title
            .select(&type_sel)
            .next()
            .map(node_text)
            .unwrap_or_default();
        let label = label_raw
            .trim()
            .trim_matches(|c| c == '[' || c == ']' || c == '【' || c == '】')
            .to_string();
        let (kind, type_code) = kind_of(&label);

        let mut options = Vec::new();
        for li in block.select(&list_sel) {
            let opt_label = li
                .select(&em_sel)
                .next()
                .or_else(|| li.select(&choose_opt_sel).next())
                .map(|el| el.text().collect::<String>().trim().to_string())
                .unwrap_or_default();
            let text = option_text(&li, &desc_sel, &p_sel);
            let value = li
                .value()
                .attr("val-param")
                .unwrap_or("")
                .trim()
                .to_string();
            options.push(WorkOption {
                label: opt_label,
                text,
                value,
                images: collect_images(&li, &img_sel),
            });
        }

        let blanks = if kind == "blank" {
            let count = block.select(&blank_sel).count();
            if count > 0 {
                count
            } else {
                block.select(&textarea_sel).count()
            }
        } else {
            0
        };

        let stem = stem_text(&title, &wrap_sel, &label);
        let attachments = collect_attachments(
            &block,
            &attach_a_sel,
            &attach_span_sel,
            &attach_iframe_sel,
            &qid,
            false,
        );
        questions.push(WorkQuestion {
            qid,
            index: zero_index,
            kind: kind.to_string(),
            type_code,
            label: if label.is_empty() {
                "未知题型".to_string()
            } else {
                label
            },
            stem,
            options,
            blanks,
            images: collect_images(&title, &img_sel),
            attachments,
            course: None,
        });
    }

    Ok(questions)
}

/// 「作业/考试」模板：`.TiMu` 题目块 + `textarea[name=answer{qid}]`
///
/// 与章节模板的差别：
/// - qid 在 `.TiMu` 的 `data` 属性上；
/// - 题型不在可见标签里，而在隐藏域 `answertype{qid}`，值是平台题型码；
/// - 题干在 `.Zy_TItle .fontLabel`；
/// - 答案直接写进 `textarea[name=answer{qid}]`。
///
/// 目前支持简答类，以及 `.Zy_ulTop li` 结构的客观题；填空题按输入框数量放行。
/// 输入口不再按题型白名单拒绝，能不能答由智能体能力决定。
fn parse_timu_questions(document: &Html) -> Result<Vec<WorkQuestion>> {
    let block_sel = selector(".TiMu");
    let title_sel = selector(".Zy_TItle");
    let label_sel = selector(".fontLabel");
    let textarea_sel = selector("textarea");
    let option_sel = selector(".Zy_ulTop li");
    let num_sel = selector(".num_option");
    let a_sel = selector("a");
    let img_sel = selector("img");
    let attach_a_sel = selector("a[href]");
    let attach_span_sel = selector(".attachNew span, .attachUrl span, .attachZT span");
    let attach_iframe_sel = selector("iframe[module]");

    let mut questions = Vec::new();
    for (zero_index, block) in document.select(&block_sel).enumerate() {
        let qid = block.value().attr("data").unwrap_or("").trim().to_string();
        // 这套模板的页头也有 .TiMu 样式的容器，没有 data 的直接跳过
        if qid.is_empty() {
            continue;
        }

        let type_sel = selector(&format!("input[name=\"answertype{qid}\"]"));
        let type_code = block
            .select(&type_sel)
            .next()
            .or_else(|| document.select(&type_sel).next())
            .and_then(|input| input.value().attr("value"))
            .and_then(|value| value.trim().parse::<i32>().ok())
            .ok_or_else(|| {
                AppError::Api(format!(
                    "题目 {qid} 缺少 answertype 隐藏域，无法判定题型（模板可能改版）"
                ))
            })?;
        let (kind, label) = timu_kind(type_code);

        // 输入口只负责把题目原样交给智能体：能解析出选项/空数就放行，
        // 不再按题型白名单拒绝。真正能不能答由智能体的能力决定。
        let mut options = Vec::new();
        let mut blanks = 0;
        match kind {
            "single" | "multiple" | "judge" => {
                for li in block.select(&option_sel) {
                    let key = li
                        .select(&num_sel)
                        .next()
                        .map(|el| {
                            el.value()
                                .attr("data")
                                .map(str::to_string)
                                .unwrap_or_else(|| node_text(el).trim().to_string())
                        })
                        .filter(|k| !k.is_empty())
                        .unwrap_or_else(|| {
                            let index = options.len();
                            ((b'A' + index as u8) as char).to_string()
                        });
                    let raw = li
                        .select(&a_sel)
                        .next()
                        .map(node_text)
                        .unwrap_or_else(|| node_text(li));
                    let text = strip_option_prefix(&clean_text(&raw), &key);
                    let value = li
                        .value()
                        .attr("val-param")
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| key.clone());
                    options.push(WorkOption {
                        label: key,
                        text,
                        value,
                        images: collect_images(&li, &img_sel),
                    });
                }
                if options.is_empty() {
                    return Err(AppError::Api(format!(
                        "题目 {qid} 是「{label}」，但没有解析到 .Zy_ulTop 选项"
                    )));
                }
            }
            "blank" => {
                let blank_sel = selector(&format!("input[type=text][name^=\"answer{qid}\"]"));
                let typed = block.select(&blank_sel).count();
                blanks = if typed > 0 {
                    typed
                } else {
                    block.select(&textarea_sel).count()
                };
                if blanks == 0 {
                    return Err(AppError::Api(format!(
                        "题目 {qid} 是填空题，但没有解析到填空输入框"
                    )));
                }
            }
            "short" | "term" | "essay" => {
                if block.select(&textarea_sel).next().is_none() {
                    return Err(AppError::Api(format!(
                        "题目 {qid}（{label}）题块里没有 textarea，这套模板尚未适配，请提供该题的页面样本"
                    )));
                }
            }
            other => {
                return Err(AppError::Api(format!(
                    "题目 {qid} 的题型 {other} 不在智能体当前能力内"
                )));
            }
        }

        let title = block.select(&title_sel).next();
        let stem = match &title {
            Some(el) => {
                let text = el
                    .select(&label_sel)
                    .next()
                    .map(node_text)
                    .unwrap_or_else(|| node_text(*el));
                let text = clean_text(&strip_leading_number(&text));
                // 题号在 <i class="fl"> 里，可能被并进文本，单独再剥一次
                let text = text
                    .trim_start_matches(|c: char| c.is_ascii_digit())
                    .trim_start();
                text.trim_start_matches(&['.', '、', '．'][..])
                    .trim()
                    .to_string()
            }
            None => String::new(),
        };
        if stem.is_empty() {
            return Err(AppError::Api(format!(
                "题目 {qid} 没解析到题干（.Zy_TItle/.fontLabel 结构可能变化）"
            )));
        }

        let attachments = collect_attachments(
            &block,
            &attach_a_sel,
            &attach_span_sel,
            &attach_iframe_sel,
            &qid,
            false,
        );
        questions.push(WorkQuestion {
            qid,
            index: zero_index,
            kind: kind.to_string(),
            type_code,
            label: label.to_string(),
            stem,
            options,
            blanks,
            images: title
                .as_ref()
                .map(|el| collect_images(el, &img_sel))
                .unwrap_or_default(),
            attachments,
            course: None,
        });
    }

    Ok(questions)
}

/// 平台题型码 → 内部 kind 与中文标签
///
/// 与章节模板 `kind_of` 的编码保持一致（简答=4、名词解释=5、论述=6），
/// 这样 `answertype{qid}` 在提交时可以原样写回。
fn timu_kind(code: i32) -> (&'static str, &'static str) {
    match code {
        0 => ("single", "单选题"),
        1 => ("multiple", "多选题"),
        2 => ("blank", "填空题"),
        3 => ("judge", "判断题"),
        4 => ("short", "简答题"),
        5 => ("term", "名词解释"),
        6 => ("essay", "论述题"),
        11 => ("matching", "连线题"),
        _ => ("other", "未知题型"),
    }
}

/// 把一道题渲染成给模型的纯文本（不含答案）
///
/// 「题型 + 题干」压成一行：每次请求都按题计费，冗余的标签词纯属浪费 token。
pub fn question_prompt(question: &WorkQuestion) -> String {
    let stem = if question.stem.trim().is_empty() {
        "（题干见图片）"
    } else {
        question.stem.trim()
    };
    let (_, kind_name) = timu_kind(question.type_code);
    // 学习通题库的 label 本身就是「单选题」这类题型名，网页入口传的是「1.」这样的序号。
    // 前者直接用，后者补上题型名——模型必须知道这是单选、多选还是判断。
    let head = if question.label.chars().any(|c| c.is_alphabetic()) {
        question.label.clone()
    } else {
        format!("{kind_name}{}", question.label)
    };
    let mut parts = Vec::new();
    // 场景事实（课程/章节）：来源给的中性事实，做题端、审题、指挥官共用
    if let Some(course) = question.course.as_deref().filter(|c| !c.trim().is_empty()) {
        parts.push(course.trim().to_string());
    }
    parts.push(format!("【{head}】{stem}"));
    // 题型必须明写：页面来的题目没有「以下哪项」这种提示，模型看不出单选还是多选，
    // 多选只给一个字母是最常见的错答方式。
    if question.kind == "multiple" {
        parts.push("本题为多选题，正确答案可能有多个。".to_string());
    }
    if !question.options.is_empty() {
        parts.push("选项：".to_string());
        for opt in &question.options {
            let text = if opt.text.trim().is_empty() {
                "（该选项内容见下方图片）"
            } else {
                opt.text.trim()
            };
            parts.push(format!("{}. {text}", opt.label));
        }
    }
    if question.kind == "blank" {
        parts.push(format!("填空数量：{}", question.blanks));
    }
    parts.join("\n")
}

/// 输出契约：四题型信封格式 + few-shot
///
/// 只在这里维护一份。系统提示（`deepseek.rs` 的 `SYSTEM_PROMPT`）与题库提示词
/// （`cmd_rencaiya.rs` 的 `cert_prompt`）各抄一遍的话，改一处漏一处就会出现
/// 「一个入口教 `<answer>`、另一个入口还在教逗号分隔」的分裂，模型于是在同一次
/// 运行里换着格式说话。两份提示词都引用本常量。
///
/// 与解析层的关系：信封只是让模型把交付边界划出来，解析层绝不因为信封存在就
/// 无条件信任——见 [`normalize_answer`] 的判定链，信封内不合法一样落 Ambiguous。
pub(crate) const ANSWER_ENVELOPE_RULES: &str = r#"【输出格式（必须遵守）】
最终答案写在 <answer></answer> 里；标签外可以逐项判断（每个选项一行，写「A: 是/否 —— 理由」），不复述题目原文。
单选/判断题先看清问的是「正确的是」还是「不正确的是」，否定问法要反着选。
单选、判断：<answer>A</answer>              （标签内只放一个字母）
多选：      <answer>ABD</answer>             （连续大写字母；不要逗号、空格、中文、「和」）
填空：      <answer>甲|乙|丙</answer>        （竖线分隔，顺序对应空，不要编号）
简答、名词解释、论述、编程：不加标签，直接输出正文。

示例一（单选）
题干：【单选题】下列哪项属于线性结构？ A. 树 B. 图 C. 栈 D. 队列
输出：树和图是非线性结构，栈是后进先出的线性表。<answer>C</answer>

示例二（多选）
题干：【多选题】下列属于对称加密算法的有？ A. AES B. DES C. RSA D. SM4
输出：RSA 是非对称加密。<answer>ABD</answer>

示例三（填空）
题干：【填空题】青签的产地是____，常见材质是____。
输出：<answer>云南|竹片</answer>
"#;

/// 归一化结论：要么确定、要么留痕
///
/// 旧实现用 `Result<String>` 把「判不出来」和「模型失败」压成同一类错误，
/// 上层只能当成失败去重答。同一道题重答几乎必然重现同样的歧义，既烧 token，
/// 又把第一次的误判（取第一个字母）当成功写进页面——「要么确定、要么留痕」
/// 就是要把这两件事分开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Normalized {
    /// 可以直接写回的提交值
    Certain(String),
    /// 判不出来：不写回，把原因与模型原文一起留给人工
    Ambiguous { reason: String, raw: String },
}

impl Normalized {
    pub(crate) fn certain(value: impl Into<String>) -> Self {
        Self::Certain(value.into())
    }

    pub(crate) fn ambiguous(reason: impl Into<String>, raw: impl Into<String>) -> Self {
        Self::Ambiguous {
            reason: reason.into(),
            raw: raw.into(),
        }
    }
}

/// 识别当前位置的 `<answer>` / `</answer>` 标签：返回 (是否闭合标签, 标签字节长)
///
/// 只认标签名精确匹配，`<answered>` 之类不是信封；开标签允许带属性
/// （个别模型会写 `<answer type="single">`），开/闭标签都允许标签名后跟空白。
fn answer_tag_at(rest_lower: &str) -> Option<(bool, usize)> {
    let (closed, after) = if let Some(tail) = rest_lower.strip_prefix("</answer") {
        (true, tail)
    } else if let Some(tail) = rest_lower.strip_prefix("<answer") {
        (false, tail)
    } else {
        return None;
    };
    // 标签名之前的字节数（`<` + `/`? + "answer"）
    let head = rest_lower.len() - after.len();
    match after.chars().next() {
        Some('>') => Some((closed, head + 1)),
        Some(c) if c.is_whitespace() => after.find('>').map(|gt| (closed, head + gt + 1)),
        _ => None,
    }
}

/// 取信封里的正文：`<answer>…</answer>`
///
/// 取值规则（为什么是「最后一个闭合对」）：模型自查后重写答案时，最终答案一定
/// 出现在最后；取第一个等于把草稿交上去。
/// - 允许标签内有杂质（`<answer >`、`<ANSWER>`）：模型会写坏大小写与空格，很少写坏标签名；
/// - 重复开标签（`<answer><answer>C</answer>`）归到最内层，不会把内层标签当正文；
/// - 只对**标签**做结构判断，不猜内容——信封里是 `选C` 还是 `AB`，交给调用方严格校验；
/// - 没有闭合对但存在未闭合开标签时，返回它之后的尾巴：那是模型被长度上限截断时
///   唯一写下的东西，同样交给下游校验（不合格就是 Ambiguous），不在这里做「补全」猜测。
pub(crate) fn extract_envelope(text: &str) -> Option<&str> {
    // 只降 ASCII：汉字原样保留，因此这里的字节下标可以直接切原文
    let lower = text.to_ascii_lowercase();
    let mut cursor = 0;
    let mut last_open_end: Option<usize> = None;
    let mut last_pair: Option<(usize, usize)> = None;
    while let Some(rel) = lower[cursor..].find('<') {
        let at = cursor + rel;
        match answer_tag_at(&lower[at..]) {
            Some((closed, len)) => {
                if closed {
                    // 与最近一个尚未配对的开标签成对
                    if let Some(open_end) = last_open_end.take() {
                        last_pair = Some((open_end, at));
                    }
                } else {
                    last_open_end = Some(at + len);
                }
                cursor = at + len;
            }
            None => cursor = at + 1,
        }
    }
    match last_pair {
        Some((start, end)) => Some(&text[start..end]),
        None => last_open_end.map(|start| &text[start..]),
    }
}

/// 去掉信封外壳，只留能写回页面的正文
///
/// 有信封时只取信封里的正文：标签外那句「A 选项错误，正确答案是 C」属于推理，
/// 原样写进答题框就是交白卷。没有信封时退化为删掉零散的 `<answer>` 标签，
/// 其余字符一个不动（正文标点、换行都是答案的一部分）。
pub(crate) fn strip_envelope(text: &str) -> String {
    match extract_envelope(text) {
        Some(inner) => strip_answer_tags(inner).trim().to_string(),
        None => strip_answer_tags(text).trim().to_string(),
    }
}

/// 删掉零散的 `<answer>` / `</answer>` 标签，其它字符原样保留
fn strip_answer_tags(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find('<') {
        let at = cursor + rel;
        match answer_tag_at(&lower[at..]) {
            Some((_, len)) => {
                out.push_str(&text[cursor..at]);
                cursor = at + len;
            }
            None => {
                // 不是信封标签：把这一段（含这个 '<'）原样搬运
                let end = text[at..]
                    .chars()
                    .next()
                    .map_or(text.len(), |c| at + c.len_utf8());
                out.push_str(&text[cursor..end]);
                cursor = end;
            }
        }
    }
    out.push_str(&text[cursor..]);
    out
}

/// 「答案：C」「选 C」「answer: ABD」「正确答案为 C」这类明示标记
///
/// 标记与字母之间允许空白和连接词（是/为/：），因为模型更爱写「答案是 C」。
static ANSWER_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:正确答案|正确答案选项|答案|正确选项|选项|选|answer|option|choose)[\s:：=是为]*([A-N]{1,8})",
    )
    .expect("答案标记正则不合法")
});

/// 文本里孤立的选项字母（`A`、`A、`、`（B）`、`C)`、`选 A`）
///
/// 关掉 unicode 边界（`(?-u)`）：否则 `\b` 把汉字也当成词字符，
/// 「选A」这种紧贴中文的字母就取不到。
static LETTER_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?-u)\b[A-N]\b").expect("候选字母正则不合法"));

/// 填空题每段前面的「第 2 空：」「答案：」之类前缀
static BLANK_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:答案|填空|第\s*[0-9一二三四五六七八九十]+\s*空|answer)\s*[:：是为]*\s*")
        .expect("填空前缀正则不合法")
});

/// 选择题的字母判定结果（只判定，不做提交值映射）
enum Pick {
    /// 已按选项校验、已去重排序的字母组
    Letters(Vec<char>),
    /// 文本里找不到任何选项字母
    Nothing,
    /// 判不出来：多处标记互相矛盾 / 字母数不合法 / 出现了页面上没有的选项
    Conflict(String),
}

/// 自然语言处理器：把模型输出压成提交要求的精确格式
///
/// 判定链（单选 / 多选 / 判断同构）：
/// ```text
/// 清洗（think / 伪协议 / 围栏）→ 取 <answer> 信封正文（无信封则用全文）
///   ├─ 整串就是字母：单选 ^[A-N]$ 且该选项存在        → Certain
///   │                多选 ^[A-N]{2,}$ 且选项全部存在  → Certain
///   │                单选取到多个字母（`AB`）          → Ambiguous（绝不取第一个）
///   ├─ 「答案|选|answer + 字母」标记：多处标记互相矛盾 → Ambiguous
///   │                                唯一且长度合法   → Certain
///   └─ 候选字母汇聚：唯一 → Certain
///                    0 个 → Ambiguous（判断题先走语义兜底）
///                    多个 → 多选且全部合法 → Certain；其余 → Ambiguous
/// ```
///
/// 硬性规则：`Err` 只表示「没有任何可提交内容」（清洗后为空的主观题、编程题没给代码）；
/// 一切「判不准」都返回 [`Normalized::Ambiguous`]，由上层记进待人工列表，**不重答**。
pub(crate) fn normalize_answer(question: &WorkQuestion, raw: &str) -> Result<Normalized> {
    // 防御性清洗：客观题链路目前是 thinking=disabled，但中转可能把推理拼进
    // content，将来开思考也会真的漏 <think>，两者都会把推理原文写进答题框
    let cleaned = crate::agent::sanitize_model_text(raw);
    let text = cleaned.trim();
    if text.is_empty() {
        if matches!(
            question.kind.as_str(),
            "single" | "multiple" | "judge" | "blank"
        ) {
            // 清洗后什么都不剩（典型：未闭合的 <think>），留痕，不当模型失败重答
            return Ok(Normalized::ambiguous(
                format!(
                    "题目 {} 清洗后没有剩下任何答案文本（可能是未闭合的思考块或空回复）",
                    question.qid
                ),
                raw.trim(),
            ));
        }
        return Err(AppError::Api(format!(
            "模型对题目 {} 返回空答案",
            question.qid
        )));
    }

    match question.kind.as_str() {
        "single" => Ok(choice_answer(question, text, false)),
        "multiple" => Ok(choice_answer(question, text, true)),
        "judge" => Ok(normalize_judge(question, text)),
        "blank" => Ok(normalize_blank(question, text)),
        // 在线编程题：源码原样保留，只去掉模型爱加的 Markdown 代码围栏；
        // 去掉后为空说明它没给代码，不能往编辑器里写一段空文本
        "code" => {
            let code = strip_code_fence(text);
            if code.trim().is_empty() {
                return Err(AppError::Api(format!(
                    "编程题 {} 没有给出可用代码: {raw:?}",
                    question.qid
                )));
            }
            Ok(Normalized::certain(code))
        }
        // 简答 / 名词解释 / 论述 / 其它：正文原样保留
        _ => Ok(Normalized::certain(text.to_string())),
    }
}

/// 单选 / 多选：信封正文 → 判定链 → 提交值
fn choice_answer(question: &WorkQuestion, text: &str, multi: bool) -> Normalized {
    let body = envelope_body(text);
    match pick_letters(question, body, multi) {
        Pick::Letters(letters) => Normalized::certain(letters.into_iter().collect::<String>()),
        Pick::Nothing => Normalized::ambiguous(
            format!(
                "{} {} 的回答里找不到任何选项字母",
                if multi { "多选题" } else { "单选题" },
                question.qid
            ),
            text,
        ),
        Pick::Conflict(reason) => Normalized::ambiguous(reason, text),
    }
}

/// 信封里若有正文就用它，否则用清洗后的全文
///
/// 信封为空（`<answer></answer>`）时**不**回退到全文：模型明确写了「这里没答案」，
/// 拿标签外的推理去凑答案就是我们自己造的歧义。
fn envelope_body(text: &str) -> &str {
    match extract_envelope(text) {
        Some(inner) => inner.trim(),
        None => text,
    }
}

/// 判定链主体：整串字母 → 明示标记 → 候选字母汇聚
fn pick_letters(question: &WorkQuestion, body: &str, multi: bool) -> Pick {
    let labels = option_labels(question);
    // 1) 整串就是字母（`C` / `ABD` / `AB`）
    let run = letters_of(body);
    if !run.is_empty() && run.len() == body.chars().count() {
        // 数量校验全部交给 validate_letters：单选取到多个字母（旧实现就在这
        // 里用 `letters.first()` 静默取第一个）、多选只给一个字母，都在那里落 Ambiguous
        return validate_letters(question, unique_sorted(run), &labels, multi);
    }

    // 2) 明示标记：`答案：C` / `选 C` / `answer: ABD`
    let groups: Vec<Vec<char>> = ANSWER_MARKER
        .captures_iter(body)
        .filter_map(|caps| caps.get(1))
        .map(|mat| unique_sorted(letters_of(mat.as_str())))
        .filter(|letters| !letters.is_empty())
        .collect();
    if !groups.is_empty() {
        let first = groups[0].clone();
        if let Some(other) = groups.iter().find(|set| **set != first) {
            return Pick::Conflict(format!(
                "回答里多处答案标记互相矛盾：{} / {}",
                first.iter().collect::<String>(),
                other.iter().collect::<String>()
            ));
        }
        return validate_letters(question, first, &labels, multi);
    }

    // 3) 候选字母汇聚
    let mut candidates: Vec<char> = Vec::new();
    for mat in LETTER_TOKEN.find_iter(body) {
        if let Some(letter) = mat.as_str().chars().next() {
            if !candidates.contains(&letter) {
                candidates.push(letter);
            }
        }
    }
    match candidates.len() {
        0 => Pick::Nothing,
        1 => validate_letters(question, candidates, &labels, multi),
        _ if multi => validate_letters(question, unique_sorted(candidates), &labels, multi),
        _ => Pick::Conflict(format!(
            "单选题 {} 的回答里出现了多个候选字母 {}，无法确定",
            question.qid,
            candidates.iter().collect::<String>()
        )),
    }
}

/// 字母组是否可交付：数量符合题型、且都属于本题真实存在的选项
fn validate_letters(
    question: &WorkQuestion,
    letters: Vec<char>,
    labels: &[char],
    multi: bool,
) -> Pick {
    let letters_text: String = letters.iter().collect();
    if multi && letters.len() < 2 {
        return Pick::Conflict(format!(
            "多选题 {} 需要至少 2 个选项，模型只给出 {} 个（{letters_text}）",
            question.qid,
            letters.len()
        ));
    }
    if !multi && letters.len() != 1 {
        return Pick::Conflict(format!(
            "单选题 {} 返回了 {} 个选项字母（{letters_text}），无法确定取哪一个",
            question.qid,
            letters.len()
        ));
    }
    // 页面没解析出选项标签时无法校验，只能放行（本身已是「模型说的字母」）
    if let Some(missing) = letters.iter().find(|letter| !labels.contains(letter)) {
        return Pick::Conflict(format!(
            "题目 {} 的回答里出现了页面上不存在的选项 {missing}",
            question.qid
        ));
    }
    Pick::Letters(letters)
}

/// 本题真实存在的选项字母（页面标签 `A`…`N`）
fn option_labels(question: &WorkQuestion) -> Vec<char> {
    question
        .options
        .iter()
        .filter_map(|opt| {
            let mut chars = opt.label.trim().chars();
            let first = chars.next()?;
            let upper = first.to_ascii_uppercase();
            (chars.next().is_none() && ('A'..='N').contains(&upper)).then_some(upper)
        })
        .collect()
}

/// 文本里的选项字母（按出现顺序，含重复，交给调用方去重）
fn letters_of(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| c.to_ascii_uppercase())
        .filter(|c| ('A'..='N').contains(c))
        .collect()
}

/// 去重并按字母序排列：提交值要求 `ABD` 这种连续大写字母
fn unique_sorted(mut letters: Vec<char>) -> Vec<char> {
    letters.sort_unstable();
    letters.dedup();
    letters
}

/// 填空题：按 `|` 分段，段数必须与空数相等
///
/// 段数不符一律 Ambiguous（不重答）：模型少给一段时，重答大概率还是少给一段，
/// 而按顺序硬塞又会把答案错位填进别的空。
fn normalize_blank(question: &WorkQuestion, text: &str) -> Normalized {
    let body = envelope_body(text);
    let parts: Vec<String> = body
        .split(['|', '｜', '\n'])
        .map(|part| strip_blank_prefix(part).to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Normalized::ambiguous(format!("填空题 {} 没有给出任何内容", question.qid), text);
    }
    if parts.len() != question.blanks {
        return Normalized::ambiguous(
            format!(
                "填空题 {} 需要 {} 空，模型给出 {} 段",
                question.qid,
                question.blanks,
                parts.len()
            ),
            text,
        );
    }
    Normalized::certain(parts.join("\n"))
}

/// 剥掉填空每段前面的「第 2 空：」「答案：」与序号，返回段内正文
///
/// `normalize_blank`（判段数、生成提交值）与 `candidate_hint`（复核候选）必须
/// 走**同一个**剥离函数：候选若带着「第1空：」这种脏前缀去复核，
/// `resolve_recheck` 的 `changed` 比较基准就脏了，会把「其实没改」误记成一次改判。
fn strip_blank_prefix(seg: &str) -> &str {
    let seg = seg.trim();
    // BLANK_PREFIX 带 `^` 锚且未开 multiline，命中即从 0 开始
    let head = match BLANK_PREFIX.find(seg) {
        Some(mat) if mat.start() == 0 => &seg[mat.end()..],
        _ => seg,
    };
    // 前缀后面还可能挂着序号（`第1空1、甲`），一并剥掉
    strip_leading_number(head.trim())
}

/// 主观类候选最多带多少字给复核当上下文
const HINT_CHARS: usize = 40;

/// 从初答原文里提「复核用的候选」，只提候选、不判对错
///
/// 复核（recheck）要的是「模型本来想说什么」，不是「判定链最终认什么」：
/// 单选题即使出现多个字母也要把候选交出去——这正是复核要消的歧义。
/// 返回 `None` 表示原文里连候选都提不出来（纯中文乱答、空串），此时不必复核。
///
/// 与 [`normalize_answer`] 的分工：那边回答「能不能提交」，这边回答「模型想说
/// 什么」。所以这里**不做**数量校验、不做选项存在性校验、不做对错判定——一旦
/// 在这里复刻判定链，复核就退化成「把同一套判断再跑一遍」，歧义会原样重现。
///
/// 例：`single` 收到 `AB` 时这里返回 `"AB"`（`normalize_answer` 同时判它是
/// Ambiguous）——两个结论都对，前者是复核的入口，后者是能不能写回页面。
pub(crate) fn candidate_hint(question: &WorkQuestion, raw: &str) -> Option<String> {
    // 与判定链同一道清洗：中转把推理拼进 content 时，候选不能从推理里提
    let cleaned = crate::agent::sanitize_model_text(raw);
    let text = cleaned.trim();
    // 信封里有正文就以信封为准；空信封（`<answer></answer>`）不算候选，
    // 但复核不是提交，仍允许退到全文找线索
    let inner = envelope_body(text);
    let body = if inner.is_empty() { text } else { inner };

    match question.kind.as_str() {
        // 选择题：整串字母 → 明示标记 → 候选字母汇聚，全部候选都交出去
        "single" | "multiple" => hint_letters(body),
        // 判断题：字母就交字母（页面按该选项的 val-param 提交），语义就交对/错
        "judge" => hint_letters(body).or_else(|| {
            judge_verdict(body).map(|verdict| if verdict { "对" } else { "错" }.to_string())
        }),
        // 填空：段数不裁剪——段数对不对是复核之后 normalize_answer 的事
        "blank" => hint_blank(body),
        // 编程 / 简答 / 论述：复核对它们没有意义，但别 panic，给一小段原文当上下文
        _ => (!body.is_empty()).then(|| body.chars().take(HINT_CHARS).collect()),
    }
}

/// 该不该为这道题的歧义再复核一次（纯判定，便于单测）
///
/// 三个条件缺一不查：
/// - `already`：一次作答只复核一次，别让复核自己套娃；
/// - 主观题没有「判不出来」这回事，复核对它没有意义；
/// - `hint` 是复核的入口：原文里连候选都提不出来（空串、纯中文乱答）时，
///   复核只能瞎猜，比不复核更糟。
pub(crate) fn should_recheck(kind: &str, hint: Option<&str>, already: bool) -> bool {
    !already
        && !crate::agent::QuestionKind::from_kind_str(kind).is_subjective()
        && matches!(hint.map(str::trim), Some(h) if !h.is_empty())
}

/// 复核后仍然判不出来的原因文案（纯函数，便于把措辞钉在测试里）
///
/// 「歧义」两个字是契约：前端 `needsReview()` 按 `/歧义|待人工|ambiguous/i`
/// 认待人工，前缀丢了字就退化成「普通跳过」。
pub(crate) fn recheck_reason(detail: &str) -> String {
    format!("复核后仍歧义（{detail}）")
}

/// 把模型原文压成一行并截断：留痕只需要「它到底说了什么」的前几十个字
///
/// 歧义原因里带原文是给人看的，换行会把表格状的留痕撑乱，超长的
/// 思考残留也没有信息量。
pub(crate) fn brief_chars(text: &str, max: usize) -> String {
    let one_line = text.replace(['\n', '\r'], " ");
    let trimmed = one_line.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max).collect();
    format!("{head}…")
}

#[cfg(test)]
mod recheck_tests {
    use super::*;

    #[test]
    fn brief_chars_flattens_and_truncates() {
        assert_eq!(brief_chars("a\nb\rc", 80), "a b c");
        assert_eq!(brief_chars("一二三四五", 3), "一二三…");
    }
}

/// 复核候选（选择题 / 判断题）：原文字母的完整候选集
///
/// 与 [`pick_letters`] 共用同一套正则与字母表，但**只汇聚、不判定**：
/// 取到 `AB` 就返回 `"AB"`，不像判定链那样因为「单选题只能有一个」而落 Ambiguous。
fn hint_letters(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // 1) 整串就是字母（`C` / `AB` / `ABD`）
    let run = letters_of(text);
    if !run.is_empty() && run.len() == text.chars().count() {
        return Some(unique_sorted(run).into_iter().collect());
    }
    // 2) 明示标记：多处标记取并集（谁对谁错正是复核要判的）
    let mut marked: Vec<char> = Vec::new();
    for caps in ANSWER_MARKER.captures_iter(text) {
        if let Some(mat) = caps.get(1) {
            marked.extend(letters_of(mat.as_str()));
        }
    }
    if !marked.is_empty() {
        return Some(unique_sorted(marked).into_iter().collect());
    }
    // 3) 普通候选字母汇聚（`A`)`、`（B）`、紧贴中文的 `选A`）
    let mut candidates: Vec<char> = Vec::new();
    for mat in LETTER_TOKEN.find_iter(text) {
        if let Some(letter) = mat.as_str().chars().next() {
            if !candidates.contains(&letter) {
                candidates.push(letter);
            }
        }
    }
    (!candidates.is_empty()).then(|| unique_sorted(candidates).into_iter().collect())
}

/// 复核候选（填空题）：原样分段，段数一律不裁剪
///
/// 与 `normalize_blank` 共用 [`strip_blank_prefix`] 剥前缀，但**不校验段数**：
/// 少一段、多一段都照给，段数对不对是复核之后 `normalize_answer` 的事。
fn hint_blank(text: &str) -> Option<String> {
    let parts: Vec<&str> = text
        .split(['|', '｜', '\n'])
        .map(strip_blank_prefix)
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("|"))
}

/// 去掉整体包住源码的 Markdown 围栏（```c ... ```）
///
/// 在线编程题的答案会被原样贴进页面编辑器，围栏留一行就编译不过。
/// 只处理「整段被围栏包住」的情况；正文里零散的 ``` 不动。
fn strip_code_fence(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_string();
    }
    let mut lines: Vec<&str> = trimmed.lines().collect();
    lines.remove(0);
    if lines.last().is_some_and(|line| line.trim() == "```") {
        lines.pop();
    }
    lines.join("\n").trim_end().to_string()
}

/// 判断题规范化
///
/// 页面上的判断题是 `A. 对 (val-param="true") / B. 错 (val-param="false")`，
/// 提交字段填的是 **val-param**，不是「对/错」这两个汉字。所以这里必须把模型的
/// 自然语言判定映射回该题选项自己的提交值，不能写死 true/false：
/// 不同课程/题型下 val-param 可能是 A/B，写死就会交出一个服务端不认的值。
fn normalize_judge(question: &WorkQuestion, text: &str) -> Normalized {
    let body = envelope_body(text);
    // 1) 字母路径优先：提示词要求判断题也回字母，落到选项后按该选项自己的
    //    val-param 提交（可能是 true/false，也可能就是 A/B，取决于页面）
    if let Pick::Letters(letters) = pick_letters(question, body, false) {
        if let Some(opt) = option_by_label(question, letters[0]) {
            return Normalized::certain(judge_submit_value(opt));
        }
    }
    // 2) 语义兜底：`对` / `错` / `√` / `false` / 单个 T/F
    //    （`true` / `false` 整串不是候选字母，`pick_letters` 会走到 Nothing，
    //     所以没跟上一步的字母误判冲突）
    let Some(verdict) = judge_verdict(body) else {
        return Normalized::ambiguous(
            format!("判断题 {} 无法从回答里判定正误", question.qid),
            text,
        );
    };
    if let Some(opt) = question
        .options
        .iter()
        .find(|opt| option_is_verdict(opt, verdict))
    {
        return Normalized::certain(judge_submit_value(opt));
    }
    // 3) 页面确实没下发选项：退回学习通标准值（历史行为，部分判断题只有题干）
    if question.options.is_empty() {
        return Normalized::certain(if verdict { "true" } else { "false" });
    }
    // 有选项却匹配不上语义：选项文案和 val-param 都不像对/错，此时写哪个值都是我们自己猜的
    Normalized::ambiguous(
        format!(
            "判断题 {} 判定为「{}」，但页面上没有对应的对/错选项",
            question.qid,
            if verdict { "对" } else { "错" }
        ),
        text,
    )
}

/// 按选项字母找题目里真实存在的选项
fn option_by_label(question: &WorkQuestion, letter: char) -> Option<&WorkOption> {
    question
        .options
        .iter()
        .find(|opt| opt.label.trim().eq_ignore_ascii_case(&letter.to_string()))
}

/// 该选项的提交值：优先用页面的 val-param
///
/// 学习通判断题的 val-param 就是 true/false；页面没下发时不能退回选项字母
/// （ansertype=3 的题目提交 "A" 会被判错），而是按选项文案判断语义再回退标准值。
fn judge_submit_value(opt: &WorkOption) -> String {
    let value = opt.value.trim();
    if !value.is_empty() {
        return value.to_string();
    }
    match judge_verdict(&opt.text) {
        Some(true) => "true".to_string(),
        Some(false) => "false".to_string(),
        None => opt.label.trim().to_string(),
    }
}

/// 选项是否代表「对」或「错」这个判定
fn option_is_verdict(opt: &WorkOption, verdict: bool) -> bool {
    let value = opt.value.trim().to_ascii_lowercase();
    match value.as_str() {
        "true" | "1" => return verdict,
        "false" | "0" => return !verdict,
        _ => {}
    }
    let text = opt.text.trim();
    let positive = text.starts_with('对') || text.starts_with("正确") || text.starts_with('√');
    let negative = text.starts_with('错') || text.starts_with('×');
    if verdict { positive } else { negative }
}

/// 从自然语言里取判定：按「最早出现」而不是「先查对再查错」
///
/// 旧实现先 `contains("对")` 再 `contains("错")`，于是「不对」「因而是错误的」
/// 这类带否定的句子会被判成「对」。改成比较位置后，
/// 「不对」里的「不对」出现在索引 0、`对` 在索引 1，取 false。
fn judge_verdict(text: &str) -> Option<bool> {
    const TRUE_WORDS: [&str; 5] = ["正确", "对", "√", "true", "yes"];
    const FALSE_WORDS: [&str; 6] = ["错误", "不对", "错", "×", "false", "no"];

    let lowered = text.to_lowercase();
    let earliest =
        |words: &[&str]| -> Option<usize> { words.iter().filter_map(|w| lowered.find(w)).min() };
    match (earliest(&TRUE_WORDS), earliest(&FALSE_WORDS)) {
        (Some(t), Some(f)) => Some(t <= f),
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        // 只回了单个字母 T / F
        (None, None) => match lowered.trim() {
            "t" => Some(true),
            "f" => Some(false),
            _ => None,
        },
    }
}

/// 组装提交字段：answer{qid} / answertype{qid} / tiankongsize{qid}
pub fn answer_fields(
    parsed: &ParsedWork,
    answers: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    for q in &parsed.questions {
        let value = answers.get(&q.qid).cloned().unwrap_or_default();
        if q.kind == "blank" {
            let parts: Vec<&str> = value.split('\n').collect();
            for (i, part) in parts.iter().enumerate() {
                fields.push((format!("answer{}{}", q.qid, i + 1), (*part).to_string()));
            }
            fields.push((format!("tiankongsize{}", q.qid), parts.len().to_string()));
        } else {
            // 网页端只有多选题多带一个 answercheck{qid}（值等于答案），
            // 单选题与判断题没有这个字段，抓包对照过
            if q.kind == "multiple" {
                fields.push((format!("answercheck{}", q.qid), value.clone()));
            }
            fields.push((format!("answer{}", q.qid), value));
        }
        fields.push((format!("answertype{}", q.qid), q.type_code.to_string()));
    }
    fields
}

/// 提交时的题目顺序串（与原站一致，带尾逗号）
pub fn answerwqbid(parsed: &ParsedWork) -> String {
    let mut out = String::new();
    for q in &parsed.questions {
        out.push_str(&q.qid);
        out.push(',');
    }
    out
}

/// 交卷：按网页端 `addStudentWorkNewWeb` 的 urlencoded 表单提交
///
/// 与 `addStudentWorkNew` 的区别不是参数，而是**接口本身**：
/// 前者是「暂时保存」，后者才是正式提交。抓包对照过：只点提交时浏览器
/// 只会打一条 `addStudentWorkNewWeb`，不会先调暂存。
///
/// `pos` 与 `value` 由页面脚本 `enc_js_work.js` 生成。该脚本带三层反调试，
/// 无法在无浏览器的环境稳定执行，因此这里走它自己的容错分支：
/// 脚本里 `getEnc` 抛异常时 `pos` 为空，`value` 回退成 `(-2|-2)`。
pub async fn submit_work(
    client: &ChaoxingClient,
    parsed: &ParsedWork,
    answers: &BTreeMap<String, String>,
    user_id: &str,
    page: &WorkPage,
) -> Result<String> {
    let hidden = &parsed.hidden;
    let get = |key: &str| hidden.get(key).cloned().unwrap_or_default();

    let mut fields: Vec<(String, String)> = vec![
        ("pyFlag".into(), String::new()),
        ("courseId".into(), get("courseId")),
        ("classId".into(), get("classId")),
        ("api".into(), get("api")),
        ("workAnswerId".into(), get("workAnswerId")),
        ("answerId".into(), get("answerId")),
        ("totalQuestionNum".into(), get("totalQuestionNum")),
        ("fullScore".into(), get("fullScore")),
        ("knowledgeid".into(), get("knowledgeid")),
        ("oldSchoolId".into(), get("oldSchoolId")),
        ("oldWorkId".into(), get("oldWorkId")),
        ("jobid".into(), get("jobid")),
        ("workRelationId".into(), get("workRelationId")),
        ("enc".into(), String::new()),
        ("enc_work".into(), get("enc_work")),
        // userId 来自卡片 defaults.userid，不能用会话 UID
        ("userId".into(), user_id.to_string()),
        ("cpi".into(), get("cpi")),
        ("workTimesEnc".into(), String::new()),
        ("randomOptions".into(), "false".into()),
        ("isAccessibleCustomFid".into(), "0".into()),
    ];
    fields.extend(answer_fields(parsed, answers));
    fields.push(("answerwqbid".into(), answerwqbid(parsed)));

    // 提交域名不能写死：不同学校/课程会落在 mooc1 / mooc1-1 / mooc1-2 等不同节点，
    // 用作业页重定向后的实际地址取站点根
    let origin = origin_of(&page.final_url);
    if origin.is_empty() {
        return Err(AppError::Api(format!(
            "作业页地址无法解析出站点根：{}",
            page.final_url
        )));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| AppError::Api(format!("系统时间异常: {e}")))?;
    let _edt = now.as_micros();
    let rd = format!("0.{}", now.subsec_nanos());

    let url = format!(
        "{origin}/mooc-ans/work/addStudentWorkNewWeb?_classId={class_id}&courseid={course_id}&token={token}&totalQuestionNum={total}&workid={wid}&cpi={cpi}&jobid={jobid}&knowledgeid={knowledge}&testmooc2=0&wMicroNodeId=0&ua=pc&formType=post&saveStatus=1&pos=&rd={rd}&value=(-2|-2)&wid={wid}&_edt={_edt}&version=1",
        class_id = get("classId"),
        course_id = get("courseId"),
        token = get("enc_work"),
        total = get("totalQuestionNum"),
        wid = get("workRelationId"),
        cpi = get("cpi"),
        jobid = get("jobid"),
        knowledge = get("knowledgeid"),
    );
    // 手机上抓不到 App 的 HTTPS（reqwest 用 rustls 内置根证书），
    // 把提交地址与回执前 300 字落进诊断日志，是唯一能看到服务端响应的途径。
    // diag 层会抹掉 token= 之类的凭证参数，这里不用再脱敏。
    crate::diag::log("answer", &format!("交卷提交: {url}"));
    let body = client.post_form_web(&url, &fields, &page.final_url).await?;
    let preview: String = body.chars().take(300).collect();
    crate::diag::log("answer", &format!("交卷回执: {preview}"));
    if body.contains("请输入验证码") {
        return Err(AppError::Captcha(url));
    }
    Ok(body)
}

/// 按表单原样回放提交（「作业/考试」模板）
///
/// 与 `submit_work` 的区别：那个针对章节模板，靠固定字段集 + 自己拼 URL；
/// 这里是**浏览器的行为**——页面里所有 hidden 原样带回，再覆盖答案字段。
/// 表单 action 的 query 里带 `token` / `totalQuestionNum`，自己拼一定漏参数。
pub async fn submit_work_form(
    client: &ChaoxingClient,
    parsed: &ParsedWork,
    answers: &BTreeMap<String, String>,
    page: &WorkPage,
) -> Result<String> {
    let action = parsed
        .form_action
        .as_deref()
        .filter(|action| !action.is_empty())
        .ok_or_else(|| AppError::Api("作业页的答题表单缺少 action，无法提交".into()))?;
    // action 是相对地址（如 `addStudentWorkNewWeb?...`），解析规则与浏览器一致：
    // 以 `/` 开头就挂站点根，否则以作业页所在目录为基准
    let url = if let Some(rest) = action.strip_prefix('/') {
        format!("{}/{}", origin_of(&page.final_url), rest)
    } else {
        let base = page
            .final_url
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .ok_or_else(|| {
                AppError::Api(format!("作业页地址异常，解析不出目录: {}", page.final_url))
            })?;
        format!("{base}/{action}")
    };

    let mut fields = parsed.hidden.clone();
    // 旧答案/旧附件字段一律不原样回放，避免多次作答混在一起
    for key in [
        "editorValue",
        "answerEditor",
        "workExamUploadUrl",
        "workExamUploadCrcUrl",
    ] {
        fields.remove(key);
    }
    for (key, value) in answer_fields(parsed, answers) {
        fields.insert(key, value);
    }
    fields.insert("answerwqbid".to_string(), answerwqbid(parsed));
    let pairs: Vec<(String, String)> = fields.into_iter().collect();

    crate::diag::log(
        "answer",
        &format!("表单回放提交: {url}（{} 个字段）", pairs.len()),
    );
    // 页面是 APP 内嵌页，提交沿用 APP UA，不切网页通道
    let body = client.post_form_app(&url, &pairs, &page.final_url).await?;
    let preview: String = body.chars().take(300).collect();
    crate::diag::log("answer", &format!("表单回放回执: {preview}"));
    if body.contains("请输入验证码") {
        return Err(AppError::Captcha(url));
    }
    Ok(body)
}

/// 自动扫描某门课的「作业」列表
///
/// 走 APP 内嵌页 `mooc1-api.chaoxing.com/work/task-list`（就是 APP 里点「作业」
/// 打开的那一页）：只认 courseId/classId/cpi 三个课程自身字段，所以切课程天然可用，
/// 也不需要 enc——那是网页版 `getAllWork` 才要的东西。
///
/// 全程在原生通道（APP UA）上，不碰网页域，避免行为风控。
pub async fn scan_works_for_course(
    client: &ChaoxingClient,
    course: &Course,
    dump_dir: &std::path::Path,
) -> Result<Vec<WorkCard>> {
    let mut cards = Vec::new();
    let mut page = 1usize;
    loop {
        let url = format!(
            "https://mooc1-api.chaoxing.com/work/task-list?courseId={}&classId={}&cpi={}&pageNum={page}",
            course.course_id, course.class_id, course.cpi
        );
        let (html, final_url) = client.get_text_with_url(&url).await?;
        if final_url.contains("passport") {
            return Err(AppError::Api(format!(
                "APP 作业列表被重定向到登录页（{final_url}）：需要重新登录"
            )));
        }
        if page == 1 {
            // 落一份原文：结构一次对不上时直接看文件，不用反复猜。调试旁路写不进去
            // 只留痕，绝不让它把整次扫描打断。
            let file = dump_dir.join("task-list.html");
            if let Err(e) = std::fs::write(&file, &html) {
                crate::diag::log(
                    "work",
                    &format!("写作业列表原文失败（{}）：{e}", file.display()),
                );
            }
        }

        let document = Html::parse_document(&html);
        let total = total_pages(&document);
        let Some(found) = parse_work_list(&document) else {
            return Err(AppError::Api(format!(
                "APP 作业列表页结构未适配（{} 字节，第 {page} 页）：既没有 ul.nav 卡片容器，\
                 也没有 p.empty 空列表提示，原文已存到 {}",
                html.len(),
                dump_dir.join("task-list.html").display()
            )));
        };
        let empty = found.is_empty();
        cards.extend(found);
        // 空列表说明这门课确实没有作业，是可接受的正常结果
        if empty || page >= total {
            break;
        }
        page += 1;
    }
    Ok(cards)
}

/// 列表页总页数（`input#totalPage`，缺省 1 页）
fn total_pages(document: &Html) -> usize {
    let sel = selector("input#totalPage");
    document
        .select(&sel)
        .next()
        .and_then(|input| input.value().attr("value"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|total| *total > 0)
        .unwrap_or(1)
}

/// 打开「作业/考试」的答题页（卡片直链是两跳）
///
/// 卡片里的 `data` 是 `android/mtaskmsgspecial`，它落的是一个**封面页**：
/// 只显示开始/截止时间、题量和一个「继续答题」按钮，没有任何 `<form>`。
/// 真正的答题页地址写在这个页面的 `jump()` 里：
///
/// ```js
/// _CP_ = "/mooc-ans";
/// function jump(){
///   var url = location.origin + _CP_ + '/work/phone/doHomeWork?courseId=…&workId=…
///              &workAnswerId=…&…&enc=fa747674650d606698211001a2a4a265';
/// }
/// ```
///
/// `enc` 是服务端自己拼在里面的，不用推导。所以这里先取第一跳，
/// 只有页面里没有 `<form>` 时才认为是封面页并跟着跳第二次。
pub async fn open_answer_page(
    client: &ChaoxingClient,
    url: &str,
    dump_dir: &std::path::Path,
) -> Result<(String, String)> {
    let (html, cover_url) = client.get_text_with_url(url).await?;
    if cover_url.contains("passport") {
        return Ok((html, cover_url));
    }
    if !html.contains("<form") {
        // 封面页决定「继续答题 / 重做」走哪个跳转，出问题时它是唯一的一手证据
        let cover = dump_dir.join("work-cover.html");
        if let Err(e) = std::fs::write(&cover, &html) {
            crate::diag::log("work", &format!("写封面页原文失败: {e}"));
        }
        if let Some(next) = start_url_from_cover_page(&html, &cover_url) {
            // 封面页有两种形态：能答题的按钮走 `jump()`，已交/已过时效的按钮走
            // `look()` → `selectWorkQuestionYiPiYue`。`jump()` 在这两种页面里都存在，
            // 不看按钮就跳，会把「已过时效」的页面当成答题页去解析。
            if !cover_allows_answer(&html) {
                let label = cover_button_label(&html).unwrap_or_else(|| "查看详情".to_string());
                return Err(AppError::Api(format!(
                    "作业封面页只提供「{label}」：这份作业已提交或已过截止时间，无法继续作答"
                )));
            }
            crate::diag::log("answer", &format!("作业封面页 → 答题页: {next}"));
            // 官方 APP 抓包：这一步是普通页面跳转，带 `X-Requested-With` + 封面页 Referer
            return client.get_page_app(&next, &cover_url).await;
        }
    }
    Ok((html, cover_url))
}

/// 封面页是否真的提供答题入口
///
/// 可作答的封面页按钮是 `<input value="继续答题" onclick="jump()">`；
/// 已交或已过时效的封面页按钮是 `<input value="查看详情" onclick="look(this)">`。
/// 后者虽然同样定义了 `jump()`，点它却不会进答题页，只能按 `onclick` 区分。
///
/// 按钮标签不固定：普通作业是 `<input>`，「待重做」页面是
/// `<span class="fr blueBg" onclick="jump()">重做</span>`。
/// 所以不能按标签名选，直接看所有带 `onclick` 的元素。
fn cover_allows_answer(html: &str) -> bool {
    let document = Html::parse_document(html);
    let button_sel = selector("[onclick]");
    document.select(&button_sel).any(|el| {
        el.value()
            .attr("onclick")
            .map(|on| on.contains("jump(") || on.contains("gotodo(") || on.contains("redo("))
            .unwrap_or(false)
    })
}

/// 封面页按钮文案，用来告诉用户当前为什么不能作答
///
/// 优先取「不是查看详情」的那个按钮：待重做页面同时有「查看详情」和「重做」，
/// 报错时应该说的是真正挡住作答的那个入口。
fn cover_button_label(html: &str) -> Option<String> {
    let document = Html::parse_document(html);
    let button_sel = selector("[onclick]");
    let buttons: Vec<_> = document.select(&button_sel).collect();
    let text_of = |el: &scraper::ElementRef| {
        el.value()
            .attr("value")
            .map(str::to_string)
            .unwrap_or_else(|| clean_text(&node_text(*el)))
    };
    buttons
        .iter()
        .find(|el| {
            !el.value()
                .attr("onclick")
                .unwrap_or_default()
                .contains("look(")
        })
        .or_else(|| buttons.first())
        .map(text_of)
        .filter(|text| !text.trim().is_empty())
}

/// 从作业封面页里抽出 `jump()` 的答题页地址
///
/// 解析的是 JS 字面量而不是 DOM：封面页没有承载这个地址的标签，
/// 它只存在于脚本里。`_CP_` 也从页面里读，不写死 `/mooc-ans`——
/// 站点前缀一旦改版，跟着页面走才不会静默拼错。
fn start_url_from_cover_page(html: &str, page_url: &str) -> Option<String> {
    let marker = "/work/phone/doHomeWork?";
    let idx = html.find(marker)?;
    // 字面量的左引号在标记之前，单双引号两种写法都见过
    let before = &html[..idx];
    let quote_at = before.rfind(|c: char| c == '\'' || c == '"')?;
    let quote = before[quote_at..].chars().next()?;
    let rest = &html[idx..];
    let end = rest.find(quote)?;
    let path = &rest[..end];

    let origin = origin_of(page_url);
    if origin.is_empty() {
        return None;
    }
    Some(format!("{origin}{}{path}", cp_prefix(html)))
}

/// 页面里声明的站点前缀（`_CP_ = "/mooc-ans"`）
fn cp_prefix(html: &str) -> String {
    let Some(assign) = html.find("_CP_ =") else {
        return String::new();
    };
    let tail = &html[assign..];
    let Some(open) = tail.find('"') else {
        return String::new();
    };
    let after = &tail[open + 1..];
    match after.find('"') {
        Some(end) => after[..end].to_string(),
        None => String::new(),
    }
}

/// 单题作答页（APP「作业/考试」的逐题模板）
///
/// 和整卷模板（`.TiMu` + 一个 form 交全部）是两套完全不同的机制：
/// 服务端一次只下发一道题，作答后 POST 一次 `doNormalHomeWorkSubmit`；
/// 回执 `stuStatus == 5` 表示还有题没做，客户端再重新打开
/// `doHomeWork?...&index=0` 取下一题，直到回执不再带 5 才算整份交完。
pub struct QuestionPage {
    /// 提交表单里除答案外的全部字段（`type{qid}` / `score{qid}` / `questionId` / `enc` …）
    ///
    /// 原样回放而不是挑字段：`enc` / `encWork` 这类服务端下发的凭证漏一个就会被拒。
    pub hidden: BTreeMap<String, String>,
    pub question: WorkQuestion,
    /// 页面声明的站点前缀（`_CP_`，实测 "/mooc-ans"）
    pub cp: String,
    /// 页面加载时答案框里是否已有旧内容（上一次作答/附件）
    ///
    /// 有的话本次提交会整段覆盖：先把旧文字、旧图片、旧附件卡片全部丢掉，
    /// 只提交这一轮智能体产出的答案，避免多次作答混在一起。
    pub had_old_answer: bool,
    /// 页面表单里是否存在 `editorValue`（富文本编辑器回填字段）
    pub has_editor_value: bool,
}

/// 解析单题作答页；不是这个模板返回 `None`
pub fn parse_question_page(html: &str) -> Result<Option<QuestionPage>> {
    let document = Html::parse_document(html);
    let container_sel = selector("div.singleQuesId");
    let form_sel = selector("form#submitTest");
    let (Some(container), Some(form)) = (
        document.select(&container_sel).next(),
        document.select(&form_sel).next(),
    ) else {
        return Ok(None);
    };

    let qid = container
        .value()
        .attr("data")
        .unwrap_or("")
        .trim()
        .to_string();
    if qid.is_empty() {
        return Err(AppError::Api("单题作答页缺少 data(qid)".into()));
    }

    let input_sel = selector("input[type=hidden]");
    let mut hidden = BTreeMap::new();
    let mut had_old_answer = false;
    for input in form.select(&input_sel) {
        let Some(name) = input.value().attr("name") else {
            continue;
        };
        if is_answer_field(name) {
            // 答案字段不进 hidden：提交时用本轮新答案整段覆盖。
            // 这里只记一笔「页面本来就有内容」，便于日志核对是否发生过覆盖。
            if input
                .value()
                .attr("value")
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false)
            {
                had_old_answer = true;
            }
            continue;
        }
        hidden.insert(
            name.to_string(),
            input.value().attr("value").unwrap_or("").to_string(),
        );
    }

    let type_code: i32 = hidden
        .get(&format!("type{qid}"))
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| AppError::Api(format!("单题作答页缺少 type{qid}（题型编码）")))?;
    let (kind, label) = timu_kind(type_code);
    // 逐题模板的客观题选项是 `div.Answer`：`span.check[orichoice=A]` 是提交值，
    // `div.centerSpan` 是选项文本。输入口只负责把题目交给智能体，不再按题型拒绝。
    let objective = matches!(kind, "single" | "multiple" | "judge");
    if !objective && !matches!(kind, "blank" | "short" | "term" | "essay") {
        return Err(AppError::Api(format!(
            "逐题模板下的「{label}」(type={type_code}) 不在智能体当前能力内"
        )));
    }

    let stem_sel = selector("div.ans-cc.timuStyle");
    let stem = container
        .select(&stem_sel)
        .next()
        .map(|el| clean_text(&node_text(el)))
        .unwrap_or_default();
    // 文件题：题干本身可能只有一行文件名甚至完全为空，真正的题目在附件里。
    // 先收附件再判题干，否则附件题会在「题干为空」直接失败。
    let attach_a_sel = selector("a[href]");
    let attach_span_sel = selector(".attachNew span, .attachUrl span, .attachZT span");
    let attach_iframe_sel = selector("iframe[module]");
    let attachments = collect_attachments(
        &container,
        &attach_a_sel,
        &attach_span_sel,
        &attach_iframe_sel,
        &qid,
        // 单题模板：答案区之后渲染的附件是上一轮自己交的，不是题目材料
        true,
    );
    if stem.trim().is_empty() && attachments.is_empty() {
        let html = container.html().replace(['\r', '\n'], " ");
        let brief: String = html.chars().take(2000).collect();
        crate::diag::log("work", &format!("题目 {qid} 题干为空，题块: {brief}"));
        return Err(AppError::Api(format!("题目 {qid} 的题干为空")));
    }

    let img_sel = selector("img");
    let option_sel = selector("div.Answer");
    let check_sel = selector(".check");
    let choice_sel = selector("[orichoice]");
    let text_sel = selector(".centerSpan");
    let p_sel = selector("p");
    let mut options = Vec::new();
    let mut blanks = 0;
    if objective {
        for option in container.select(&option_sel) {
            let choice = option.select(&choice_sel).next();
            let check = option.select(&check_sel).next();
            // 提交值：单选/多选是 orichoice（页面随机打乱选项后，它才是服务端答案键）；
            // 判断题没有 orichoice，点击脚本写进 answer{qid} 的是 span 的 data（true/false）。
            let orichoice = choice
                .and_then(|el| el.value().attr("orichoice"))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string);
            let data = check
                .and_then(|el| el.value().attr("data"))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string);
            // 选项字母：判断题没有 orichoice，可见字母写在 span 文本里（A/B）。
            // 不能拿 data 的 true/false 当字母——模型按提示只回字母时会永远对不上。
            let label = orichoice
                .clone()
                .or_else(|| {
                    let letter = check
                        .map(|el| clean_text(&node_text(el)))
                        .unwrap_or_default();
                    (letter.chars().count() <= 2 && letter.chars().any(|c| c.is_ascii_alphabetic()))
                        .then(|| letter.to_ascii_uppercase())
                })
                .or_else(|| {
                    // span 文本不是字母时，退到 aria-label 的「A.对」前缀
                    check
                        .and_then(|el| el.value().attr("aria-label"))
                        .and_then(|aria| aria.split(['.', '．', '、', ' ']).next())
                        .map(|s| s.trim().to_ascii_uppercase())
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| data.clone())
                .unwrap_or_default();
            // true/false 是判断题的提交值；其它 data（如 answer406091342）是输入框 id，不能当值
            let value = orichoice.unwrap_or_else(|| match data.as_deref() {
                Some(v) if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") => {
                    v.to_string()
                }
                _ => label.clone(),
            });
            // 判断题的选项文本在兄弟节点 <p> 里，没有 .centerSpan
            let text = option
                .select(&text_sel)
                .next()
                .map(node_text)
                .or_else(|| option.select(&p_sel).next().map(node_text))
                .unwrap_or_else(|| node_text(option));
            options.push(WorkOption {
                label,
                text: clean_text(&text),
                value,
                images: collect_images(&option, &img_sel),
            });
        }
        if options.is_empty() {
            return Err(AppError::Api(format!(
                "题目 {qid} 是「{label}」，但没有解析到 div.Answer 选项"
            )));
        }
    } else if kind == "blank" {
        let blank_sel = selector(&format!(
            "input[type=text][name^=\"answer{qid}\"], textarea[name^=\"answer{qid}\"]"
        ));
        blanks = container.select(&blank_sel).count();
        if blanks == 0 {
            return Err(AppError::Api(format!(
                "题目 {qid} 是填空题，但没有解析到填空输入框"
            )));
        }
    }

    Ok(Some(QuestionPage {
        hidden,
        question: WorkQuestion {
            qid,
            index: 0,
            kind: kind.to_string(),
            type_code,
            label: label.to_string(),
            stem,
            options,
            blanks,
            images: Vec::new(),
            attachments,
            course: None,
        },
        cp: cp_prefix(html),
        had_old_answer,
        has_editor_value: form
            .select(&selector(
                "textarea[name=editorValue], input[name=editorValue]",
            ))
            .next()
            .is_some(),
    }))
}

/// 单题提交回执
pub struct QuestionSubmit {
    /// 正式提交后服务端是否认为整卷已完成（`stuStatus != 5`）
    pub done: bool,
    /// 暂存后服务端下发的新 `answerId`
    ///
    /// 页面脚本会把它写回 `#workRelationAnswerId` 再用下一个 `index` 打开下一题，
    /// 所以翻页必须带上这个值，不能一直沿用第一页里的旧 id。
    pub answer_id: Option<i64>,
}

/// 单题提交地址。
///
/// **参数语义是反的**：页面上「下一题」传 `tempSave=true`（存草稿），
/// 「提交」才传 `tempSave=false`。把 `final_submit` 直接拼进去，会让第一题
/// 就被当成正式交卷——作业当场定格在待批阅，后面的题再也取不到（实测）。
fn submit_url(origin: &str, cp: &str, final_submit: bool) -> String {
    format!(
        "{origin}{cp}/work/phone/doNormalHomeWorkSubmit?tempSave={}",
        if final_submit { "false" } else { "true" }
    )
}

/// 提交一道题：`POST {cp}/work/phone/doNormalHomeWorkSubmit?tempSave={true|false}`
///
/// `final_submit=false` 是「暂存」（页面上点「下一题」走的就是这条），
/// 服务端把这一题的答案记下来但作业不结束；只有最后一题用 `true` 才是正式交卷。
///
/// 页面里 `#submitTest` 的 action 是 `#`，真正的提交地址写在脚本里；
/// 回执是 JSON，`status=false` 时 `msg` 是拒绝原因。
pub async fn submit_question(
    client: &ChaoxingClient,
    page: &QuestionPage,
    answer: &str,
    page_url: &str,
    final_submit: bool,
) -> Result<QuestionSubmit> {
    let origin = origin_of(page_url);
    if origin.is_empty() {
        return Err(AppError::Api(format!(
            "作业页地址无法解析出站点根: {page_url}"
        )));
    }
    let url = submit_url(&origin, &page.cp, final_submit);

    let mut fields: Vec<(String, String)> = page
        .hidden
        .iter()
        // 三类别原样回放就会「复活旧内容」，一律剔除后重写：
        // - tempSave：页面脚本提交前会按本次动作改写；
        // - workExamUpload*：旧附件地址，多次作答会带着上一次的附件一起交；
        // - editorValue / answerEditor：旧答案正文（在 hidden 里就是旧值）。
        .filter(|(k, _)| {
            !matches!(
                k.as_str(),
                "tempSave"
                    | "workExamUploadUrl"
                    | "workExamUploadCrcUrl"
                    | "editorValue"
                    | "answerEditor"
            )
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    fields.push((
        "tempSave".to_string(),
        if final_submit { "false" } else { "true" }.to_string(),
    ));
    // 附件字段显式清空：本轮附件只写进答案正文（attach-iframe），不走这两个字段
    fields.push(("workExamUploadUrl".to_string(), String::new()));
    fields.push(("workExamUploadCrcUrl".to_string(), String::new()));
    // 填空题和整卷模板同构：answer{qid}1..n + tiankongsize{qid}
    if page.question.kind == "blank" {
        let parts: Vec<&str> = answer.split('\n').collect();
        for (index, part) in parts.iter().enumerate() {
            fields.push((
                format!("answer{}{}", page.question.qid, index + 1),
                (*part).to_string(),
            ));
        }
        fields.push((
            format!("tiankongsize{}", page.question.qid),
            parts.len().to_string(),
        ));
    } else {
        // 多选题和整卷模板一样要多带一个 answercheck{qid}（值等于答案）
        if page.question.kind == "multiple" {
            fields.push((
                format!("answercheck{}", page.question.qid),
                answer.to_string(),
            ));
        }
        fields.push((format!("answer{}", page.question.qid), answer.to_string()));
    }
    // 富文本模板会读 editorValue 回填正文，必须同步成本轮答案，否则旧文字会留下
    if page.has_editor_value {
        fields.push(("editorValue".to_string(), answer.to_string()));
    }
    if page.had_old_answer {
        crate::diag::log(
            "answer",
            &format!(
                "题目 {} 页面已有旧答案，本次提交整段覆盖（旧文字/图片/附件一并丢弃）",
                page.question.qid
            ),
        );
    }

    crate::diag::log(
        "answer",
        &format!(
            "单题{}: {url}（qid={}，{} 个字段）",
            if final_submit { "提交" } else { "暂存" },
            page.question.qid,
            fields.len()
        ),
    );
    let body = client.post_form_app(&url, &fields, page_url).await?;
    let preview: String = body.chars().take(300).collect();
    crate::diag::log("answer", &format!("单题回执: {preview}"));

    if body.contains("请输入验证码") {
        return Err(AppError::Captcha(url));
    }
    let json: Value = serde_json::from_str(&body)
        .map_err(|e| AppError::Api(format!("单题提交回执不是 JSON: {e}；原文: {preview}")))?;
    if json.get("status").and_then(Value::as_bool) != Some(true) {
        let msg = json
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("服务端未说明原因");
        return Err(AppError::Api(format!("单题提交被拒绝: {msg}")));
    }

    if !final_submit {
        return Ok(QuestionSubmit {
            done: false,
            answer_id: json.get("answerId").and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            }),
        });
    }
    // 与页面脚本同一套判定：只有明确 5 才表示「还有题没做」
    let stu_status = json
        .get("stuStatus")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .unwrap_or(0);
    Ok(QuestionSubmit {
        done: stu_status != 5,
        answer_id: None,
    })
}

/// 已上传图片在编辑器里的地址（官方 `imgUploadHandler` 同款）
///
/// `origin` 换成 `750_1024` 是页面脚本做的事：原图太大，正文里用缩放版；
/// gif 保持原图，否则会丢掉动画。
pub fn image_url(object_id: &str, file_type: &str) -> String {
    if file_type.eq_ignore_ascii_case("gif") {
        format!("https://p.ananas.chaoxing.com/star4/{object_id}/origin.gif")
    } else {
        format!("https://p.ananas.chaoxing.com/star4/{object_id}/750_1024.{file_type}")
    }
}

/// 上传一个文件到云盘，返回编辑器引用它所需的三要素
///
/// 端点照 `api/face.rs` 已经跑通的那条（v1）：先取 `_token`，再 POST
/// `pan-yz.chaoxing.com/upload`，字段 `uploadtype` / `_token` / `puid` / `file`。
/// 手机作答页没有 file input，文件是靠这段 HTML 嵌进答案正文的（见 `attachment_iframe`）。
pub async fn upload_answer_file(
    client: &ChaoxingClient,
    path: &std::path::Path,
) -> Result<UploadedFile> {
    let cookies = client.cookie_map();
    let puid = cookies
        .get("UID")
        .or_else(|| cookies.get("_uid"))
        .cloned()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::Api("当前账号登录信息缺少账号标识，无法上传附件".into()))?;
    let token = fetch_pan_token(client).await?;
    let bytes =
        std::fs::read(path).map_err(|e| AppError::Io(format!("读取待上传文件失败: {e}")))?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or_else(|| AppError::Io(format!("无法解析文件名: {}", path.display())))?;
    let file_type = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "bin".into());
    let mime = match file_type.as_str() {
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "doc" => "application/msword",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "application/octet-stream",
    };

    let body = client
        .post_multipart(
            "https://pan-yz.chaoxing.com/upload",
            &[
                ("uploadtype", "work"),
                ("_token", token.as_str()),
                ("puid", puid.as_str()),
            ],
            &file_name,
            bytes,
            mime,
        )
        .await?;
    let preview: String = body.chars().take(300).collect();
    crate::diag::log("answer", &format!("附件上传回执: {body}"));
    let json: Value = serde_json::from_str(&body)
        .map_err(|e| AppError::Api(format!("附件上传回执不是 JSON: {e}；原文: {preview}")))?;
    if json.get("result").and_then(Value::as_bool) != Some(true) {
        let msg = json
            .get("msg")
            .or_else(|| json.get("errorMsg"))
            .and_then(Value::as_str)
            .unwrap_or("服务端未说明原因");
        return Err(AppError::Api(format!("附件上传被拒绝: {msg}")));
    }
    let object_id = json
        .get("objectId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Api(format!("附件上传未返回 objectId: {preview}")))?
        .to_string();
    // 回执的 data 里带预览/缩略图签名地址：随堂练习的 recs 靠它们渲染附件卡片，
    // 只取 objectId 会得到一张坏图（type=document 的 thumbnail 缺失）
    let data = json
        .get("data")
        .ok_or_else(|| AppError::Api(format!("附件上传回执缺少 data: {preview}")))?;
    let text = |key: &str| {
        data.get(key)
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default()
    };
    Ok(UploadedFile {
        object_id,
        file_name,
        file_type,
        preview: text("preview"),
        thumbnail: text("thumbnail"),
        size: text("size"),
    })
}

/// 云盘上传 token（与人类流程同一个接口）
///
/// 这是纯读接口，重发没有副作用。2026-11-13 实测一次 20 秒超时就把整份作业
/// 判成失败、队列直接停下（后面几题连跑都没跑），所以这里给有界重试。
async fn fetch_pan_token(client: &ChaoxingClient) -> Result<String> {
    let body = retry_transient(3, std::time::Duration::from_secs(45), || async {
        client
            .get_accept_any("https://pan-yz.chaoxing.com/api/token/uservalid")
            .await
    })
    .await?;
    let text = body.trim();
    let token = match serde_json::from_str::<Value>(text) {
        Ok(v) => v
            .get("_token")
            .and_then(Value::as_str)
            .or_else(|| v.as_str())
            .unwrap_or("")
            .to_string(),
        Err(_) => text.to_string(),
    };
    if token.is_empty() {
        return Err(AppError::Api("获取附件上传 token 失败".into()));
    }
    Ok(token)
}

/// 已上传文件在答案里的引用信息
pub struct UploadedFile {
    pub object_id: String,
    pub file_name: String,
    pub file_type: String,
    /// 回执 data.preview：文档预览页（签名地址）
    pub preview: String,
    /// 回执 data.thumbnail：缩略图（签名地址，文档带 type=document）
    pub thumbnail: String,
    /// 回执 data.size：字节数
    pub size: String,
}

/// 附件在答案 HTML 里的标记（2026-11-09 抓包原文）
///
/// 页面靠 `insertCloud.html` 这个 iframe 渲染附件卡片；`name` 是
/// 「base64(URL 编码后的 JSON)」，三段缺一不可，服务端按它生成下载卡片。
pub fn attachment_iframe(file: &UploadedFile) -> String {
    use base64::Engine as _;
    let meta = serde_json::json!({
        "objectid": file.object_id,
        "name": file.file_name,
        "type": file.file_type,
        "size": "",
    })
    .to_string();
    let name =
        base64::engine::general_purpose::STANDARD.encode(urlencoding::encode(&meta).as_bytes());
    format!(
        "<iframe frameborder=\"0\" scrolling=\"no\" \
         src=\"/ananas/common-modules/attachment/insertCloud.html\" \
         class=\"attach-iframe\" module=\"insertAttach\" objectid=\"{}\" \
         filename=\"{}\" filetype=\"{}\" filesize=\"\" name=\"{name}\" \
         style=\"display: block; max-width: 620px; width: 100%; height: 74px;\"></iframe>",
        file.object_id, file.file_name, file.file_type
    )
}

/// 把答案正文、已上传的图片、附件标记拼成交付页接受的 HTML
///
/// 页面编辑器提交的本身就是 HTML；纯文字答案不需要包装，只有带产物时才拼。
pub fn answer_html(text: &str, images: &[String], blocks: &[String]) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\n', "<br/>");
    let mut html = format!("<p>{escaped}</p>");
    for src in images {
        html.push_str(&format!(
            "<p><img class=\"ans-ued-img\" src=\"{}\"/></p>",
            src.replace('"', "%22")
        ));
    }
    for block in blocks {
        html.push_str(block);
    }
    html
}

/// 整份作业有多少题
///
/// 逐题模板没有总题数字段，只有页脚答题卡上的两个提示：
/// `<b>1/4</b>答题卡` 和 `<span aria-label="共4题 第1题">`。
/// 取不到就直接报错——遍历缺了终止条件会一直翻页。
pub fn total_questions(html: &str) -> Result<usize> {
    let document = Html::parse_document(html);

    // aria-label 是「共N题 第M题」。正常在 `.AnswerCard .spancard` 里，
    // 但个别作业页会把它放到答题卡外层，所以直接全页找。
    let label_sel = selector("span[aria-label^=\"共\"]");
    if let Some(label) = document
        .select(&label_sel)
        .next()
        .and_then(|el| el.value().attr("aria-label"))
    {
        if let Some(rest) = label.strip_prefix('共') {
            if let Some((num, _)) = rest.split_once('题') {
                if let Ok(total) = num.trim().parse::<usize>() {
                    if total > 0 {
                        return Ok(total);
                    }
                }
            }
        }
    }

    let card_sel = selector(".AnswerCard .spancard b");
    if let Some(text) = document.select(&card_sel).next().map(node_text) {
        if let Some((_, total)) = clean_text(&text).split_once('/') {
            if let Ok(total) = total.trim().parse::<usize>() {
                if total > 0 {
                    return Ok(total);
                }
            }
        }
    }

    // 没有 `<b>` 的答题卡：`<li class="spancard">3/14 答题卡</li>`
    let li_sel = selector(".AnswerCard li");
    for item in document.select(&li_sel) {
        let text = clean_text(&node_text(item));
        if let Some((_, total)) = text.split_once('/') {
            let total: String = total.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            if let Ok(total) = total.parse::<usize>() {
                if total > 0 {
                    return Ok(total);
                }
            }
        }
    }

    // 单题作业：整份作业只有一题，服务端不渲染答题卡，也没有翻页入口。
    // 这时既取不到「共N题」，也不存在翻页，总题数就是 1。
    // 只按「没有 .AnswerCard + 只有一个题块」判断，不能靠页面里是否出现
    // 「下一题」这几个字——脚本和样式里也可能有同样的文字。
    let card_sel = selector(".AnswerCard");
    if document.select(&card_sel).next().is_none() {
        let single_sel = selector("div.singleQuesId");
        if document.select(&single_sel).count() == 1 {
            crate::diag::log(
                "work",
                "单题作业：没有答题卡且只有一个题块，总题数按 1 处理",
            );
            return Ok(1);
        }
    } else if let Some(card) = document.select(&card_sel).next() {
        // 有答题卡却解析不出总题数：把答题卡结构打进日志，下一次按真实结构补
        let brief: String = card
            .html()
            .replace(['\r', '\n'], " ")
            .chars()
            .take(900)
            .collect();
        crate::diag::log("work", &format!("答题卡无法解析总题数: {brief}"));
    }

    Err(AppError::Api(
        "单题作答页上找不到总题数（答题卡 共N题），无法遍历整份作业".into(),
    ))
}

/// 第 `index` 题（0 起）的地址
///
/// 参数与顺序按官方 APP 抓包逐字复刻（2026-11-09）：
///
/// ```text
/// /work/phone/doHomeWork?courseId=…&classId=…&workId=…&workAnswerId=…
///   &knowledgeid=…&enc=…&mooc=1&source=0&index=N&keyboardDisplayRequiresUserAction=1
/// ```
///
/// 注意**不能**把入口 URL 的 `status` / `cpi` / `oldWorkId` / `checkIntegrity`
/// 一起带过来：官方翻页请求里一个都没有，带上后服务端会把它当成「重新打开作业」，
/// 于是 index 被忽略、永远回第 1 题（实测）。
///
/// 与此同时还必须用 `get_page_app` 发（带 `X-Requested-With: com.chaoxing.mobile`
/// 与上一页 Referer），裸 GET 同样会被当成重新打开。
pub fn question_url(
    page: &QuestionPage,
    page_url: &str,
    index: usize,
    answer_id: Option<i64>,
) -> Result<String> {
    let origin = origin_of(page_url);
    if origin.is_empty() {
        return Err(AppError::Api(format!(
            "作业页地址无法解析出站点根: {page_url}"
        )));
    }
    let get = |key: &str| -> Result<&str> {
        page.hidden
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| AppError::Api(format!("单题作答页缺少字段 {key}，无法翻页")))
    };
    // 暂存后 answerId 可能换新，优先用服务端最新下发的那个
    let answer_id = match answer_id {
        Some(id) => id.to_string(),
        None => get("workRelationAnswerId")?.to_string(),
    };
    Ok(format!(
        "{origin}{cp}/work/phone/doHomeWork?courseId={}&classId={}&workId={}&workAnswerId={answer_id}\
         &knowledgeid={}&enc={}&mooc=1&source=0&index={index}&keyboardDisplayRequiresUserAction=1",
        get("courseId")?,
        get("classId")?,
        get("workRelationId")?,
        get("knowledgeid")?,
        get("enc")?,
        cp = page.cp,
    ))
}

/// 从作业列表页里解析卡片
///
/// 卡片结构（APP 内嵌页实测）：
/// ```html
/// <li onclick="goTask(this);" data="{直链}" data1="{taskrefId}">
///   <p>标题</p><span>未交</span><span class="fr">剩余17小时9分钟</span>
/// </li>
/// ```
/// `data` 就是点开作业的完整地址（`mtaskmsgspecial` + `enc_task`），
/// 提交时直接拿它做入口，不需要再拼 enc。
///
/// 返回 `None` 表示既没有卡片容器、也没有「暂无作业」提示——那才是结构改版。
fn parse_work_list(document: &Html) -> Option<Vec<WorkCard>> {
    let container_sel = selector("ul.nav");
    if document.select(&container_sel).next().is_none() {
        // 没有作业时页面只有一个 `<p class="empty">暂无作业</p>`：
        // 没有 ul.nav 是正常形态，不是结构改版
        let empty_sel = selector("p.empty");
        return document.select(&empty_sel).next().map(|_| Vec::new());
    }

    let li_sel = selector("li");
    let p_sel = selector("p");
    let span_sel = selector("span");
    let mut cards = Vec::new();

    for li in document.select(&li_sel) {
        // 只有作业卡片带完整直链；导航/分页的 li 没有 data，直接跳过
        let Some(url) = li
            .value()
            .attr("data")
            .map(str::trim)
            .filter(|u| u.starts_with("http"))
        else {
            continue;
        };
        let work_id = li.value().attr("data1").unwrap_or("").trim().to_string();
        let title = li
            .select(&p_sel)
            .next()
            .map(|p| clean_text(&node_text(p)))
            .unwrap_or_default();
        // 两个 span：前一个是状态（未交/已交/待批阅），带 fr 的那个是剩余时间
        let mut status = String::new();
        let mut deadline = String::new();
        for span in li.select(&span_sel) {
            let text = clean_text(&node_text(span));
            if text.is_empty() {
                continue;
            }
            if span.value().classes().any(|c| c == "fr") {
                deadline = text;
            } else if status.is_empty() {
                status = text;
            }
        }
        cards.push(WorkCard {
            work_id,
            title,
            status,
            deadline,
            url: url.to_string(),
        });
    }
    Some(cards)
}

/// 「作业/考试」列表里的一份作业
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WorkCard {
    /// taskrefId：列表卡片的 data1，也用来给前端做行 key
    pub work_id: String,
    pub title: String,
    /// 未交 / 已交 / 待批阅
    pub status: String,
    /// 服务端算好的剩余时间文案（如「剩余17小时9分钟」）
    pub deadline: String,
    /// 点开作业的完整直链（mtaskmsgspecial + enc_task）
    pub url: String,
}

/// 从卡片 description 的 iframe 里解析附件 JSON
fn attachments_from_description(description: &str) -> Vec<Value> {
    let document = Html::parse_fragment(description);
    let iframe_sel = selector("iframe");
    let mut result = Vec::new();
    for iframe in document.select(&iframe_sel) {
        let Some(data) = iframe.value().attr("data") else {
            continue;
        };
        let decoded = unescape_html(data);
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&decoded) else {
            continue;
        };
        // module 以 iframe 属性为准（payload 里不一定有），两者都没有就丢弃
        let module = iframe.value().attr("module").unwrap_or("");
        if !module.is_empty() {
            map.insert("module".into(), Value::String(module.to_string()));
        }
        if !map.contains_key("module") {
            continue;
        }
        result.push(Value::Object(map));
    }
    result
}

/// iframe 的 data 属性可能被转义过一层（`&quot;`），先还原再解析 JSON
fn unescape_html(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// 非正常作业页的提示文案（`<p class="blankTips">已过时效，不能操作!</p>`）
///
/// 这类页面没有 form、没有题目块，只有一句提示。把提示原文透出去，
/// 用户才知道是「作业过期/被关闭」而不是软件解析失败。
pub fn blocked_tip(html: &str) -> Option<String> {
    let document = Html::parse_document(html);
    let tip_sel = selector("p.blankTips, .blankTips");
    document
        .select(&tip_sel)
        .map(|el| clean_text(&node_text(el)))
        .find(|text| !text.is_empty())
}

fn selector(value: &str) -> Selector {
    Selector::parse(value).expect("静态 CSS 选择器必须合法")
}

/// 节点的纯文本（按换行拼接，再交给 clean_text 压缩空白）
fn node_text(el: ElementRef<'_>) -> String {
    let mut out = String::new();
    for text in el.text() {
        out.push_str(text);
        out.push('\n');
    }
    out
}

fn clean_text(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.replace('\r', "\n").split('\n') {
        let collapsed = line
            .chars()
            .map(|c| if c == '\t' || c == '\u{a0}' { ' ' } else { c })
            .collect::<String>();
        let trimmed = collapsed.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed.to_string());
        }
    }
    lines.join("\n")
}

/// 题干：优先 .workTextWrap；没有时取整个标题并去掉题型标签
fn stem_text(title: &ElementRef<'_>, wrap_sel: &Selector, label: &str) -> String {
    let (node, strip_label) = match title.select(wrap_sel).next() {
        Some(wrap) => (wrap, false),
        None => (*title, true),
    };
    let mut text = node_text(node);
    if strip_label && !label.is_empty() {
        text = text
            .replace(&format!("[{label}]"), "")
            .replace(&format!("【{label}】"), "");
    }
    strip_leading_number(&clean_text(&text)).to_string()
}

fn option_text(li: &ElementRef<'_>, desc_sel: &Selector, p_sel: &Selector) -> String {
    let desc = li.select(desc_sel).next();
    let node = match desc {
        Some(desc) => {
            // choose-desc 里可能还套一层 <p>，取内层避免重复文本
            match desc.select(p_sel).next() {
                Some(inner) => {
                    let outer = clean_text(&desc.text().collect::<String>());
                    let inner_text = clean_text(&inner.text().collect::<String>());
                    if outer == inner_text { inner } else { desc }
                }
                None => desc,
            }
        }
        None => match li.select(p_sel).next() {
            Some(p) => p,
            None => return String::new(),
        },
    };
    clean_text(&node.text().collect::<String>())
}

fn collect_images(node: &ElementRef<'_>, img_sel: &Selector) -> Vec<String> {
    let mut images = Vec::new();
    for img in node.select(img_sel) {
        let mut raw = "";
        for attr in IMAGE_ATTRS {
            if let Some(v) = img.value().attr(attr) {
                if !v.trim().is_empty() {
                    raw = v.trim();
                    break;
                }
            }
        }
        let url = absolute_image(raw);
        if url.is_empty() || images.contains(&url) {
            continue;
        }
        images.push(url);
    }
    images
}

/// 收集题干里以文件形式下发的题目
///
/// 页面有三种渲染方式，都是「objectId + 文件名」：
/// - `<p class="attach"><a href="/ueditorupload/read?objectId=…&fileOriName=…">`
/// - `<span class="attachNew"><span data="objectId" name="题目.docx" type="docx">`
/// - `<iframe module="insertAttach" objectid="…" filename="…">`
///
/// `.attach a` 的 `href` 被页内 JS 用 `indexOf("=")` 截取 objectId，说明
/// objectId 一定是 href 的第一个查询参数，这里按查询参数解析更稳。
fn collect_attachments(
    block: &ElementRef<'_>,
    a_sel: &Selector,
    span_sel: &Selector,
    iframe_sel: &Selector,
    qid: &str,
    stop_at_answer: bool,
) -> Vec<WorkAttachment> {
    let mut out: Vec<WorkAttachment> = Vec::new();

    // 按文档顺序遍历三种渲染方式。顺序在这里有意义：单题模板要在
    // 答案输入框处截断，`select` 分组遍历拿不到「谁在前」。
    for node in block.descendants() {
        let Some(el) = ElementRef::wrap(node) else {
            continue;
        };
        if stop_at_answer && is_answer_content_element(&el) {
            break;
        }
        if a_sel.matches(&el) {
            collect_link_attachment(&mut out, &el);
        }
        if span_sel.matches(&el) {
            collect_span_attachment(&mut out, &el);
        }
        if iframe_sel.matches(&el) {
            collect_iframe_attachment(&mut out, &el);
        }
    }

    if out.is_empty() {
        // 页面确实带了附件标记却没解析出来：把题块 HTML 打进诊断日志，
        // 下次改解析时不用再让用户复现一遍。
        let html = block.html();
        let lowered = html.to_ascii_lowercase();
        if lowered.contains("objectid") || lowered.contains("fileoriname") {
            let brief: String = html.replace(['\r', '\n'], " ").chars().take(1200).collect();
            crate::diag::log("work", &format!("题目 {qid} 未能解析附件，题块: {brief}"));
        }
    } else {
        let names = out
            .iter()
            .map(|item| {
                if item.object_id.is_empty() {
                    item.name.clone()
                } else {
                    format!("{}({})", item.name, item.object_id)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        crate::diag::log(
            "work",
            &format!("题目 {qid} 解析到 {} 个附件: {names}", out.len()),
        );
    }

    out
}

/// 学生答案输入框：附件收集到这里就该停
///
/// 单题模板把历史答案整段塞进 `value='…'`，而答案正文里只要出现一个英文撇号
/// （实测是 `Cramér's V`），单引号属性就会提前闭合，后面的答案 HTML 被当成
/// 普通标记解析——其中那张「已提交附件」卡片会变成题目附件喂给模型。
/// 只认 `answer<数字>` 与富文本回填字段：`answertype<数字>` 是题型编码，
/// 位置可能在题目附件之前，拿它当边界会漏掉真正的题目附件。
fn is_answer_content_element(el: &ElementRef<'_>) -> bool {
    let value = el.value();
    match value.attr("id").unwrap_or("") {
        "answerEditor" | "editorValue" => return true,
        _ => {}
    }
    let Some(name) = value.attr("name") else {
        return false;
    };
    if name == "answerEditor" || name == "editorValue" {
        return true;
    }
    match name.strip_prefix("answer") {
        Some(rest) => !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

/// `<a href="/ueditorupload/read?objectId=…&fileOriName=…">` 形式
fn collect_link_attachment(out: &mut Vec<WorkAttachment>, a: &ElementRef<'_>) {
    let href = a.value().attr("href").unwrap_or("").trim();
    if href.is_empty() || href.starts_with("javascript") || href == "#" {
        return;
    }
    let object_id = query_value(href, "objectId").unwrap_or_default();
    // /ueditorupload/read 本身就是文件接口，即使没有 objectId 也有效
    let direct = href.starts_with("/ueditorupload/read");
    if object_id.is_empty() && !direct {
        return;
    }
    let name = a
        .value()
        .attr("name")
        .or_else(|| a.value().attr("filename"))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| query_value(href, "fileOriName"))
        .unwrap_or_else(|| clean_text(&node_text(*a)));
    let attr_suffix = a
        .value()
        .attr("type")
        .or_else(|| a.value().attr("filetype"))
        .map(str::to_ascii_lowercase)
        .filter(|v| is_file_suffix(v));
    push_attachment(
        out,
        WorkAttachment {
            suffix: attr_suffix.unwrap_or_else(|| suffix_of(&name)),
            name,
            object_id,
            href: Some(href.to_string()),
        },
    );
}

/// `<span class="attachNew"><span data="objectId" name="题目.docx">` 形式
fn collect_span_attachment(out: &mut Vec<WorkAttachment>, span: &ElementRef<'_>) {
    let object_id = span.value().attr("data").unwrap_or("").trim().to_string();
    if object_id.is_empty() {
        return;
    }
    let name = span
        .value()
        .attr("name")
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let attr_suffix = span
        .value()
        .attr("type")
        .map(str::to_ascii_lowercase)
        .filter(|v| is_file_suffix(v));
    push_attachment(
        out,
        WorkAttachment {
            suffix: attr_suffix.unwrap_or_else(|| suffix_of(&name)),
            name,
            object_id,
            href: None,
        },
    );
}

/// `<iframe module="insertAttach" objectid="…" filename="…">` 形式
fn collect_iframe_attachment(out: &mut Vec<WorkAttachment>, frame: &ElementRef<'_>) {
    let module = frame.value().attr("module").unwrap_or("");
    if !module.to_ascii_lowercase().contains("attach") {
        return;
    }
    let object_id = frame
        .value()
        .attr("objectid")
        .or_else(|| frame.value().attr("objectId"))
        .unwrap_or("")
        .trim()
        .to_string();
    if object_id.is_empty() {
        return;
    }
    let name = frame
        .value()
        .attr("filename")
        .or_else(|| frame.value().attr("name"))
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let attr_suffix = frame
        .value()
        .attr("filetype")
        .map(str::to_ascii_lowercase)
        .filter(|v| is_file_suffix(v));
    push_attachment(
        out,
        WorkAttachment {
            suffix: attr_suffix.unwrap_or_else(|| suffix_of(&name)),
            name,
            object_id,
            href: None,
        },
    );
}

fn push_attachment(out: &mut Vec<WorkAttachment>, item: WorkAttachment) {
    let duplicated = out.iter().any(|existing| {
        if !item.object_id.is_empty() && !existing.object_id.is_empty() {
            existing.object_id == item.object_id
        } else {
            existing.href == item.href && existing.name == item.name
        }
    });
    if !duplicated {
        out.push(item);
    }
}

/// 取 URL 查询参数（大小写不敏感），返回值做百分号解码
fn query_value(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if name.eq_ignore_ascii_case(key) {
            let value = percent_decode(value);
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 只解码 %XX，`+` 保持原样（文件名里真的可能有加号）
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn suffix_of(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, suffix)| suffix.trim().to_ascii_lowercase())
        .filter(|suffix| is_file_suffix(suffix))
        .unwrap_or_default()
}

fn is_file_suffix(value: &str) -> bool {
    !value.is_empty() && value.len() <= 6 && value.chars().all(|c| c.is_ascii_alphanumeric())
}

fn absolute_image(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if raw.starts_with("data:image/") {
        return raw.to_string();
    }
    if raw.starts_with("data:") {
        return String::new();
    }
    let lowered = raw.to_lowercase();
    if IMAGE_PLACEHOLDER
        .iter()
        .any(|token| lowered.contains(token))
    {
        return String::new();
    }
    if let Some(rest) = raw.strip_prefix("//") {
        return format!("https:{rest}");
    }
    if raw.starts_with('/') {
        return format!("{IMAGE_BASE}{raw}");
    }
    if lowered.starts_with("http://") || lowered.starts_with("https://") {
        return raw.to_string();
    }
    format!("{IMAGE_BASE}/{raw}")
}

fn kind_of(label: &str) -> (&'static str, i32) {
    match label {
        "单选题" => ("single", 0),
        "多选题" => ("multiple", 1),
        "填空题" => ("blank", 2),
        "判断题" => ("judge", 3),
        "简答题" => ("short", 4),
        "名词解释" => ("term", 5),
        "论述题" => ("essay", 6),
        "连线题" => ("matching", 11),
        _ => ("other", 8),
    }
}

fn is_answer_field(name: &str) -> bool {
    // 富文本编辑器的回填字段：值就是上一次的整段答案，不能原样回放
    if name == "editorValue" || name == "answerEditor" {
        return true;
    }
    if let Some(rest) = name.strip_prefix("answertype") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    if let Some(rest) = name.strip_prefix("answer") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// 去掉选项文本开头的字母标号，如 `A. 上海` / `A、上海` / `A 上海`
fn strip_option_prefix(text: &str, key: &str) -> String {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix(key).unwrap_or(trimmed).trim_start();
    rest.trim_start_matches(&['.', '、', '．', ':', '：', ')', '）'][..])
        .trim()
        .to_string()
}

/// 去掉题干开头的序号，如 `3. ` / `12、`
fn strip_leading_number(text: &str) -> &str {
    let trimmed = text.trim_start();
    let digits_end = trimmed
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit())
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    if digits_end == 0 {
        return text;
    }
    let rest = &trimmed[digits_end..];
    let rest = rest.trim_start();
    for sep in ['.', '、', '．'] {
        if let Some(after) = rest.strip_prefix(sep) {
            return after.trim_start();
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实「作业/考试」页的最小结构（去掉个人信息、脚本与样式）
    ///
    /// 用于锁定 `.TiMu` 模板的解析假设：qid 在 `data` 上、题型在
    /// `answertype{qid}` 隐藏域、题干在 `.fontLabel`、答案是 textarea。
    const TIMU_PAGE: &str = r#"
<html><body>
<form id="tpsubmit" action="/mooc-ans/course/1.html" method="get"></form>
<form action="addStudentWorkNewWeb?_classId=11&courseid=22&token=enc-work" method="post" id="form1">
  <h2>一.简答题<em>（共2 题,50.0分）</em></h2>
  <div class="TiMu singleQuesId" data="1001">
    <div class="Zy_TItle clearfix">
      <i class="fl">1</i>
      <div class="clearfix fontLabel"><p>介绍青签</p></div>
    </div>
    <ul class="Zy_ulTk"><li><span>填写答案</span>
      <textarea name="answer1001"></textarea>
    </li></ul>
  </div>
  <div class="TiMu singleQuesId" data="1002">
    <div class="Zy_TItle clearfix">
      <i class="fl">2</i>
      <div class="clearfix fontLabel"><p>把代码和运行结果截图整理到word提交</p></div>
    </div>
    <ul class="Zy_ulTk"><li><span>填写答案</span>
      <textarea name="answer1002"></textarea>
    </li></ul>
  </div>
  <input type="hidden" name="answertype1001" value="4"/>
  <input type="hidden" name="answertype1002" value="4"/>
  <input type="hidden" name="courseId" value="22"/>
  <input type="hidden" name="classId" value="11"/>
  <input type="hidden" name="workAnswerId" value="56468273"/>
  <input type="hidden" id="answerwqbid" name="answerwqbid"/>
</form>
</body></html>
"#;

    #[test]
    fn parse_timu_page() {
        let parsed = parse_work(TIMU_PAGE).expect("应能解析 .TiMu 模板");
        assert_eq!(parsed.questions.len(), 2);

        let first = &parsed.questions[0];
        assert_eq!(first.qid, "1001");
        assert_eq!(first.kind, "short");
        assert_eq!(first.type_code, 4);
        assert_eq!(first.label, "简答题");
        assert_eq!(first.stem, "介绍青签");

        let second = &parsed.questions[1];
        assert_eq!(second.stem, "把代码和运行结果截图整理到word提交");

        // 隐藏字段必须取到答题表单，而不是页头的 #tpsubmit
        assert_eq!(
            parsed.hidden.get("workAnswerId").map(String::as_str),
            Some("56468273")
        );
        assert_eq!(
            parsed.hidden.get("courseId").map(String::as_str),
            Some("22")
        );
    }

    /// 已过时效的作业返回的是「信息提示」页，没有 form 也没有题目
    #[test]
    fn expired_work_page_reports_tip() {
        let page = r#"
<html><body>
<div class="ybox">
    <p class="blankTips">已过时效，不能操作!</p>
</div>
</body></html>
"#;
        assert_eq!(blocked_tip(page).as_deref(), Some("已过时效，不能操作!"));
        let err = match parse_work(page) {
            Ok(_) => panic!("过期页不能解析成可作答页"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(text.contains("已过时效"), "错误信息应带出页面提示: {text}");
        assert!(
            !text.contains("没有 <form>"),
            "过期页不应被误报为页面结构问题: {text}"
        );
    }

    /// 封面页按钮决定能不能进答题页：只有 jump()/gotodo()/redo() 才是可作答
    #[test]
    fn cover_page_entry_depends_on_button() {
        let answerable = r#"
<html><body>
<div class="startBtn"><input type="button" value="继续答题" onclick="jump()"></div>
</body></html>
"#;
        assert!(cover_allows_answer(answerable));
        assert_eq!(cover_button_label(answerable).as_deref(), Some("继续答题"));

        // 已交/已过时效：虽然页面里同样定义了 jump()，按钮却只走 look()
        let read_only = r#"
<html><body>
<div class="startBtn"><input type="button" value="查看详情" onclick="look(this)"></div>
<script>function jump(){ var url = '/work/phone/doHomeWork?courseId=1'; }</script>
</body></html>
"#;
        assert!(!cover_allows_answer(read_only));
        assert_eq!(cover_button_label(read_only).as_deref(), Some("查看详情"));
    }

    /// 「待重做」的封面页按钮是 `<span onclick>`，不是 input：
    /// 必须按 onclick 判定，不能按标签名选。
    #[test]
    fn cover_page_accepts_redo_span_button() {
        let page = r#"
<html><body>
<div class="score"><span>待重做</span></div>
<div class="btns">
  <span class="fl" onclick="look(this)">查看详情</span>
  <span class="fr blueBg" onclick="jump()">重做</span>
</div>
<script>function jump(){ var url = '/work/phone/doHomeWork?courseId=1'; }</script>
</body></html>
"#;
        assert!(cover_allows_answer(page));
        // 报错文案不能取「查看详情」：真正决定能否作答的是「重做」
        assert_eq!(cover_button_label(page).as_deref(), Some("重做"));
    }

    /// 未适配的题型必须报错，不能按简答的结构硬解析
    #[test]
    fn reject_unknown_timu_kind() {
        let page = TIMU_PAGE.replace(
            r#"<input type="hidden" name="answertype1002" value="4"/>"#,
            r#"<input type="hidden" name="answertype1002" value="3"/>"#,
        );
        let err = match parse_work(&page) {
            Ok(_) => panic!("判断题应报错，实际解析成功"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("判断题"),
            "错误信息应点明题型: {err}"
        );
    }

    /// 作业列表卡片（APP 内嵌页 `work/task-list` 实测结构）
    ///
    /// 锁三件事：直链在 `data`、taskrefId 在 `data1`、状态与剩余时间分属两个 span。
    const LIST_PAGE: &str = r#"
<html><body>
<input type="hidden" id="pageNum" value="1" />
<input type="hidden" id="totalPage" value="2" />
<div id="content">
  <ul class="nav">
    <li onclick="goTask(this);" data="https://mooc1-api.chaoxing.com/mooc-ans/android/mtaskmsgspecial?taskrefId=58215926&amp;enc_task=abc" data1="58215926">
      <img src=//mooc1-api.chaoxing.com/mooc-ans/images/work/phone/task-work.png>
      <div><p>亲签测试作业</p><span>未交</span><span class="fr">剩余17小时9分钟</span></div>
    </li>
  </ul>
</div>
</body></html>
"#;

    #[test]
    fn parse_work_list_cards() {
        let document = Html::parse_document(LIST_PAGE);
        assert_eq!(total_pages(&document), 2);
        let cards = parse_work_list(&document).expect("应识别 ul.nav 容器");
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card.work_id, "58215926");
        assert_eq!(card.title, "亲签测试作业");
        assert_eq!(card.status, "未交");
        assert_eq!(card.deadline, "剩余17小时9分钟");
        assert!(
            card.url.contains("mtaskmsgspecial"),
            "直链应原样保留: {}",
            card.url
        );
    }

    /// 单题作答页（APP 作业/考试逐题模板）：一题一页、一题一交
    ///
    /// 注意用 `r##"…"##`：页面里 `action="#"` 含 `"#`，`r#"…"#` 会被提前闭合
    const QUESTION_PAGE: &str = r##"
<script>_CP_ = "/mooc-ans";</script>
<div class="wid750 singleQuesId" data="406086316">
  <form id="submitTest" action="#" method="post" class="ans-cc-work fontLabel">
    <input type="hidden" name="workRelationAnswerId" value="56468273"/>
    <input type="hidden" name="knowledgeid" value="0"/>
    <input type="hidden" name="enc" value="fa747674650d606698211001a2a4a265"/>
    <input type="hidden" name="courseId" value="268699072"/>
    <input type="hidden" name="workRelationId" value="58215926"/>
    <input type="hidden" name="classId" value="158564760"/>
    <h2 class="titType">1. 简答题</h2>
    <div class="ans-cc timuStyle fontLabel workWrap"><p>介绍青签</p></div>
    <input type="hidden" name="answer406086316" value='' class="answerInput"/>
    <input type="hidden" name="type406086316" value="4"/>
    <input type="hidden" name="score406086316" value="25.0"/>
    <input type="hidden" name="questionId" value="406086316"/>
    <input type="hidden" name="index" value="0"/>
  </form>
</div>
"##;

    #[test]
    fn parse_single_question_page() {
        let page = parse_question_page(QUESTION_PAGE)
            .expect("解析不应失败")
            .expect("应识别为单题模板");

        assert_eq!(page.question.qid, "406086316");
        assert_eq!(page.question.kind, "short");
        assert_eq!(page.question.type_code, 4);
        assert_eq!(page.question.stem, "介绍青签");

        // 提交要原样回放服务端下发的凭证字段
        assert_eq!(
            page.hidden.get("enc").map(String::as_str),
            Some("fa747674650d606698211001a2a4a265")
        );
        // 答案字段由本地生成，不能进 hidden（否则会带着空答案提交）
        assert!(page.hidden.get("answer406086316").is_none());
    }

    /// 文件题：题干为空，真正的题目在附件里，不能按「题干为空」直接失败
    #[test]
    fn file_question_with_empty_stem_keeps_attachment() {
        let html = QUESTION_PAGE.replace(
            r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>介绍青签</p></div>"#,
            r#"<div class="ans-cc timuStyle fontLabel workWrap"></div>
  <p class="attach"><a href="/ueditorupload/read?objectId=oid789&fileOriName=%E5%AE%9E%E9%AA%8C%E6%8C%87%E5%AF%BC.docx" name="实验指导.docx" type="docx">实验指导.docx</a></p>"#,
        );
        let page = parse_question_page(&html)
            .expect("文件题不应因为题干为空而失败")
            .expect("应识别为单题模板");

        assert_eq!(page.question.stem, "");
        assert_eq!(page.question.attachments.len(), 1);
        assert_eq!(page.question.attachments[0].object_id, "oid789");
        assert_eq!(page.question.attachments[0].name, "实验指导.docx");
        assert_eq!(page.question.attachments[0].suffix, "docx");
    }

    /// 逐题模板的客观题：选项在 `div.Answer` 里，`orichoice` 是提交值
    #[test]
    fn parses_single_choice_question_page() {
        let html = QUESTION_PAGE
            .replace(r#"value="4""#, r#"value="0""#)
            .replace(
                r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>介绍青签</p></div>"#,
                r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>中国的首都是哪里？</p></div>
  <div class="Answer"><span class="check" orichoice="A">A</span><div class="centerSpan">上海</div></div>
  <div class="Answer"><span class="check" orichoice="B">B</span><div class="centerSpan">北京</div></div>
  <div class="Answer"><span class="check" orichoice="C">C</span><div class="centerSpan">广州</div></div>"#,
            );
        let page = parse_question_page(&html)
            .expect("解析不应失败")
            .expect("应识别为单题模板");

        assert_eq!(page.question.kind, "single");
        assert_eq!(page.question.type_code, 0);
        assert_eq!(page.question.stem, "中国的首都是哪里？");
        assert_eq!(page.question.options.len(), 3);
        assert_eq!(page.question.options[1].label, "B");
        assert_eq!(page.question.options[1].text, "北京");
        // 提交值必须是页面的 orichoice（A/B/C），不是选项文本
        assert_eq!(page.question.options[1].value, "B");
    }

    /// 逐题模板的判断题：没有 orichoice，可见字母在 span 文本里，提交值是 span 的 data
    ///
    /// 手机抓包（qid 406091345）实测结构：
    /// ```html
    /// <div class="Answer"><span data="true" class="check">A</span><p>对</p></div>
    /// <div class="Answer"><span data="false" class="check">B</span><p>错</p></div>
    /// ```
    /// 点击脚本把 `data`（true/false）写进 answer{qid}，所以 label 必须是 A/B，
    /// value 必须是 true/false；两者混用会让模型回的「B」无法映射成提交值。
    #[test]
    fn parses_judge_question_page() {
        let html = QUESTION_PAGE
            .replace(r#"value="4""#, r#"value="3""#)
            .replace(
                r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>介绍青签</p></div>"#,
                r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>人工智能一定不会出现判断错误。（）</p></div>
  <div class="clearfix Answer"><span data="true" class="check fl" aria-label="A.对">A</span><p aria-hidden="true" class="fl">对</p></div>
  <div class="clearfix Answer"><span data="false" class="check fl" aria-label="B.错">B</span><p class="fl" aria-hidden="true">错</p></div>"#,
            );
        let page = parse_question_page(&html)
            .expect("解析不应失败")
            .expect("应识别为单题模板");

        assert_eq!(page.question.kind, "judge");
        assert_eq!(page.question.type_code, 3);
        assert_eq!(page.question.options.len(), 2);

        let yes = &page.question.options[0];
        assert_eq!(yes.label, "A");
        assert_eq!(yes.text, "对");
        assert_eq!(yes.value, "true");
        let no = &page.question.options[1];
        assert_eq!(no.label, "B");
        assert_eq!(no.text, "错");
        assert_eq!(no.value, "false");

        // 模型按系统提示只回字母 B，也必须能映射成服务端认的 false
        assert_eq!(certain(&page.question, "B"), "false");
        assert_eq!(certain(&page.question, "A"), "true");
        // 「不对」是判「错」：否定词在前，不能按「先查对再查错」判成对
        assert_eq!(certain(&page.question, "不对"), "false");
        // 题面要让模型看到 A/B，而不是 true/false
        let prompt = question_prompt(&page.question);
        assert!(prompt.contains("A. 对"), "题面缺少 A 选项: {prompt}");
        assert!(prompt.contains("B. 错"), "题面缺少 B 选项: {prompt}");
    }

    /// `.TiMu` 客观题：选项在 `.Zy_ulTop li`，标号在 `.num_option`
    #[test]
    fn parse_timu_single_choice() {
        const PAGE: &str = r#"
<form id="form1" action="/mooc-ans/work">
  <div class="TiMu" data="1003">
    <div class="Zy_TItle"><i class="fl">1</i><div class="fontLabel"><p>中国的首都是哪里？</p></div></div>
    <ul class="Zy_ulTop">
      <li id-param="A"><span class="num_option" data="A">A</span><a>上海</a></li>
      <li id-param="B"><span class="num_option" data="B">B</span><a>北京</a></li>
    </ul>
    <input type="hidden" name="answertype1003" value="0"/>
  </div>
</form>"#;
        let parsed = parse_work(PAGE).expect("应能解析 .TiMu 客观题");
        assert_eq!(parsed.questions.len(), 1);
        let question = &parsed.questions[0];
        assert_eq!(question.kind, "single");
        assert_eq!(question.stem, "中国的首都是哪里？");
        assert_eq!(question.options.len(), 2);
        assert_eq!(question.options[1].label, "B");
        assert_eq!(question.options[1].text, "北京");
        assert_eq!(question.options[1].value, "B");
    }

    /// 逐题模板的填空题：按 answer{qid} 的输入框数量确定空数
    #[test]
    fn parses_blank_question_page() {
        let html = QUESTION_PAGE
            .replace(r#"value="4""#, r#"value="2""#)
            .replace(
                r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>介绍青签</p></div>"#,
                r#"<div class="ans-cc timuStyle fontLabel workWrap"><p>青签的产地是____，常见材质是____。</p></div>
  <input type="text" name="answer4060863161" value=""/>
  <input type="text" name="answer4060863162" value=""/>"#,
            );
        let page = parse_question_page(&html)
            .expect("解析不应失败")
            .expect("应识别为单题模板");
        assert_eq!(page.question.kind, "blank");
        assert_eq!(page.question.blanks, 2);
    }

    /// 页面上已填过答案时：要识别出来，并且旧值绝不能进 hidden（会被原样回放）
    #[test]
    fn detects_previous_answer_on_page() {
        let html = QUESTION_PAGE.replace(
            r#"name="answer406086316" value=''"#,
            r#"name="answer406086316" value='上一次的答案'"#,
        );
        let page = parse_question_page(&html)
            .expect("解析不应失败")
            .expect("应识别为单题模板");
        assert!(page.had_old_answer, "应识别出页面已有旧答案");
        assert!(
            page.hidden.get("answer406086316").is_none(),
            "旧答案不能进 hidden"
        );
    }

    #[test]
    fn question_url_carries_index_and_server_params() {
        let page = parse_question_page(QUESTION_PAGE)
            .expect("解析不应失败")
            .expect("应识别为单题模板");
        let url = question_url(
            &page,
            // 入口 URL 带 status/cpi/checkIntegrity；官方翻页请求里一个都不带，
            // 这里顺带锁死「不能把它们抄进翻页地址」
            "https://mooc1-api.chaoxing.com/mooc-ans/work/phone/doHomeWork?index=0&status=5&cpi=1&checkIntegrity=true",
            2,
            None,
        )
        .expect("应能拼出第 3 题地址");
        assert!(
            url.starts_with("https://mooc1-api.chaoxing.com/mooc-ans/work/phone/doHomeWork?"),
            "前缀应由 origin + _CP_ 拼成: {url}"
        );
        assert!(url.contains("workId=58215926"), "workId 必须带过去: {url}");
        assert!(
            url.contains("enc=fa747674650d606698211001a2a4a265"),
            "enc 必须带过去: {url}"
        );
        assert!(url.contains("index=2"), "index 决定下发第几题: {url}");
        assert!(
            url.contains("keyboardDisplayRequiresUserAction=1"),
            "官方翻页固定带这个参数: {url}"
        );
        for banned in ["status=", "cpi=", "checkIntegrity", "oldWorkId"] {
            assert!(!url.contains(banned), "翻页地址不能带 {banned}: {url}");
        }
    }

    /// 图片题的答案必须是合法 HTML，且正文要转义（否则 `<` 会把后端已有的标签截断）
    #[test]
    fn answer_html_escapes_text_and_appends_images() {
        let html = answer_html(
            "a<b\nc",
            &["https://x/1.png".to_string()],
            &["<iframe objectid=\"o\"></iframe>".to_string()],
        );
        assert!(html.contains("a&lt;b<br/>c"), "{html}");
        assert!(
            html.contains("<img class=\"ans-ued-img\" src=\"https://x/1.png\"/>"),
            "{html}"
        );
    }

    /// 总题数只出现在答题卡上（`1/4` 与 `共4题 第1题`），拿到它才能遍历
    #[test]
    fn total_questions_from_answer_card() {
        assert_eq!(total_questions(ANSWER_CARD).unwrap(), 4);
        assert!(total_questions("<html><body></body></html>").is_err());
    }

    /// 单题作业没有答题卡、没有上一题/下一题，总题数就是 1
    #[test]
    fn single_question_work_counts_one() {
        let html = r#"<div class="singleQuesId" data="406092224">
            <div class="ans-cc timuStyle fontLabel workWrap"></div>
        </div>"#;
        assert_eq!(total_questions(html).unwrap(), 1);

        // 有翻页入口就不能按单题处理：这时缺答题卡必须报错，不能猜 1
        let with_next = html.replace(
            "</div>",
            r#"<ul class="AnswerCard"><li>下一题</li></ul></div>"#,
        );
        assert!(total_questions(&with_next).is_err());
    }

    const ANSWER_CARD: &str = r#"
<ul class="AnswerCard">
  <li onclick="answerSheet();" class="spancard">
    <b aria-hidden="true">1/4</b>答题卡
    <span aria-label="共4题 第1题"></span>
  </li>
</ul>
"#;

    /// 封面页没有 <form>，答题页地址只在 jump() 的 JS 字面量里：
    /// 必须原样拼回「站点根 + _CP_ + 字面量」，enc 也要跟着带过去
    #[test]
    fn cover_page_jump_url_is_resolved() {
        let html = r#"
<script>
    _CP_ = "/mooc-ans";
    var ios_focus_problem="keyboardDisplayRequiresUserAction=1";
    function jump(){
        var url = location.origin + _CP_ + '/work/phone/doHomeWork?courseId=268699072&workId=58215926&workAnswerId=56468273&classId=158564760&enc=fa747674650d606698211001a2a4a265' + '&' + ios_focus_problem;
        processOpenUrl(url, "", 1);
    }
</script>
"#;
        let url = start_url_from_cover_page(
            html,
            "https://mooc1-api.chaoxing.com/mooc-ans/android/mtaskmsgspecial?taskrefId=58215926",
        )
        .expect("封面页应能解析出答题页地址");
        assert!(
            url.starts_with("https://mooc1-api.chaoxing.com/mooc-ans/work/phone/doHomeWork?"),
            "前缀应由 origin + _CP_ 拼成: {url}"
        );
        assert!(
            url.ends_with("&enc=fa747674650d606698211001a2a4a265"),
            "enc 必须原样带走: {url}"
        );
    }

    /// 没有作业时页面只有一个 `<p class="empty">暂无作业</p>`：
    /// 必须当成「0 条」而不是结构改版，否则每门没作业的课都会报错
    #[test]
    fn work_list_empty_template_is_empty_not_broken() {
        let document =
            Html::parse_document(r#"<div id="content"><p class="empty">暂无作业</p></div>"#);
        let cards = parse_work_list(&document).expect("空列表模板应识别为 0 条");
        assert!(cards.is_empty());
    }

    /// 列表页没有 `ul.nav` 说明是结构改版，必须与「这门课没有作业」区分开
    #[test]
    fn work_list_without_container_is_not_empty_list() {
        let document = Html::parse_document("<html><body><p>没有作业</p></body></html>");
        assert!(parse_work_list(&document).is_none());
    }

    /// tempSave 的方向最容易写反：暂存必须是 true、正式交卷才是 false
    #[test]
    fn submit_url_maps_tempsave_backwards() {
        let save = submit_url("https://mooc1-api.chaoxing.com", "/mooc-ans", false);
        assert!(
            save.contains("tempSave=true"),
            "暂存应为 tempSave=true: {save}"
        );
        let submit = submit_url("https://mooc1-api.chaoxing.com", "/mooc-ans", true);
        assert!(
            submit.contains("tempSave=false"),
            "交卷应为 tempSave=false: {submit}"
        );
    }

    /// 题面 prompt 是「每次请求都要付钱」的东西，也是客观题行为不变的锚点：
    /// 这里逐字锁死，任何改动都必须显式改这条断言。
    #[test]
    fn question_prompt_stable() {
        let question = WorkQuestion {
            qid: "1001".into(),
            index: 0,
            kind: "single".into(),
            type_code: 0,
            label: "单选题".into(),
            stem: "1+1=?".into(),
            options: vec![
                WorkOption {
                    label: "A".into(),
                    text: "2".into(),
                    value: "true".into(),
                    images: Vec::new(),
                },
                WorkOption {
                    label: "B".into(),
                    text: "3".into(),
                    value: "false".into(),
                    images: Vec::new(),
                },
            ],
            blanks: 0,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        };
        assert_eq!(
            question_prompt(&question),
            "【单选题】1+1=?\n选项：\nA. 2\nB. 3"
        );
    }

    /// 编程题的代码要原样进编辑器：围栏必须去掉，普通文本不能被改
    #[test]
    fn strips_code_fence_for_editor_questions() {
        let question = WorkQuestion {
            qid: "web3".into(),
            index: 2,
            kind: "code".into(),
            type_code: 5,
            label: "3.".into(),
            stem: "输入一个整数，输出它的绝对值".into(),
            options: Vec::new(),
            blanks: 0,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        };
        let fenced = "```c\n#include <stdio.h>\nint main(){return 0;}\n```";
        assert_eq!(
            certain(&question, fenced),
            "#include <stdio.h>\nint main(){return 0;}"
        );
        // 没有围栏时不改一个字（缩进、空行都属于源码）
        let plain = "#include <stdio.h>\n\nint main() {\n    return 0;\n}";
        assert_eq!(certain(&question, plain), plain);
        // 只有围栏等于没给代码
        assert!(normalize_answer(&question, "```c\n```").is_err());
    }

    /// 题干附件是「文件形式下发的题目」：文件名在 name/fileOriName，
    /// 下载凭 objectId，后缀决定能不能读。
    #[test]
    fn collects_file_attachments() {
        let html = Html::parse_document(
            r#"<div class="TiMu" data="406000001">
                <div class="Zy_TItle"><span class="fontLabel">简答题</span>请阅读附件后作答</div>
                <p class="attach">
                    <a href="/ueditorupload/read?objectId=oid123&fileOriName=%E9%A2%98%E7%9B%AE.docx"
                       name="题目.docx" type="docx">题目.docx</a>
                </p>
                <span class="attachNew">
                    <span data="oid456" name="实验说明.pdf" type="pdf"></span>
                </span>
                <iframe module="insertAttach" objectid="oid123" filename="题目.docx" filetype="docx"></iframe>
            </div>"#,
        );
        let block = html.select(&selector(".TiMu")).next().expect("缺少题块");
        let attachments = collect_attachments(
            &block,
            &selector("a[href]"),
            &selector(".attachNew span, .attachUrl span, .attachZT span"),
            &selector("iframe[module]"),
            "406000001",
            false,
        );

        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].object_id, "oid123");
        assert_eq!(attachments[0].name, "题目.docx");
        assert_eq!(attachments[0].suffix, "docx");
        assert!(
            attachments[0]
                .href
                .as_deref()
                .expect("缺少原始链接")
                .starts_with("/ueditorupload/read")
        );
        assert_eq!(attachments[1].object_id, "oid456");
        assert_eq!(attachments[1].name, "实验说明.pdf");
        assert_eq!(attachments[1].suffix, "pdf");
    }

    /// 单题模板把历史答案整段塞进 `value='…'`：答案正文里一个英文撇号就会
    /// 提前闭合属性，之后渲染出的「已提交附件」卡片会变成题目附件喂给模型。
    /// 附件收集必须在答案输入框处截断。
    #[test]
    fn stops_collecting_attachments_at_answer_field() {
        let html = Html::parse_document(
            r#"<div class="singleQuesId" data="406092224">
                <iframe module="insertAttach" objectid="oidDoc" filename="试题.docx" filetype="docx"></iframe>
                <input type="hidden" name="answer406092224" id="answerEditor"
                       value='<p>Cramér's V 0.31</p><iframe module="insertAttach" objectid="oidTmp" filename="tmp.docx" filetype="docx"></iframe>'>
            </div>"#,
        );
        let block = html
            .select(&selector("div.singleQuesId"))
            .next()
            .expect("缺少题块");
        let a_sel = selector("a[href]");
        let span_sel = selector(".attachNew span, .attachUrl span, .attachZT span");
        let iframe_sel = selector("iframe[module]");

        let stopped =
            collect_attachments(&block, &a_sel, &span_sel, &iframe_sel, "406092224", true);
        assert_eq!(stopped.len(), 1, "答案区的附件不该算题目材料");
        assert_eq!(stopped[0].object_id, "oidDoc");

        // 不截断时能看到两个：证明上面的结果确实来自边界，而不是解析漏了
        let all = collect_attachments(&block, &a_sel, &span_sel, &iframe_sel, "406092224", false);
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn decodes_file_oriname() {
        let href = "/ananas/status?objectId=abc&fileOriName=%E4%BA%BA%E5%B7%A5%E6%99%BA%E8%83%BD%E5%AF%BC%E8%AE%BA.docx";
        assert_eq!(
            query_value(href, "fileOriName").as_deref(),
            Some("人工智能导论.docx")
        );
        assert_eq!(query_value(href, "objectId").as_deref(), Some("abc"));
        assert_eq!(query_value(href, "missing"), None);
    }

    // ---- 判定链（计划 4.1）-------------------------------------------------
    //
    // 这一组用例守的是同一件事：**要么确定、要么留痕**。旧实现在这里
    // `letters.first()` 静默取第一个字母，于是「A 选项错误，正确答案是 C」
    // 被当成 A 交上去，而且算「成功」；多重歧义全被压成同一个 Err，上层只能
    // 重答，而重答几乎必然重现同样的歧义。下面每条 assert 都在钉这个边界。

    /// 构造一道选择题：`kind` 决定题型，`labels` 给出页面上的选项字母
    fn choice(kind: &str, labels: &str) -> WorkQuestion {
        WorkQuestion {
            qid: "q1".into(),
            index: 0,
            kind: kind.into(),
            type_code: match kind {
                "single" => 0,
                "multiple" => 1,
                "judge" => 3,
                "blank" => 4,
                _ => 5,
            },
            label: "1.".into(),
            stem: "题干".into(),
            options: labels
                .chars()
                .map(|label| WorkOption {
                    label: label.to_string(),
                    text: format!("选项{label}"),
                    value: label.to_string(),
                    images: Vec::new(),
                })
                .collect(),
            blanks: 1,
            images: Vec::new(),
            attachments: Vec::new(),
            course: None,
        }
    }

    /// 期望「确定」：返回值必须可以直接提交
    fn certain(question: &WorkQuestion, model: &str) -> String {
        match normalize_answer(question, model).expect("不应报错") {
            Normalized::Certain(value) => value,
            Normalized::Ambiguous { reason, .. } => {
                panic!("模型输出 {model:?} 应判确定，实际歧义：{reason}")
            }
        }
    }

    /// 期望「留痕」：不提交，但要带上原因
    fn ambiguous(question: &WorkQuestion, model: &str) -> String {
        match normalize_answer(question, model).expect("歧义不是错误") {
            Normalized::Ambiguous { reason, .. } => reason,
            Normalized::Certain(value) => {
                panic!("模型输出 {model:?} 应判歧义，实际给出 {value:?}")
            }
        }
    }

    /// 输出契约的四题型格式都必须写在常量里（deepseek.rs / cmd_rencaiya.rs 引用它）
    #[test]
    fn envelope_rules_cover_four_kinds() {
        for needle in [
            "<answer>A</answer>",
            "<answer>ABD</answer>",
            "<answer>甲|乙|丙</answer>",
            "不加标签",
        ] {
            assert!(
                ANSWER_ENVELOPE_RULES.contains(needle),
                "格式表缺少 {needle}"
            );
        }
    }

    /// 信封取值：最后一个闭合对 / 重复开标签归最内层 / 未闭合开标签留尾巴
    #[test]
    fn extracts_envelope_body() {
        assert_eq!(extract_envelope("想一下<answer>C</answer>"), Some("C"));
        assert_eq!(
            extract_envelope("<answer><answer>C</answer></answer>"),
            Some("C")
        );
        // 模型自查重写后，最终答案一定在最后
        assert_eq!(
            extract_envelope("<answer>A</answer><answer>C</answer>"),
            Some("C")
        );
        // 未闭合开标签：尾巴交给下游严格校验，不在这里猜
        assert_eq!(extract_envelope("答案<answer>C"), Some("C"));
        assert_eq!(extract_envelope("答案 C"), None);
        // `<answered>` 不是信封
        assert_eq!(extract_envelope("<answered>C</answered>"), None);
    }

    /// 单选：字母、明示标记、以及本次改造的核心用例
    #[test]
    fn single_choice_accepts_letters_and_markers() {
        let question = choice("single", "ABCD");
        for model in [
            "C",
            "选C",
            "选 C",
            "答案是：C",
            "正确答案为 C",
            "<answer>C</answer>",
        ] {
            assert_eq!(certain(&question, model), "C", "模型输出 {model:?} 应判 C");
        }
        // 旧实现：letters.first() → 'A'，静默把「C 才对」记成「选了 A」
        assert_eq!(certain(&question, "A 选项错误，正确答案是 C"), "C");
        assert_eq!(certain(&question, "A、B 都不对，选 C"), "C");
    }

    /// 歧义一律留痕，绝不猜
    #[test]
    fn ambiguous_answers_are_not_silently_guessed() {
        let single = choice("single", "ABCD");
        // 单选取到多个字母：不能取第一个
        assert!(ambiguous(&single, "AB").contains("无法确定取哪一个"));
        // 多处标记互相矛盾
        assert!(ambiguous(&single, "答案是 A，但正确答案是 C").contains("矛盾"));
        // 一个字母都没有
        assert!(ambiguous(&single, "都差不多").contains("找不到任何选项字母"));
        // 页面上不存在的选项
        assert!(ambiguous(&single, "答案是 E").contains("不存在"));

        let multiple = choice("multiple", "ABCD");
        // 多选题只给一个字母：数量不合法
        assert!(ambiguous(&multiple, "A").contains("至少 2 个"));
        assert_eq!(certain(&multiple, "ABD"), "ABD");
        assert_eq!(certain(&multiple, "AB"), "AB");
        // 顺序与重复由我们归一
        assert_eq!(certain(&multiple, "DBA"), "ABD");
        assert_eq!(certain(&multiple, "AAB"), "AB");
    }

    /// 信封优先于标签外的推理；未闭合的思考块整段丢弃
    #[test]
    fn envelope_wins_over_outside_reasoning() {
        let single = choice("single", "ABCD");
        assert_eq!(
            certain(&single, "<think>想 A 还是 B</think><answer>C</answer>"),
            "C"
        );
        // 标签外还有别的字母，不影响信封里的答案
        assert_eq!(certain(&single, "A 和 B 都像<answer>C</answer>"), "C");
        // 空信封 = 模型说「这里没答案」，不回退去用标签外的推理
        assert!(ambiguous(&single, "<answer></answer>").contains("找不到任何选项字母"));
        // 未闭合 think：被长度上限截断，后面全是推理，什么都不剩
        assert!(ambiguous(&single, "<think>想一下选A").contains("清洗后"));
        // ```answer 围栏也是外壳
        assert_eq!(certain(&single, "```answer\nC\n```"), "C");
        // 伪协议标记从标记处截断
        assert_eq!(certain(&single, "C<｜｜DSML｜｜ invoke>"), "C");
    }

    /// 填空：段数必须等于空数，不符只留痕不重答
    #[test]
    fn blank_counts_must_match() {
        let mut blank = choice("blank", "");
        blank.blanks = 2;
        assert_eq!(certain(&blank, "甲|乙"), "甲\n乙");
        assert_eq!(certain(&blank, "<answer>甲|乙</answer>"), "甲\n乙");
        assert_eq!(certain(&blank, "第1空：甲|第2空：乙"), "甲\n乙");
        // 2 空只给 1 段：不重答、也不按顺序硬塞
        assert!(ambiguous(&blank, "甲").contains("需要 2 空"));
        // 3 段给 2 空
        assert!(ambiguous(&blank, "甲|乙|丙").contains("给出 3 段"));
        // 一段都没有
        assert!(ambiguous(&blank, "<answer></answer>").contains("没有给出任何内容"));
    }

    /// 判断题：字母 → 该选项自己的 val-param；语义兜底；有选项却对不上就留痕
    #[test]
    fn judge_maps_to_option_submit_value() {
        let mut question = choice("judge", "");
        question.options = vec![
            WorkOption {
                label: "A".into(),
                text: "对".into(),
                value: "true".into(),
                images: Vec::new(),
            },
            WorkOption {
                label: "B".into(),
                text: "错".into(),
                value: "false".into(),
                images: Vec::new(),
            },
        ];
        assert_eq!(certain(&question, "A"), "true");
        assert_eq!(certain(&question, "B"), "false");
        assert_eq!(certain(&question, "对"), "true");
        assert_eq!(certain(&question, "错误"), "false");
        assert_eq!(certain(&question, "<answer>B</answer>"), "false");
        // 整串 true/false：不是候选字母，直接走语义
        assert_eq!(certain(&question, "true"), "true");
        assert!(ambiguous(&question, "嗯，这个嘛").contains("无法从回答里判定正误"));

        // 页面没下发选项：退回学习通标准值（历史行为，保留）
        let mut bare = choice("judge", "");
        bare.options.clear();
        assert_eq!(certain(&bare, "对"), "true");
        assert_eq!(certain(&bare, "错"), "false");

        // 有选项、但对/错语义匹配不上：写哪个值都是我们自己猜的
        let mut odd = choice("judge", "");
        odd.options = vec![
            WorkOption {
                label: "A".into(),
                text: "甲".into(),
                value: String::new(),
                images: Vec::new(),
            },
            WorkOption {
                label: "B".into(),
                text: "乙".into(),
                value: String::new(),
                images: Vec::new(),
            },
        ];
        assert!(ambiguous(&odd, "对").contains("没有对应的对/错选项"));
    }

    /// 主观题正文原样保留；清洗到空才是真错误
    #[test]
    fn subjective_text_is_kept_verbatim() {
        let essay = choice("essay", "");
        let text = "人工智能的三大流派：符号主义、连接主义、行为主义。";
        assert_eq!(certain(&essay, text), text);
        assert!(normalize_answer(&essay, "   ").is_err());
    }

    // ---- 复核候选（recheck 入口）-------------------------------------------
    //
    // `candidate_hint` 回答的是「模型本来想说什么」，与 `normalize_answer` 的
    // 「能不能提交」是两件事。下面第一条断言就是这条分界：单选出 `AB` 时
    // 判定链落 Ambiguous（不许猜），但复核候选必须原样给出 `AB`。

    /// 单选的候选提取：只要原文里有字母就交出去，哪怕判定链认为它歧义
    #[test]
    fn candidate_hint_keeps_every_single_choice_candidate() {
        let single = choice("single", "ABCD");
        // 复核的入口语义：单选题出现两个字母也要把两个都交出去
        assert_eq!(candidate_hint(&single, "AB").as_deref(), Some("AB"));
        // 旧缺陷那句：标记优先于字母汇聚，候选只能是 C 而不是 A
        assert_eq!(
            candidate_hint(&single, "A 选项错误，正确答案是 C").as_deref(),
            Some("C")
        );
        assert_eq!(
            candidate_hint(&single, "<think>想 A</think><answer>C</answer>").as_deref(),
            Some("C")
        );
        assert_eq!(candidate_hint(&single, "选 C").as_deref(), Some("C"));
        // 页面上不存在的选项照样交出去：候选不是判定
        assert_eq!(candidate_hint(&single, "答案是 F").as_deref(), Some("F"));
        // 提不出候选就不必复核
        assert_eq!(candidate_hint(&single, "都差不多"), None);
        assert_eq!(candidate_hint(&single, ""), None);
        assert_eq!(candidate_hint(&single, "<answer></answer>"), None);
    }

    /// 复核候选与判定链的分工：同一个 `AB`，一个交候选、一个判歧义
    #[test]
    fn candidate_hint_does_not_repeat_the_judgement() {
        let single = choice("single", "ABCD");
        assert_eq!(candidate_hint(&single, "AB").as_deref(), Some("AB"));
        assert!(ambiguous(&single, "AB").contains("无法确定取哪一个"));
        // 页面上不存在的 E：判定链报错、候选照给（复核正是要纠这种）
        assert!(ambiguous(&single, "答案是 E").contains("不存在"));
        assert_eq!(candidate_hint(&single, "答案是 E").as_deref(), Some("E"));
    }

    /// 多选与判断：多选去重升序，判断题字母优先、语义退对/错
    #[test]
    fn candidate_hint_for_multiple_and_judge() {
        let multiple = choice("multiple", "ABCD");
        assert_eq!(candidate_hint(&multiple, "DBA").as_deref(), Some("ABD"));
        assert_eq!(candidate_hint(&multiple, "A").as_deref(), Some("A"));
        assert_eq!(candidate_hint(&multiple, "AAB").as_deref(), Some("AB"));

        let judge = choice("judge", "AB");
        assert_eq!(candidate_hint(&judge, "A").as_deref(), Some("A"));
        assert_eq!(candidate_hint(&judge, "正确").as_deref(), Some("对"));
        assert_eq!(candidate_hint(&judge, "错误").as_deref(), Some("错"));
        assert_eq!(candidate_hint(&judge, "最对").as_deref(), Some("对"));
        assert_eq!(candidate_hint(&judge, "说不好"), None);
    }

    /// 填空：段数与空数无关，一律不裁剪（段数对不对是复核之后的事）
    #[test]
    fn candidate_hint_blank_never_trims_segments() {
        let mut blank = choice("blank", "");
        blank.blanks = 2;
        assert_eq!(
            candidate_hint(&blank, "<answer>甲|乙</answer>").as_deref(),
            Some("甲|乙")
        );
        // 2 空只给 1 段：判定链判歧义，候选照给
        assert_eq!(candidate_hint(&blank, "甲").as_deref(), Some("甲"));
        // 3 段给 2 空：也不裁剪
        assert_eq!(
            candidate_hint(&blank, "甲|乙|丙").as_deref(),
            Some("甲|乙|丙")
        );
        assert_eq!(candidate_hint(&blank, "   "), None);
    }

    /// 复核候选必须剥掉「第1空：」「答案：」这类脏前缀
    ///
    /// 终值本来就会被 `normalize_blank` 洗干净，但 `resolve_recheck` 的 `changed`
    /// 比较基准是 hint：hint 带脏前缀时，「其实没改」会被记成一次改判。
    #[test]
    fn candidate_hint_blank_strips_dirty_prefix() {
        let mut blank = choice("blank", "");
        blank.blanks = 2;
        assert_eq!(
            candidate_hint(&blank, "<answer>第1空：甲|第2空：乙</answer>").as_deref(),
            Some("甲|乙")
        );
        assert_eq!(candidate_hint(&blank, "答案：甲").as_deref(), Some("甲"));
        // 同一个脏输入，判定链的提交值也必须是剥干净的（两处同源）
        assert_eq!(certain(&blank, "<answer>第1空：甲|第2空：乙</answer>"), "甲\n乙");
    }

    /// `strip_blank_prefix` 是判定链与复核候选共用的唯一剥离实现
    #[test]
    fn strip_blank_prefix_is_shared_with_submit_value() {
        for (raw, want) in [
            ("第1空：甲", "甲"),
            ("第 2 空:乙", "乙"),
            ("答案：丙", "丙"),
            ("answer: 丁", "丁"),
            ("1、戊", "戊"),
            ("甲", "甲"),
        ] {
            assert_eq!(strip_blank_prefix(raw), want, "剥离 {raw:?}");
        }
    }

    /// 主观类：只给一小段原文当上下文，超长截断，不 panic
    #[test]
    fn candidate_hint_subjective_is_context_only() {
        let essay = choice("essay", "");
        assert_eq!(
            candidate_hint(&essay, "  人工智能分为弱人工智能与强人工智能。  ").as_deref(),
            Some("人工智能分为弱人工智能与强人工智能。")
        );
        let long = "很".repeat(60);
        assert_eq!(
            candidate_hint(&essay, &long).map(|hint| hint.chars().count()),
            Some(40)
        );
        assert_eq!(candidate_hint(&essay, "   "), None);
    }
}
