//! rencaiya（网页通用）入口的主控适配
//!
//! 两件事都收在主控侧，输入口只做页面识别与写回：
//! 1. [`RenCaiYaProvisioner`]：把页面题块里的附件/题干图/选项图下载落盘，
//!    docx 抽正文补进题干，全部填进题目契约——「原始通道 → 主控」这一段；
//! 2. [`RenCaiYaBackend`]：题面从题目契约渲染（本地图片转多模态），
//!    做题智能体只接收完整信息、交回答案——「主控 → 做题」这一段。

#![allow(async_fn_in_trait)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use serde_json::{json, Value};

use crate::agent::{AgentAnswer, AnswerAgent, Ask, BatchAnswer, BatchItem};
use crate::agent_next::progress::ProgressSink;
use crate::api::client::ChaoxingClient;
use crate::control::ir::{Attachment, AttachmentKind, Media, QuestionIR};
use crate::control::provision::AttachmentProvisioner;
use crate::error::{AppError, Result};
use crate::site_detect::PageQuestion;
use std::sync::atomic::AtomicBool;

/// rencaiya 的附件供给器：页面附件下载落盘并填进题目契约
///
/// 下载走页面自己的登录态（WebView2 宿主取字节，CDN 混合内容拦不住宿主），
/// 与网页里点附件卡片同一条链路。登记按 qid 对齐，qid 的推导与
/// `cmd_rencaiya::web_question` 完全一致。
pub struct RenCaiYaProvisioner<'a> {
    app: &'a tauri::AppHandle,
    label: &'a str,
    client: &'a ChaoxingClient,
    pages: Mutex<HashMap<String, PageQuestion>>,
}

impl<'a> RenCaiYaProvisioner<'a> {
    pub fn new(app: &'a tauri::AppHandle, label: &'a str, client: &'a ChaoxingClient) -> Self {
        Self {
            app,
            label,
            client,
            pages: Mutex::new(HashMap::new()),
        }
    }

    /// 增量登记一道页面题（与 `web_question` 用同一个 qid 推导）
    pub fn add_page(&self, page: &PageQuestion, index: usize) {
        let qid = page_qid(page, index);
        self.pages
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(qid, page.clone());
    }
}

/// 页面题的 qid：DOM 自带 qid 优先，否则用卷内序号（与 web_question 一致）
fn page_qid(page: &PageQuestion, index: usize) -> String {
    if page.qid.is_empty() {
        format!("web{}", index + 1)
    } else {
        page.qid.clone()
    }
}

impl AttachmentProvisioner for RenCaiYaProvisioner<'_> {
    async fn provide(&self, question: &mut QuestionIR, task_dir: &Path) -> Result<()> {
        let Some(page) = self
            .pages
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&question.qid)
            .cloned()
        else {
            return Ok(());
        };
        if page.attachments.is_empty() && page.images.is_empty() {
            return Ok(());
        }

        let mut attachments = Vec::new();
        let mut media = Vec::new();
        let mut notes = String::new();
        let mut failures = Vec::new();
        {
            use std::fmt::Write as _;
            for (pos, item) in page.attachments.iter().enumerate() {
                match self.fetch_attachment(item, pos, task_dir).await {
                    Ok((attachment, note, media_urls)) => {
                        attachments.push(attachment);
                        notes.push_str(&note);
                        // docx 内嵌的公式/表格截图抽不进正文，转存成图片文件供多模态
                        for (k, data_url) in media_urls.iter().enumerate() {
                            match save_data_url(data_url, task_dir, &format!("{}-img{k}", pos + 1))
                            {
                                Ok(path) => media.push(Media {
                                    path,
                                    note: format!("附件{}内嵌图{}", pos + 1, k + 1),
                                }),
                                Err(error) => failures.push(format!("附件{}内嵌图：{error}", pos + 1)),
                            }
                        }
                    }
                    Err(error) => {
                        crate::diag::log(
                            "cert",
                            &format!("题 {} 附件「{}」供给失败：{error}", question.qid, item.name),
                        );
                        failures.push(format!("{}（{error}）", item.name));
                    }
                }
            }
            // 题干配图：页面 URL 下载落盘，转成本地媒体
            for (k, url) in page.images.iter().enumerate() {
                match self.fetch_image(url, task_dir, &format!("stem-img{}", k + 1)) {
                    Ok(path) => media.push(Media {
                        path,
                        note: format!("题干配图{}", k + 1),
                    }),
                    Err(error) => failures.push(format!("题干配图{}：{error}", k + 1)),
                }
            }
        }

        // 失败留痕：题面注明、置为不可批量；材料少了绝不静默
        if !failures.is_empty() {
            question.batchable = false;
            question
                .stem
                .push_str(&format!("\n[附件获取失败] {}", failures.join("；")));
        }
        if !notes.is_empty() {
            question.stem.push_str(&notes);
        }
        question.stem_media = media;
        question.attachments = attachments;
        Ok(())
    }
}

impl RenCaiYaProvisioner<'_> {
    /// 下载一份页面附件：objectId 走签名地址，href 直接按宿主取
    async fn fetch_attachment(
        &self,
        item: &crate::site_detect::PageAttachment,
        pos: usize,
        task_dir: &Path,
    ) -> Result<(Attachment, String, Vec<String>)> {
        use std::fmt::Write as _;
        let (bytes, real_name) = if !item.object_id.is_empty() {
            let (url, name) =
                crate::platform::page_resolve_attachment(self.app, self.label, &item.object_id)?;
            let bytes = self
                .client
                .get_file(&url, "https://mooc1-2.chaoxing.com/")
                .await?;
            (bytes, name)
        } else if let Some(href) = item.href.as_deref().filter(|h| !h.trim().is_empty()) {
            (crate::platform::page_fetch_bytes(self.app, self.label, href)?, String::new())
        } else {
            return Err(AppError::Api("页面附件既没有 objectId 也没有链接".into()));
        };

        let mut name = if item.name.trim().is_empty() {
            real_name
        } else {
            item.name.clone()
        };
        let suffix = if item.suffix.is_empty() {
            name.rsplit_once('.')
                .map(|(_, ext)| ext.to_lowercase())
                .unwrap_or_default()
        } else {
            item.suffix.to_lowercase()
        };
        let file_name = safe_file_name(&name, pos, &suffix);
        name = file_name.clone();
        let path = task_dir.join(&file_name);
        std::fs::write(&path, &bytes)
            .map_err(|e| AppError::Store(format!("保存附件失败: {e}")))?;
        crate::diag::log(
            "cert",
            &format!("题干附件 {name}（{} 字节）已保存到 {}", bytes.len(), path.display()),
        );

        let kind = if matches!(
            suffix.as_str(),
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp"
        ) {
            AttachmentKind::Image
        } else {
            AttachmentKind::from_name(&format!("a.{suffix}"))
        };
        let source = if item.object_id.is_empty() {
            item.href.clone().unwrap_or_default()
        } else {
            format!("objectId={}", item.object_id)
        };

        let mut note = String::new();
        let mut media_urls = Vec::new();
        if suffix == "docx" {
            match crate::api::doc::docx_text(&bytes) {
                Ok(body) => {
                    let _ = write!(note, "\n【题目附件 {name}】\n{body}\n");
                }
                Err(e) => {
                    let _ = write!(
                        note,
                        "\n【题目附件 {name}】正文读取失败（{e}），文件在 {}\n",
                        path.display()
                    );
                }
            }
            // docx 里的公式、表格截图抽不进正文，必须当图交给多模态
            match crate::api::doc::docx_images(&bytes) {
                Ok(inner) => media_urls = inner,
                Err(e) => {
                    crate::diag::log("cert", &format!("题干附件 {name} 内嵌图片提取失败：{e}"));
                }
            }
        } else if kind == AttachmentKind::Image {
            note.push_str(&format!(
                "\n【题目附件 {name}】已作为图片交给模型（本地 {}）\n",
                path.display()
            ));
        } else {
            let _ = write!(
                note,
                "\n【题目附件 {name}】文件已下载到本地：{}\n（需要数据时用这个路径读取，不要重新下载）\n",
                path.display()
            );
        }
        Ok((
            Attachment::new(name, path, kind, source),
            note,
            media_urls,
        ))
    }

    /// 下载一张页面图片，按扩展名落盘
    fn fetch_image(&self, url: &str, task_dir: &Path, stem: &str) -> Result<std::path::PathBuf> {
        let bytes = crate::platform::page_fetch_bytes(self.app, self.label, url)?;
        let ext = url
            .rsplit_once('.')
            .and_then(|(_, tail)| tail.split(['?', '&']).next())
            .map(|ext| ext.to_lowercase())
            .filter(|ext| matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp"))
            .unwrap_or_else(|| "png".to_string());
        let path = task_dir.join(format!("{stem}.{ext}"));
        std::fs::write(&path, &bytes)
            .map_err(|e| AppError::Store(format!("保存题干配图失败: {e}")))?;
        Ok(path)
    }
}

/// data URL（docx 内嵌图）转存成任务目录里的图片文件
fn save_data_url(data_url: &str, task_dir: &Path, stem: &str) -> Result<std::path::PathBuf> {
    let encoded = data_url
        .strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(";base64,"))
        .ok_or_else(|| AppError::Api("内嵌图不是 base64 data URL".into()))?;
    let (mime, payload) = encoded;
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| AppError::Api(format!("内嵌图解码失败: {e}")))?;
    let path = task_dir.join(format!("{stem}.{mime}"));
    std::fs::write(&path, &bytes)
        .map_err(|e| AppError::Store(format!("保存内嵌图失败: {e}")))?;
    Ok(path)
}

/// 附件名可能带路径分隔符或为空，落盘前收一下
fn safe_file_name(raw: &str, pos: usize, suffix: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let trimmed = cleaned.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if suffix.is_empty() {
        format!("附件{}", pos + 1)
    } else {
        format!("附件{}.{}", pos + 1, suffix)
    }
}

/// rencaiya 的做题后端：题面完全从题目契约渲染
///
/// 附件与配图已由供给器落盘，这里把本地图片转成多模态输入——
/// 做题智能体拿到的就是「完整信息」，不需要也不允许再碰任何原始通道。
pub struct RenCaiYaBackend<'a> {
    agent: &'a AnswerAgent,
}

impl<'a> RenCaiYaBackend<'a> {
    pub fn new(agent: &'a AnswerAgent) -> Self {
        Self { agent }
    }
}

impl crate::control::backend::SolveBackend for RenCaiYaBackend<'_> {
    async fn answer_batch(&self, items: &[BatchItem]) -> Result<Vec<BatchAnswer>> {
        self.agent.answer_batch(items).await
    }

    async fn answer(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
    ) -> Result<AgentAnswer> {
        self.agent.answer(ask, task_dir).await
    }

    async fn answer_instrumented(
        &self,
        _question: &QuestionIR,
        ask: Ask,
        task_dir: &Path,
        sink: &dyn ProgressSink,
        cancel: Option<&AtomicBool>,
        supervisor: Option<&crate::agent_next::supervisor::ControlSupervisor<'_>>,
    ) -> Result<AgentAnswer> {
        self.agent
            .answer_instrumented(ask, task_dir, sink, cancel, supervisor)
            .await
    }

    async fn content_for(&self, question: &QuestionIR, _task_dir: &Path) -> Result<Value> {
        let prompt = super::super::prompt::render_question(question);
        if question.stem_media.is_empty() {
            return Ok(Value::String(prompt));
        }
        let mut parts = vec![json!({"type": "text", "text": prompt})];
        for media in &question.stem_media {
            let bytes = std::fs::read(&media.path).map_err(|e| {
                AppError::Api(format!("题面配图读取失败（{}）: {e}", media.path.display()))
            })?;
            let ext = media
                .path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("png")
                .to_lowercase();
            let mime = if ext == "jpg" { "jpeg" } else { ext.as_str() };
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            parts.push(json!({
                "type": "image_url",
                "image_url": {"url": format!("data:image/{mime};base64,{encoded}")}
            }));
        }
        Ok(Value::Array(parts))
    }
}
