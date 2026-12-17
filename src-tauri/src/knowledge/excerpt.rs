use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LiteratureExcerpt {
    pub doc_id: String,
    pub title: String,
    pub authors: String,
    pub year: Option<i32>,
    pub venue: String,
    pub doi: String,
    pub source: String,
    pub chunk_id: String,
    pub section: String,
    pub page: Option<i64>,
    pub para_start: Option<i64>,
    pub para_end: Option<i64>,
    pub text: String,
    pub locator: String,
    pub citation_key: String,
    pub match_basis: String,
    pub score: f64,
}

pub fn citation_key(authors: &str, year: Option<i32>, title: &str, doc_id: &str) -> String {
    let author = authors
        .split([',', '，', ';'])
        .next()
        .unwrap_or("")
        .split_whitespace()
        .last()
        .unwrap_or("")
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .collect::<String>();
    let author = if author.is_empty() {
        "anon".to_string()
    } else {
        author.to_lowercase()
    };
    let year_part = year.map(|value| value.to_string()).unwrap_or_default();
    let word = title
        .split_whitespace()
        .find(|part| part.chars().any(|ch| ch.is_alphanumeric()))
        .unwrap_or("")
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_lowercase();
    let word = if word.is_empty() {
        doc_id
            .chars()
            .filter(|ch| ch.is_alphanumeric())
            .take(6)
            .collect::<String>()
            .to_lowercase()
    } else {
        word
    };
    format!("{author}{year_part}{word}")
}
