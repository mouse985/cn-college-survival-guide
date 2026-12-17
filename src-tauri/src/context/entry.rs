use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(transparent)]
pub struct EntryId(pub String);

impl EntryId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for EntryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for EntryId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    System,
    User,
    Assistant,
    ToolCall,
    ToolResult,
    Note,
    Summary,
    External,
}

impl EntryKind {
    pub fn role(self) -> RenderRole {
        match self {
            EntryKind::System | EntryKind::Note | EntryKind::Summary => RenderRole::System,
            EntryKind::User => RenderRole::User,
            EntryKind::Assistant | EntryKind::ToolCall => RenderRole::Assistant,
            EntryKind::ToolResult => RenderRole::Tool,
            EntryKind::External => RenderRole::User,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RenderRole {
    System,
    User,
    Assistant,
    Tool,
}

impl RenderRole {
    pub fn as_str(self) -> &'static str {
        match self {
            RenderRole::System => "system",
            RenderRole::User => "user",
            RenderRole::Assistant => "assistant",
            RenderRole::Tool => "tool",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct Tag(pub String);

impl Tag {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Tag {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl From<String> for Tag {
    fn from(value: String) -> Self {
        Self(value)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Scene,
    Machine,
    Model,
    Retrieval,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Part {
    Text(String),
    Reasoning(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        call_id: String,
        text: String,
    },
    Attachment {
        path: String,
        label: Option<String>,
    },
    Json(serde_json::Value),
    Meta {
        key: String,
        value: serde_json::Value,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Content {
    Text(String),
    Parts(Vec<Part>),
}

impl Content {
    pub fn text(value: impl Into<String>) -> Self {
        Content::Text(value.into())
    }

    pub fn parts(value: Vec<Part>) -> Self {
        Content::Parts(value)
    }

    pub fn plain_text(&self) -> String {
        match self {
            Content::Text(text) => text.clone(),
            Content::Parts(parts) => {
                let mut out = String::new();
                for part in parts {
                    let piece = match part {
                        Part::Text(text) | Part::Reasoning(text) => text.clone(),
                        Part::ToolCall {
                            name, arguments, ..
                        } => format!("{name}({arguments})"),
                        Part::ToolResult { text, .. } => text.clone(),
                        Part::Attachment { path, label } => match label {
                            Some(label) => format!("[{label}]({path})"),
                            None => path.clone(),
                        },
                        Part::Json(value) => value.to_string(),
                        Part::Meta { .. } => String::new(),
                    };
                    if !piece.is_empty() {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(&piece);
                    }
                }
                out
            }
        }
    }

    pub fn truncated_to(&self, keep_chars: usize) -> Content {
        match self {
            Content::Text(text) => Content::Text(clip_chars(text, keep_chars)),
            Content::Parts(parts) => Content::Parts(
                parts
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => Part::Text(clip_chars(text, keep_chars)),
                        Part::Reasoning(text) => Part::Reasoning(clip_chars(text, keep_chars)),
                        Part::ToolResult { call_id, text } => Part::ToolResult {
                            call_id: call_id.clone(),
                            text: clip_chars(text, keep_chars),
                        },
                        other => other.clone(),
                    })
                    .collect(),
            ),
        }
    }
}

pub fn clip_chars(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    let mut out: String = chars[..limit].iter().collect();
    out.push('…');
    out
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: EntryId,
    pub kind: EntryKind,
    pub role: RenderRole,
    pub content: Content,
    pub tags: Vec<Tag>,
    pub origin: Origin,
    pub created_seq: u64,
    pub tokens_est: usize,
}

impl Entry {
    pub fn has_tag(&self, tag: &Tag) -> bool {
        self.tags.iter().any(|item| item == tag)
    }

    pub fn has_tag_str(&self, tag: &str) -> bool {
        self.tags.iter().any(|item| item.0 == tag)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntryDraft {
    pub kind: EntryKind,
    pub role: RenderRole,
    pub content: Content,
    pub tags: Vec<Tag>,
    pub origin: Origin,
}

impl EntryDraft {
    pub fn text(kind: EntryKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            role: kind.role(),
            content: Content::text(text),
            tags: Vec::new(),
            origin: Origin::Scene,
        }
    }

    pub fn parts(kind: EntryKind, role: RenderRole, parts: Vec<Part>) -> Self {
        Self {
            kind,
            role,
            content: Content::parts(parts),
            tags: Vec::new(),
            origin: Origin::Scene,
        }
    }

    pub fn with_role(mut self, role: RenderRole) -> Self {
        self.role = role;
        self
    }

    pub fn with_tag(mut self, tag: impl Into<Tag>) -> Self {
        self.tags.push(tag.into());
        self
    }

    pub fn with_tags<I, T>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<Tag>,
    {
        self.tags.extend(tags.into_iter().map(Into::into));
        self
    }

    pub fn with_origin(mut self, origin: Origin) -> Self {
        self.origin = origin;
        self
    }
}
