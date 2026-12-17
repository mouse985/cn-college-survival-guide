use crate::context::entry::{Content, Entry};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Budget {
    pub max_tokens: usize,
    pub overhead_tokens: usize,
    pub safety_ratio: f32,
}

impl Budget {
    pub fn limit(&self) -> usize {
        ((self.max_tokens as f32) * self.safety_ratio).floor() as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Usage {
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub cached_tokens: usize,
    pub total_tokens: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Calibration {
    ratio: Option<f64>,
}

impl Calibration {
    pub fn ratio(&self) -> Option<f64> {
        self.ratio
    }

    pub fn record(&mut self, usage: Usage, estimated: usize) {
        if estimated == 0 || usage.prompt_tokens == 0 {
            return;
        }
        self.ratio = Some(usage.prompt_tokens as f64 / estimated as f64);
    }

    pub fn apply(&self, estimated: usize) -> usize {
        match self.ratio {
            Some(ratio) => ((estimated as f64) * ratio).ceil() as usize,
            None => estimated,
        }
    }
}

pub fn estimate_text_tokens(text: &str) -> usize {
    let mut cjk = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    cjk + other.div_ceil(4)
}

pub fn estimate_content_tokens(content: &Content) -> usize {
    match content {
        Content::Text(text) => estimate_text_tokens(text),
        Content::Parts(parts) => {
            let mut total = 0usize;
            for part in parts {
                total += estimate_text_tokens(&part_text(part));
            }
            total
        }
    }
}

fn part_text(part: &crate::context::entry::Part) -> String {
    use crate::context::entry::Part;
    match part {
        Part::Text(text) | Part::Reasoning(text) => text.clone(),
        Part::ToolCall {
            name, arguments, ..
        } => format!("{name}{arguments}"),
        Part::ToolResult { text, .. } => text.clone(),
        Part::Attachment { path, label } => match label {
            Some(label) => format!("{label}{path}"),
            None => path.clone(),
        },
        Part::Json(value) => value.to_string(),
        Part::Meta { .. } => String::new(),
    }
}

pub fn estimate_entry_tokens(entry: &Entry) -> usize {
    estimate_content_tokens(&entry.content)
}

pub fn estimate_entries_tokens<'a, I>(entries: I) -> usize
where
    I: IntoIterator<Item = &'a Entry>,
{
    entries
        .into_iter()
        .map(estimate_entry_tokens)
        .sum::<usize>()
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
            | 0x3000..=0x303F
            | 0xFF00..=0xFFEF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_mixed_text() {
        assert_eq!(estimate_text_tokens("你好"), 2);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        assert_eq!(estimate_text_tokens("abcde"), 2);
        assert_eq!(estimate_text_tokens("你好 transformer"), 2 + 3);
    }

    #[test]
    fn calibration_scales_estimate() {
        let mut calib = Calibration::default();
        assert_eq!(calib.apply(100), 100);
        calib.record(
            Usage {
                prompt_tokens: 150,
                ..Usage::default()
            },
            100,
        );
        assert_eq!(calib.apply(100), 150);
    }

    #[test]
    fn budget_limit_applies_ratio() {
        let budget = Budget {
            max_tokens: 1000,
            overhead_tokens: 100,
            safety_ratio: 0.8,
        };
        assert_eq!(budget.limit(), 800);
    }
}
