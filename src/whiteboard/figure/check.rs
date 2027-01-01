//! 自动检查一张图：重叠、文字装不下、连线穿过形状、印到纸上字有多大。结果是给 AI 看的英文句子，照着改了重画。

use crate::whiteboard::core::layout;
use crate::whiteboard::core::model::{Element, Form, Kind, Rect, Vec2, vec2};
use crate::whiteboard::core::{route, tex};
use crate::whiteboard::render::{self, formula};

use super::paper::{POINTS_PER_MM, Page, smallest_text};

/// 期刊单栏、双栏的宽度（Nature；IEEE 单栏 88.9 差不多、双栏 182），和图最高能排多高
pub const SINGLE_COLUMN: f32 = 89.;
pub const DOUBLE_COLUMN: f32 = 183.;
pub const IEEE_DOUBLE: f32 = 182.;
const PAGE_HEIGHT: f32 = 240.;
/// 印出来最小的字至少多少磅
pub const MIN_POINTS: f32 = 5.;
/// 图小的时候字不用再放大
const MAX_POINTS: f32 = 8.;
/// 挨着、压着一点点不算
const TOLERANCE: f32 = 1.;
/// 菱形、椭圆的外接框四角是空的，往里收外接框的这么多再比
const ROUND_INSET: f32 = 0.15;
/// 双层边框的形状比另一个大这么多倍才当作区室
const WALL_RATIO: f32 = 3.;
/// 一次最多报多少条，每条里的文字最多多少个字符
const MAX_ISSUES: usize = 20;
const MAX_NAME: usize = 24;

/// 一张图按某个宽度印出来的大小
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Print {
    pub width_mm: f32,
    pub height_mm: f32,
    /// 最小的字多少磅；图里没有字时没有
    pub smallest_text_pt: Option<f32>,
}

/// 元素在提示里怎么称呼：有字的用字，公式用源码，没字的用 id
pub(super) fn name(element: &Element) -> String {
    let words = formula::source(element).unwrap_or(&element.text);
    let text = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return format!("`{}`", element.id);
    }
    match text.char_indices().nth(MAX_NAME) {
        Some((end, _)) => format!("\"{}…\"", &text[..end]),
        None => format!("\"{text}\""),
    }
}

/// 看得见的那块地方（菱形、椭圆去掉外接框的空角），再往里收掉误差
fn solid_area(element: &Element) -> Rect {
    let area = element.aabb();
    let round = matches!(element.kind, Kind::Diamond | Kind::Ellipse);
    let inset = if round { area.w.min(area.h) * ROUND_INSET } else { 0. } + TOLERANCE;
    area.expanded(-inset)
}

/// 字写在哪里；没有字是 None
fn text_area(element: &Element) -> Option<Rect> {
    if element.text.trim().is_empty() || matches!(element.kind, Kind::Frame | Kind::Comment) {
        return None;
    }
    if element.kind == Kind::Text {
        return Some(element.aabb().expanded(-TOLERANCE));
    }
    let layout = layout::layout(element, render::measure);
    Some(layout::label_box(element, &layout, render::measure).expanded(-layout::LABEL_GAP - TOLERANCE))
}

fn same_group(a: &Element, b: &Element) -> bool {
    a.groups.iter().any(|group| b.groups.contains(group))
}

pub(super) fn is_membrane(element: &Element) -> bool {
    element.form() == Some(Form::Membrane)
}

/// 受体、通道本来就横在膜上：压着细胞膜、或者骑在有膜的区室边上，不算重叠，盖住字才算
fn straddles(outer: &Element, inner: &Element) -> bool {
    let size = |element: &Element| element.aabb().w * element.aabb().h;
    let walled = outer.form() == Some(Form::Walled) && size(outer) > size(inner) * WALL_RATIO;
    inner.kind.is_shape()
        && (is_membrane(outer) || walled && text_area(outer).is_none_or(|label| !label.intersects(inner.aabb())))
}

/// 图的问题，没有就是空的。图面和字都按画布坐标比，不受缩放影响。
pub fn issues(elements: &[&Element]) -> Vec<String> {
    let mut out = Vec::new();
    // 画框、手画的线不算障碍；图片算
    let solid: Vec<(&Element, Rect)> = elements
        .iter()
        .copied()
        .filter(|element| element.kind.is_shape() || matches!(element.kind, Kind::Text | Kind::Image | Kind::Sticky))
        .map(|element| (element, solid_area(element)))
        .collect();
    let labels: Vec<Option<Rect>> = solid.iter().map(|(element, _)| text_area(element)).collect();

    for (i, (a, area_a)) in solid.iter().enumerate() {
        for (j, (b, area_b)) in solid.iter().enumerate().skip(i + 1) {
            if !area_a.intersects(*area_b) || same_group(a, b) || straddles(a, b) || straddles(b, a) {
                continue;
            }
            // 一个整个在另一个里面：当作底板，只要没盖住底板上的字
            let inside = |outer: Rect, label: Option<Rect>, inner: Rect| {
                outer.expanded(TOLERANCE).contains_rect(inner) && label.is_none_or(|label| !label.intersects(inner))
            };
            if inside(*area_a, labels[i], *area_b) || inside(*area_b, labels[j], *area_a) {
                continue;
            }
            out.push(format!("{} and {} overlap.", name(a), name(b)));
        }
        if a.kind.is_container() && !a.text.trim().is_empty() && layout::needed_height(a, render::measure) > a.height + TOLERANCE {
            out.push(format!("The text of {} does not fit inside its shape; shorten it or break the line with <br/>.", name(a)));
        }
    }
    for frame in elements.iter().filter(|element| element.kind == Kind::Frame) {
        let border = frame.aabb();
        for (element, area) in &solid {
            if border.intersects(*area) && !border.expanded(TOLERANCE).contains_rect(*area) && !area.contains_rect(border) {
                out.push(format!("{} crosses the border of the group {}.", name(element), name(frame)));
            }
        }
    }

    let lines: Vec<(&Element, Option<Rect>)> =
        elements.iter().copied().filter(|element| element.kind.is_linear()).map(|line| (line, text_area(line))).collect();
    for (i, (line, label)) in lines.iter().enumerate() {
        let origin = vec2(line.x, line.y);
        let trace: Vec<Vec2> = line.trace().into_iter().map(|point| origin + point).collect();
        let (Some(first), Some(last)) = (trace.first().copied(), trace.last().copied()) else { continue };
        let ends = [&line.start_bind, &line.end_bind];
        let bound = |element: &Element| ends.iter().any(|bind| bind.as_ref().is_some_and(|bind| bind.id == element.id));
        let title = || if line.text.trim().is_empty() { connection(line, elements) } else { name(line) };
        for (element, area) in &solid {
            // 线头就在里面的是连着的、或者是垫在下面的底板
            if !bound(element) && !is_membrane(element) && !area.contains(first) && !area.contains(last) && route::blocked(&trace, &[*area]) {
                out.push(format!("The line {} passes through {}.", title(), name(element)));
            }
            // 在区域里面走的、连到里面的线，别从区域的名称上穿过去
            if !bound(element)
                && (area.contains(first) || area.contains(last))
                && let Some(words) = text_area(element)
                && route::blocked(&trace, &[words])
            {
                out.push(format!("The line {} passes through the name of {}.", title(), name(element)));
            }
            // 从区域外面连到里面的线，字压着区域的边很平常，不盖住区域的名称就行
            let enters = area.contains(first) != area.contains(last);
            let blocks = if enters { text_area(element) } else { Some(*area) };
            if let (Some(label), Some(blocks)) = (label, blocks)
                && label.intersects(blocks)
                && (enters || !area.contains_rect(*label))
            {
                out.push(format!("The label {} overlaps {}.", name(line), name(element)));
            }
        }
        for (other, other_label) in &lines[i + 1..] {
            if let (Some(a), Some(b)) = (label, other_label)
                && a.intersects(*b)
            {
                out.push(format!("The labels {} and {} overlap.", name(line), name(other)));
            }
        }
    }
    let raw = |element: &&&Element| tex::has_math(&element.text) || ["\\frac", "\\mathcal", "\\sqrt", "\\sum"].iter().any(|name| element.text.contains(name));
    if let Some(element) = elements.iter().find(raw) {
        out.push(format!(
            "{} shows LaTeX source as plain text. Formulas are typeset only in node labels written as `$…$` and must be valid LaTeX; elsewhere use Unicode characters (e.g. λ‖x‖²).",
            name(element)
        ));
    }
    if out.len() > MAX_ISSUES {
        let more = out.len() - MAX_ISSUES;
        out.truncate(MAX_ISSUES);
        out.push(format!("… and {more} more."));
    }
    out
}

/// 没写字的线用它连的两头来称呼
fn connection(line: &Element, elements: &[&Element]) -> String {
    let end = |bind: &Option<crate::whiteboard::core::model::Bind>| {
        bind.as_ref()
            .and_then(|bind| elements.iter().find(|element| element.id == bind.id))
            .map_or_else(|| "?".to_string(), |element| name(element))
    };
    if line.start_bind.is_none() && line.end_bind.is_none() {
        return name(line);
    }
    format!("{} → {}", end(&line.start_bind), end(&line.end_bind))
}

/// 整张图放在一个定了印刷宽度的画框里时，是哪个画框的宽度
pub fn page_width(elements: &[&Element]) -> Option<f32> {
    Page::of(elements, &[])?.width_mm
}

/// 整张图缩到 `column_mm` 宽、一页高以内，印出来多大、最小的字多大。图本来就小时不放大到撑满：
/// 最小的字有 [`MAX_POINTS`] 就够了。
/// 图放在定了印刷宽度的画框里时照画框算，不看 `column_mm`。空画布是 None。
pub fn print(elements: &[&Element], column_mm: f32) -> Option<Print> {
    let framed = Page::of(elements, &[]).filter(|page| page.width_mm.is_some());
    let area = match &framed {
        Some(page) => page.area,
        None => render::extent(elements.iter().copied())?,
    };
    let smallest = smallest_text(elements.iter().copied());
    let mut scale = (column_mm / area.w.max(1.)).min(PAGE_HEIGHT / area.h.max(1.));
    if let Some(mm) = framed.and_then(|page| page.width_mm) {
        scale = mm / area.w.max(1.);
    } else if let Some(size) = smallest {
        scale = scale.min(MAX_POINTS / POINTS_PER_MM / size.max(1.));
    }
    Some(Print {
        width_mm: area.w * scale,
        height_mm: area.h * scale,
        smallest_text_pt: smallest.map(|size| size * scale * POINTS_PER_MM),
    })
}

/// 放进 `column_mm` 宽的栏里字是不是太小，太小时说明该往哪边改。
pub fn print_issues(elements: &[&Element], column_mm: f32) -> Vec<String> {
    let framed = page_width(elements);
    let column_mm = framed.unwrap_or(column_mm);
    let Some(now) = print(elements, column_mm) else { return Vec::new() };
    let Some(points) = now.smallest_text_pt.filter(|points| *points < MIN_POINTS) else { return Vec::new() };
    let mut text = format!(
        "At a column width of {column_mm:.0} mm the smallest text is about {points:.1} pt; journals want at least {MIN_POINTS:.0} pt."
    );
    let too_tall = now.height_mm > PAGE_HEIGHT - 1.;
    text.push_str(if too_tall {
        " The figure is too tall for a page: lay it out left to right (`flowchart LR`) or split it."
    } else if now.width_mm > now.height_mm * 1.5 {
        " The figure is too wide: lay it out top-down (`flowchart TD`), break the chain into rows, or shorten the labels."
    } else {
        " Put fewer nodes side by side or shorten the labels."
    });
    if !too_tall
        && framed.is_none()
        && column_mm < DOUBLE_COLUMN
        && let Some(points) = print(elements, DOUBLE_COLUMN).and_then(|print| print.smallest_text_pt)
    {
        text.push_str(&format!(" At double-column width ({DOUBLE_COLUMN:.0} mm) it would be about {points:.1} pt."));
    }
    vec![text]
}
