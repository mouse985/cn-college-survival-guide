const PROTOCOL_MARKERS: [&str; 6] = [
    "｜｜dsml",
    "<|dsml|",
    "<acp tokens=",
    "<parameter name=",
    "</parameter>",
    "</acp>",
];

pub fn protocol_cut(text: &str) -> usize {
    let lower = text.to_ascii_lowercase();
    PROTOCOL_MARKERS
        .iter()
        .filter_map(|marker| lower.find(marker))
        .min()
        .unwrap_or(text.len())
}

fn trim_protocol_tail(text: &str) -> &str {
    text.trim_end_matches(|c: char| c == '<' || c == '/' || c.is_whitespace())
}

pub fn sanitize_research_text(text: &str) -> String {
    let cut = protocol_cut(text);
    trim_protocol_tail(&text[..cut]).to_string()
}

pub fn has_protocol_markup(text: &str) -> bool {
    protocol_cut(text) < text.len()
}

fn holdback_prefix(text: &str) -> &str {
    let mut seen = 0usize;
    for (idx, _) in text.char_indices().rev() {
        seen += 1;
        if seen >= 24 {
            return &text[..idx];
        }
    }
    ""
}

pub fn safe_stream_prefix(text: &str) -> &str {
    let cut = protocol_cut(text);
    if cut < text.len() {
        return trim_protocol_tail(&text[..cut]);
    }
    holdback_prefix(text)
}
