//! 运行时向量符号：只在绘制时生成折线，不落 JSON/PNG，也不进光栅字库。

pub mod integral;
pub mod product;
pub mod radical;
pub mod rule;
pub mod sigma;

/// 一条 em 坐标折线；y 向上，基线为 0。
#[derive(Clone, Debug)]
pub struct Stroke {
    pub points: Vec<(f32, f32)>,
    pub width: f32,
    pub taper: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub advance: f32,
    pub height: f32,
    pub depth: f32,
}

pub fn has(ch: char) -> bool {
    matches!(ch, 'Σ' | '∑' | '∫' | '∬' | '∭' | '∮' | '∏' | '√')
}

/// 只有 Σ/∫/∏ 这类需要按原稿墨迹框缩放的大运算符；
/// 根号是普通字形，按自身字号和基线落笔，不能参与墨迹框拟合。
pub fn is_big_operator(ch: char) -> bool {
    matches!(ch, 'Σ' | '∑' | '∫' | '∬' | '∭' | '∮' | '∏')
}

pub fn metrics(ch: char) -> Option<Metrics> {
    match ch {
        'Σ' | '∑' => Some(sigma::metrics()),
        '∫' => Some(integral::metrics(1)),
        '∬' => Some(integral::metrics(2)),
        '∭' => Some(integral::metrics(3)),
        '∮' => Some(integral::metrics(4)),
        '∏' => Some(product::metrics()),
        '√' => Some(radical::metrics()),
        _ => None,
    }
}

pub fn strokes(ch: char) -> Option<Vec<Stroke>> {
    match ch {
        'Σ' | '∑' => Some(sigma::strokes()),
        '∫' => Some(integral::strokes(1)),
        '∬' => Some(integral::strokes(2)),
        '∭' => Some(integral::strokes(3)),
        '∮' => Some(integral::closed()),
        '∏' => Some(product::strokes()),
        '√' => Some(radical::strokes()),
        _ => None,
    }
}

pub fn rule_taper() -> f32 {
    rule::TAPER
}

pub fn bounds(strokes: &[Stroke]) -> Option<(f32, f32, f32, f32)> {
    let mut iter = strokes.iter().flat_map(|stroke| stroke.points.iter());
    let &(first_x, first_y) = iter.next()?;
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (first_x, first_x, first_y, first_y);
    for &(x, y) in iter {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    Some((min_x, max_x, min_y, max_y))
}
