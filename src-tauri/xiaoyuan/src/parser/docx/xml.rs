//! 极简 XML 树：docx 的 document.xml 嵌套很深（段落 → run → 公式 → 上下标），
//! 流式状态机写起来分支太多，这里一次性建成带限定名的节点树，README 里所有的
//! `w:` / `m:` 前缀原样保留，读取代码按前缀直接匹配。

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

use crate::{Error, Result};

#[derive(Clone, Debug, Default)]
pub struct XNode {
    /// 带前缀的限定名，例如 `w:p`、`m:f`。
    pub name: String,
    pub attrs: Vec<(String, String)>,
    /// 直接子元素（不含孙子）。
    pub children: Vec<XNode>,
    /// 直接文本（仅叶子节点有意义）。
    pub text: String,
}

impl XNode {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&XNode> {
        self.children.iter().find(|node| node.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XNode> {
        self.children.iter().filter(move |node| node.name == name)
    }

    /// 去掉前缀后的本地名：`w:p` → `p`。OMML 里同一元素可能出现在不同前缀下，
    /// 排版时只关心本地名。
    pub fn local(&self) -> &str {
        self.name
            .split_once(':')
            .map(|(_, local)| local)
            .unwrap_or(&self.name)
    }
}

/// 读取整段 XML。错误一律带位置，不做容错跳过。
pub fn parse(xml: &str) -> Result<XNode> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut stack: Vec<XNode> = vec![XNode {
        name: "#root".to_owned(),
        ..Default::default()
    }];

    loop {
        let event = reader
            .read_event()
            .map_err(|error| Error::Parse(format!("XML 解析失败: {error}")))?;
        match event {
            Event::Start(start) => {
                let node = node_from_start(&start)?;
                stack.push(node);
            }
            Event::Empty(start) => {
                let node = node_from_start(&start)?;
                stack
                    .last_mut()
                    .expect("栈底始终存在")
                    .children
                    .push(node);
            }
            Event::End(_) => {
                if stack.len() <= 1 {
                    return Err(Error::Parse("XML 标签不配对".to_owned()));
                }
                let node = stack.pop().expect("栈非空");
                stack
                    .last_mut()
                    .expect("栈底始终存在")
                    .children
                    .push(node);
            }
            Event::Text(text) => {
                let decoded = text
                    .decode()
                    .map_err(|error| Error::Parse(format!("XML 文本解码失败: {error}")))?;
                let unescaped = quick_xml::escape::unescape(&decoded)
                    .map_err(|error| Error::Parse(format!("XML 实体解码失败: {error}")))?;
                stack
                    .last_mut()
                    .expect("栈底始终存在")
                    .text
                    .push_str(&unescaped);
            }
            Event::CData(data) => {
                let decoded = data
                    .decode()
                    .map_err(|error| Error::Parse(format!("XML CDATA 解码失败: {error}")))?;
                stack
                    .last_mut()
                    .expect("栈底始终存在")
                    .text
                    .push_str(&decoded);
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if stack.len() != 1 {
        return Err(Error::Parse(format!(
            "XML 未闭合：还有 {} 层元素",
            stack.len() - 1
        )));
    }
    Ok(stack.pop().expect("栈底存在"))
}

fn node_from_start(start: &BytesStart<'_>) -> Result<XNode> {
    let name = String::from_utf8_lossy(start.name().as_ref()).to_string();
    let mut attrs = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute
            .map_err(|error| Error::Parse(format!("XML 属性解析失败: {error}")))?;
        let key = String::from_utf8_lossy(attribute.key.as_ref()).to_string();
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|error| Error::Parse(format!("XML 属性解码失败: {error}")))?
            .into_owned();
        attrs.push((key, value));
    }
    Ok(XNode {
        name,
        attrs,
        children: Vec::new(),
        text: String::new(),
    })
}
