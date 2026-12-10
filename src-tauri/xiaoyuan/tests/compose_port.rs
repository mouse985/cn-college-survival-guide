//! 验证「Rust 移植的笔画拼装」：挑一个不在字形缓存里的汉字，现场合成。

use std::path::PathBuf;

use xiaoyuan::converter::glyph::compose::Composer;

#[test]
fn compose_char_missing_from_cache() {
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../data/xiaoyuan");
    let mut composer = Composer::new(
        &data.join("ai-strokes.json"),
        &data.join("strokes"),
        data.join("skeleton"),
    )
    .expect("加载笔画库/骨架失败");

    // 「丁」在骨架数据里存在、但实验稿的字形缓存里没有，必然走拼装路径
    let alpha = composer.compose('丁').expect("合成失败");
    let ink = alpha.iter().filter(|value| **value > 128).count();
    let peak = alpha.iter().copied().max().unwrap_or(0);
    println!("丁 ink>128={ink} peak={peak}");
    assert!(ink > 200, "合成墨量过少: {ink}");
    assert!(peak > 200, "合成墨色过淡: {peak}");
}
