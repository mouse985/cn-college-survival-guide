/// 按 UTF-16 码元截取前缀，绝不截断代理对（与 billion-context `truncate.ts` 一致）。
pub fn clamp_prefix(text: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let width = ch.len_utf16();
        if units + width > max_units {
            break;
        }
        out.push(ch);
        units += width;
    }
    out
}

/// 取 `[start, end)` 的 UTF-16 窗口，两端都避开代理对。
pub fn clamp_window(text: &str, start: usize, end: usize) -> String {
    let total = text.encode_utf16().count();
    let mut from = start.min(total);
    let mut to = end.min(total).max(from);
    let ranges: Vec<(usize, usize, char)> = {
        let mut units = 0usize;
        let mut ranges = Vec::new();
        for ch in text.chars() {
            let width = ch.len_utf16();
            ranges.push((units, units + width, ch));
            units += width;
        }
        ranges
    };
    for (low, high, _) in &ranges {
        if *low < from && from < *high {
            from = *high;
        }
        if *low < to && to < *high {
            to = *low;
        }
    }
    if to <= from {
        return String::new();
    }
    ranges
        .into_iter()
        .filter(|(low, high, _)| *low >= from && *high <= to)
        .map(|(_, _, ch)| ch)
        .collect()
}

/// Rust 的 `String` 本身就是合法 UTF-8，不可能含孤立 UTF-16 代理；
/// 保留该原语以对应原版出站前的最终清洗语义。
pub fn scrub_lone_surrogates(text: &str) -> String {
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_prefix_never_splits_astral_char() {
        let text = "a😀b";
        assert_eq!(clamp_prefix(text, 1), "a");
        assert_eq!(clamp_prefix(text, 2), "a");
        assert_eq!(clamp_prefix(text, 3), "a😀");
        assert_eq!(clamp_prefix(text, 4), "a😀b");
    }

    #[test]
    fn clamp_window_snaps_to_char_boundaries() {
        let text = "a😀bc";
        assert_eq!(clamp_window(text, 1, 3), "😀");
        assert_eq!(clamp_window(text, 2, 5), "bc");
        assert_eq!(clamp_window(text, 0, 10), "a😀bc");
    }
}
