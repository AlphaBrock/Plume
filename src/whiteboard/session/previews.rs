//! 样式面板上的选项预览：`assets/icons/board/` 里的单色 SVG，编进程序，画的时候再上色。

use std::borrow::Cow;

use crate::whiteboard::core::model::Head;

/// 资源路径的前缀，和 gpui-kit 自带图标的 `icons/` 分开
const ROOT: &str = "board/";
/// 起点的端点预览是终点那张左右翻过来的
const FLIPPED: &str = "start-";

pub(super) const CHECKER: &str = "board/checker.svg";
/// 多选时几个元素不一样：一条斜杠
pub(super) const MIXED: &str = "board/mixed.svg";

macro_rules! previews {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../../assets/icons/board/", $name, ".svg")))),*]
    };
}

const PREVIEWS: &[(&str, &str)] = previews![
    "fill-hachure",
    "fill-cross",
    "fill-solid",
    "width-1",
    "width-2",
    "width-4",
    "dash-solid",
    "dash-dashed",
    "dash-dotted",
    "rough-0",
    "rough-1",
    "rough-2",
    "rough-line-0",
    "rough-line-1",
    "rough-line-2",
    "edge-sharp",
    "edge-round",
    "arrow-straight",
    "arrow-curve",
    "arrow-elbow",
    "font-hand",
    "layer-back",
    "layer-backward",
    "layer-forward",
    "layer-front",
    "head-none",
    "head-arrow",
    "head-bar",
    "head-triangle",
    "head-triangle_outline",
    "head-circle",
    "head-circle_outline",
    "head-diamond",
    "head-diamond_outline",
    "head-cardinality_one",
    "head-cardinality_many",
    "head-cardinality_one_or_many",
    "head-cardinality_exactly_one",
    "head-cardinality_zero_or_one",
    "head-cardinality_zero_or_many",
    "checker",
    "mixed",
];

/// 端点预览的路径：end 是终点，朝右；起点朝左。
pub(super) fn head(head: Option<Head>, end: bool) -> String {
    let flipped = if end { "" } else { FLIPPED };
    format!("{ROOT}{flipped}head-{}.svg", head.map_or("none", Head::name))
}

/// 按路径取预览，不是预览的路径给 None。
pub fn load(path: &str) -> Option<Cow<'static, [u8]>> {
    let name = path.strip_prefix(ROOT)?.strip_suffix(".svg")?;
    let find = |name: &str| PREVIEWS.iter().find(|(known, _)| *known == name).map(|(_, svg)| *svg);
    match name.strip_prefix(FLIPPED) {
        Some(name) => {
            let svg = find(name)?;
            let flipped = svg
                .replacen('>', r#"><g transform="matrix(-1 0 0 1 20 0)">"#, 1)
                .replace("</svg>", "</g></svg>");
            Some(Cow::Owned(flipped.into_bytes()))
        }
        None => Some(Cow::Borrowed(find(name)?.as_bytes())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 画成 20×20 的位图，返回左半边和右半边各有多少墨。
    fn ink(path: &str) -> (usize, usize) {
        let bytes = load(path).unwrap_or_else(|| panic!("{path}"));
        let tree = resvg::usvg::Tree::from_data(&bytes, &Default::default()).unwrap_or_else(|error| panic!("{path}: {error}"));
        let mut pixmap = resvg::tiny_skia::Pixmap::new(20, 20).unwrap();
        resvg::render(&tree, Default::default(), &mut pixmap.as_mut());
        let inked = |from: u32, to: u32| {
            (0..20).flat_map(|y| (from..to).map(move |x| (x, y))).filter(|(x, y)| pixmap.pixel(*x, *y).unwrap().alpha() > 100).count()
        };
        (inked(0, 10), inked(10, 20))
    }

    #[test]
    fn every_preview_draws_something() {
        for (name, _) in PREVIEWS {
            let (left, right) = ink(&format!("{ROOT}{name}.svg"));
            assert!(left + right > 8, "{name}: {left} {right}");
        }
        assert!(load("board/nothing.svg").is_none());
        assert!(load("icons/x.svg").is_none());
    }

    #[test]
    fn every_head_has_a_preview_for_both_ends() {
        for option in std::iter::once(None).chain(Head::ALL.into_iter().map(Some)) {
            let (end, start) = (ink(&head(option, true)), ink(&head(option, false)));
            assert!(start.0.abs_diff(end.1) <= 2 && start.1.abs_diff(end.0) <= 2, "{option:?}: {end:?} {start:?}");
        }
        // 箭头在哪一头，哪一头的墨就多
        let (left, right) = ink(&head(Some(Head::Triangle), false));
        assert!(left > right, "{left} {right}");
    }

    /// 墨迹的左、上、右、下，单位是预览图的 1/20。
    fn ink_box(svg: &str) -> [f32; 4] {
        const DETAIL: f32 = 10.;
        let tree = resvg::usvg::Tree::from_str(svg, &Default::default()).unwrap();
        let mut pixmap = resvg::tiny_skia::Pixmap::new(200, 200).unwrap();
        resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(DETAIL, DETAIL), &mut pixmap.as_mut());
        let inked = (0..200).flat_map(|y| (0..200).map(move |x| (x, y))).filter(|(x, y)| pixmap.pixel(*x, *y).unwrap().alpha() > 60);
        let [left, top, right, bottom] = inked.fold([200, 200, 0, 0], |[left, top, right, bottom], (x, y)| {
            [left.min(x), top.min(y), right.max(x + 1), bottom.max(y + 1)]
        });
        [left, top, right, bottom].map(|edge| edge as f32 / DETAIL)
    }

    #[test]
    fn previews_look_the_same_size_and_sit_in_the_middle() {
        // 方框一样大，里面的图也要一样大，不然一排看下来忽大忽小
        for (name, svg) in PREVIEWS.iter().filter(|(name, _)| !matches!(*name, "checker" | "mixed")) {
            let [left, top, right, bottom] = ink_box(svg);
            let longest = (right - left).max(bottom - top);
            assert!((14.5..=17.).contains(&longest), "{name}: {longest}");
            let (across, down) = ((left + right) / 2. - 10., (top + bottom) / 2. - 10.);
            assert!(across.abs() <= 0.3 && down.abs() <= 0.3, "{name}: {across} {down}");
        }
    }
}
