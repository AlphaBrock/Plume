//! 导出 SVG。路径和画面用的是同一份（rough.rs），图片嵌在文件里。
//! 文字先写成 <text>，存文件前再由 outlined 换成路径，这样没装手写体的电脑上看到的也是手写体。

use std::fmt::Write;

use tiny_skia::{Path, PathSegment};

use crate::whiteboard::core::layout::{self, Measure};
use crate::whiteboard::core::model::{Color, Element, Font, Kind, Rect, vec2};
use crate::whiteboard::render::picture;
use crate::whiteboard::platform;
use crate::whiteboard::render::{CANVAS_BACKGROUND, export_area};
use crate::whiteboard::render::rough::{self, Op};

/// 笔画的圆头圆角和画面一致
const STROKE_ATTRIBUTES: &str = r#"fill="none" stroke-linecap="round" stroke-linejoin="round""#;
/// 便签上的日期比正文淡，和画面一致
const DATE_OPACITY: &str = "0.55";

/// 手写体在前，没有它时退回界面字体。
/// 连线文字遮罩比线和文字合起来的范围再大一圈，线的粗细和箭头不会被切掉
const LABEL_MASK_MARGIN: f32 = 40.;

fn family(font: Font) -> String {
    match font {
        Font::Hand => format!("{}, {}", platform::HAND_FONT, platform::UI_FONT),
        Font::Normal => platform::UI_FONT.to_string(),
    }
}

fn number(value: f32) -> String {
    // 两位小数足够，文件能小不少
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() || text == "-0" { "0".into() } else { text.into() }
}

pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            // XML 里不许出现别的控制字符（从 Word 粘来的软换行就是一个），留着整张图都打不开
            _ if character.is_control() && !matches!(character, '\t' | '\n' | '\r') => {}
            _ => escaped.push(character),
        }
    }
    escaped
}

fn path_data(path: &Path) -> String {
    let mut data = String::new();
    for segment in path.segments() {
        let _ = match segment {
            PathSegment::MoveTo(point) => write!(data, "M{} {}", number(point.x), number(point.y)),
            PathSegment::LineTo(point) => write!(data, "L{} {}", number(point.x), number(point.y)),
            PathSegment::QuadTo(control, point) => {
                write!(data, "Q{} {} {} {}", number(control.x), number(control.y), number(point.x), number(point.y))
            }
            PathSegment::CubicTo(first, second, point) => write!(
                data,
                "C{} {} {} {} {} {}",
                number(first.x),
                number(first.y),
                number(second.x),
                number(second.y),
                number(point.x),
                number(point.y)
            ),
            PathSegment::Close => write!(data, "Z"),
        };
    }
    data
}

fn element_markup(element: &Element, measure: Measure, output: &mut String) {
    let bounds = element.bounds();
    let pivot = bounds.center() - vec2(element.x, element.y);
    let mut transform = format!("translate({} {})", number(element.x), number(element.y));
    if element.angle != 0. {
        let _ = write!(transform, " rotate({} {} {})", number(element.angle.to_degrees()), number(pivot.x), number(pivot.y));
    }
    let _ = write!(output, r#"<g transform="{transform}""#);
    if element.style.opacity < 100 {
        let _ = write!(output, r#" opacity="{}""#, number(element.style.opacity as f32 / 100.));
    }
    output.push('>');
    // 连线上写了字：线在字那里断开，用遮罩把那一块挖掉
    let labelled = element.kind.is_linear() && !element.text.is_empty();
    if labelled {
        let area = layout::label_box(element, &layout::layout(element, measure), measure);
        let around = bounds.union(area).expanded(LABEL_MASK_MARGIN);
        let local = |x: f32, y: f32| (number(x - element.x), number(y - element.y));
        let ((ax, ay), (lx, ly)) = (local(around.x, around.y), local(area.x, area.y));
        let id = escape(&element.id);
        // 遮罩的范围要写明：不写时按整张图的宽高从原点往外算 10%，这里的原点是线的起点，
        // 往上、往左走得远的线会被切掉一截
        let _ = write!(
            output,
            r#"<mask id="label-{id}" maskUnits="userSpaceOnUse" x="{ax}" y="{ay}" width="{wide}" height="{tall}"><rect x="{ax}" y="{ay}" width="{wide}" height="{tall}" fill="white"/><rect x="{lx}" y="{ly}" width="{}" height="{}" fill="black"/></mask><g mask="url(#label-{id})">"#,
            number(area.w),
            number(area.h),
            wide = number(around.w),
            tall = number(around.h)
        );
    }
    for op in rough::ops(element) {
        let _ = match op {
            Op::Fill { path, color, alpha } => {
                let opacity = if alpha < 1. { format!(r#" fill-opacity="{}""#, number(alpha)) } else { String::new() };
                write!(output, r#"<path d="{}" fill="{}"{opacity}/>"#, path_data(&path), color.hex())
            }
            Op::Shadow { path, alpha } => {
                write!(output, r#"<path d="{}" fill-opacity="{}"/>"#, path_data(&path), number(alpha))
            }
            Op::Paper { path, color, height, light } => {
                let id = escape(&element.id);
                let _ = write!(
                    output,
                    r#"<linearGradient id="paper-{id}" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="0" y2="{}">"#,
                    number(height)
                );
                for (at, amount) in light {
                    let color = rough::shaded(color, amount).hex();
                    let _ = write!(output, r#"<stop offset="{}" stop-color="{color}"/>"#, number(at));
                }
                write!(output, r#"</linearGradient><path d="{}" fill="url(#paper-{id})"/>"#, path_data(&path))
            }
            Op::Stroke { path, color, width, dash } => {
                let dash = dash.map_or(String::new(), |(on, off)| {
                    format!(r#" stroke-dasharray="{} {}""#, number(on), number(off))
                });
                write!(
                    output,
                    r#"<path d="{}" stroke="{}" stroke-width="{}"{dash} {STROKE_ATTRIBUTES}/>"#,
                    path_data(&path),
                    color.hex(),
                    number(width)
                )
            }
        };
    }
    if labelled {
        output.push_str("</g>");
    }
    if let (Kind::Image, Some(picture)) = (element.kind, &element.picture) {
        let (width, height) = (number(element.width), number(element.height));
        let turned = element.flip != (false, false);
        if turned {
            let side = |flipped: bool, extent: &str| if flipped { (extent.to_string(), -1) } else { ("0".into(), 1) };
            let ((left, across), (top, down)) = (side(element.flip.0, &width), side(element.flip.1, &height));
            let _ = write!(output, r#"<g transform="translate({left} {top}) scale({across} {down})">"#);
        }
        let href = picture::data_url(picture);
        match element.crop {
            // 外面套一层小窗口，只露出裁剪后的那一块
            Some(crop) => {
                let (w, h) = (element.width / crop.w, element.height / crop.h);
                let _ = write!(
                    output,
                    r#"<svg width="{width}" height="{height}"><image x="{}" y="{}" width="{}" height="{}" preserveAspectRatio="none" href="{href}"/></svg>"#,
                    number(-crop.x * w),
                    number(-crop.y * h),
                    number(w),
                    number(h)
                );
            }
            None => {
                let _ = write!(output, r#"<image width="{width}" height="{height}" preserveAspectRatio="none" href="{href}"/>"#);
            }
        }
        if turned {
            output.push_str("</g>");
        }
    }
    // 评论的内容在卡片里，卡片不进导出的图
    if !element.text.is_empty() && !matches!(element.kind, Kind::Image | Kind::Comment) {
        let layout = layout::layout(element, measure);
        let _ = write!(
            output,
            r#"<text font-family="{}, sans-serif" font-size="{}" fill="{}" dominant-baseline="central" xml:space="preserve">"#,
            family(layout.font),
            number(layout.font_size),
            layout.color.hex()
        );
        for line in &layout.lines {
            let content = element.text[line.range.clone()].trim_end();
            if content.is_empty() {
                continue;
            }
            let _ = write!(
                output,
                r#"<tspan x="{}" y="{}">{}</tspan>"#,
                number(line.origin.x),
                number(line.origin.y + layout.line_height / 2.),
                escape(content)
            );
        }
        output.push_str("</text>");
    }
    if let (Kind::Sticky, Some(origin)) = (element.kind, layout::date_origin(element, measure)) {
        let font = element.style.font;
        let height = measure(&element.date, layout::DATE_SIZE, font).1;
        let _ = write!(
            output,
            r#"<text font-family="{}, sans-serif" font-size="{}" fill="{}" fill-opacity="{DATE_OPACITY}" dominant-baseline="central" x="{}" y="{}">{}</text>"#,
            family(font),
            number(layout::DATE_SIZE),
            element.style.stroke.hex(),
            number(origin.x),
            number(origin.y + height / 2.),
            escape(&element.date)
        );
    }
    output.push_str("</g>");
}

/// 把 SVG 里的文字换成路径。手写体只在这个程序里有，不换的话别的电脑上会显示成系统字体。
/// 解析不了时原样返回。
pub fn outlined(svg: &str) -> String {
    match picture::parse_svg(svg.as_bytes()) {
        Some(tree) => tree.to_string(&resvg::usvg::WriteOptions::default()),
        None => svg.to_string(),
    }
}

/// 把整张图的宽高改写成毫米，画面内容不变。没写 viewBox 的补上，否则内容不会跟着缩放。
pub fn sized(svg: &str, (width, height): (f32, f32)) -> String {
    let Some(start) = svg.find("<svg") else { return svg.to_string() };
    let Some(end) = svg[start..].find('>').map(|end| start + end) else { return svg.to_string() };
    let tag = &svg[start..end];
    let read = |name: &str| {
        let from = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        Some((from, from + tag[from..].find('"')?))
    };
    let (Some(wide), Some(tall)) = (read("width"), read("height")) else { return svg.to_string() };
    let mut edits = vec![(wide, format!("{}mm", number(width))), (tall, format!("{}mm", number(height)))];
    edits.sort_by_key(|edit| edit.0.0);
    let view_box = match read("viewBox") {
        Some(_) => String::new(),
        None => format!(r#" viewBox="0 0 {} {}""#, &tag[wide.0..wide.1], &tag[tall.0..tall.1]),
    };
    let mut changed = tag.to_string();
    for ((from, to), text) in edits.into_iter().rev() {
        changed.replace_range(from..to, &text);
    }
    changed.insert_str("<svg".len(), &view_box);
    format!("{}{changed}{}", &svg[..start], &svg[end..])
}

/// 画布为空时返回 None。background 为 false 时没有底色。
pub fn export(elements: &[&Element], measure: Measure, background: bool) -> Option<String> {
    Some(draw(elements, export_area(elements)?, measure, background))
}

/// 只画 `area` 这一块，伸出去的部分看不见。
pub fn draw(elements: &[&Element], area: Rect, measure: Measure, background: bool) -> String {
    let mut output = String::new();
    let _ = write!(
        output,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="{} {} {} {}">"#,
        number(area.w),
        number(area.h),
        number(area.x),
        number(area.y),
        number(area.w),
        number(area.h)
    );
    if background {
        let Color(r, g, b) = CANVAS_BACKGROUND;
        let _ = write!(
            output,
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{}"/>"#,
            number(area.x),
            number(area.y),
            number(area.w),
            number(area.h),
            Color(r, g, b).hex()
        );
    }
    for element in elements {
        element_markup(element, measure, &mut output);
    }
    output.push_str("</svg>");
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;
    use crate::whiteboard::core::model::tests::element;
    use crate::whiteboard::core::model::{FillStyle, StrokeStyle};

    #[test]
    fn numbers_are_short() {
        assert_eq!(number(12.), "12");
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(-0.001), "0");
        assert_eq!(number(std::f32::consts::PI), "3.14");
    }

    #[test]
    fn empty_board_has_nothing_to_export() {
        assert!(export(&[], measure, true).is_none());
    }

    #[test]
    fn shapes_become_paths_inside_the_view_box() {
        let mut rect = element(Kind::Rectangle, 100., 50., 80., 40.);
        rect.style.roughness = 0;
        rect.style.round = false;
        rect.style.background = Some(Color(0xa5, 0xd8, 0xff));
        rect.style.fill = FillStyle::Solid;
        rect.style.stroke_style = StrokeStyle::Dashed;
        rect.style.opacity = 50;
        rect.angle = std::f32::consts::FRAC_PI_2;
        let svg = export(&[&rect], measure, true).unwrap();
        assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" width="76" height="116""#), "{svg}");
        assert!(svg.contains(r##"fill="#ffffff""##));
        assert!(svg.contains(r#"transform="translate(100 50) rotate(90 40 20)" opacity="0.5""#), "{svg}");
        assert!(svg.contains(r##"fill="#a5d8ff""##) && svg.contains("stroke-dasharray"));
        // 结果是合法的 SVG，能重新读回来
        assert_eq!(picture::svg_size(svg.as_bytes()), Some((76., 116.)));
        assert!(!export(&[&rect], measure, false).unwrap().contains("<rect"));
    }

    #[test]
    fn a_printed_size_is_written_in_millimetres_without_moving_anything() {
        let svg = r#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" width="400" height="200"><rect width="5" height="5"/></svg>"#;
        let printed = sized(svg, (89., 44.5));
        assert!(printed.contains(r#"<svg viewBox="0 0 400 200" xmlns="http://www.w3.org/2000/svg" width="89mm" height="44.5mm">"#), "{printed}");
        assert!(printed.contains(r#"<rect width="5" height="5"/>"#));
        let (width, height) = picture::svg_size(printed.as_bytes()).unwrap();
        assert!((width / height - 2.).abs() < 0.01 && (width - 89. / 25.4 * 96.).abs() < 0.5);
        // 已经有 viewBox 的不再加
        assert_eq!(sized(&draw(&[], Rect { x: 1., y: 2., w: 30., h: 20. }, measure, true), (30., 20.)).matches("viewBox").count(), 1);
    }

    #[test]
    fn a_line_with_words_is_kept_whole_however_far_it_goes() {
        // 线从起点往上走 300：遮罩写明范围，盖得住整条线
        let mut arrow = element(Kind::Arrow, 0., 0., 40., 300.);
        arrow.points = vec![vec2(0., 0.), vec2(0., -300.), vec2(40., -300.)];
        arrow.text = "是".into();
        let svg = export(&[&arrow], measure, true).unwrap();
        let mask = &svg[svg.find("<mask").unwrap()..];
        let read = |name: &str| -> f32 {
            let start = mask.find(&format!(" {name}=\"")).unwrap() + name.len() + 3;
            mask[start..start + mask[start..].find('"').unwrap()].parse().unwrap()
        };
        let (x, y, w, h) = (read("x"), read("y"), read("width"), read("height"));
        assert!(mask.find(" height=").unwrap() < mask.find('>').unwrap(), "{mask}");
        assert!(x <= 0. && x + w >= 40. && y <= -300. && y + h >= 0., "{x} {y} {w} {h}");
    }

    #[test]
    fn text_is_escaped_and_split_into_lines() {
        let mut text = element(Kind::Text, 0., 0., 100., 50.);
        text.text = "a < b\n第二行 & \"引号\"".into();
        let svg = export(&[&text], measure, false).unwrap();
        assert!(svg.contains(">a &lt; b</tspan>"), "{svg}");
        assert!(svg.contains("第二行 &amp; &quot;引号&quot;</tspan>"));
        assert_eq!(svg.matches("<tspan").count(), 2);
        assert!(picture::parse_svg(svg.as_bytes()).is_some());
    }

    #[test]
    fn sticky_date_is_written_and_comments_keep_their_text_out() {
        let mut note = element(Kind::Sticky, 0., 0., 200., 200.);
        note.date = "2026-11-11".into();
        let svg = export(&[&note], measure, false).unwrap();
        assert!(svg.contains(">2026-11-11</text>"), "{svg}");
        // 纸的颜色从渐变来，每张便签用自己的那一个
        assert!(svg.contains(&format!(r#"id="paper-{}""#, note.id)) && svg.contains(&format!("url(#paper-{})", note.id)), "{svg}");
        let mut comment = element(Kind::Comment, 0., 0., 28., 28.);
        comment.text = "只给看画布的人".into();
        assert!(!export(&[&comment], measure, false).unwrap().contains("<text"));
    }

    #[test]
    fn outlined_text_no_longer_needs_the_font() {
        let mut text = element(Kind::Text, 0., 0., 100., 50.);
        text.text = "手写 Abc".into();
        let svg = export(&[&text], measure, true).unwrap();
        let outlined = outlined(&svg);
        assert!(svg.contains("<text") && !outlined.contains("<text"), "{outlined}");
        assert!(outlined.contains("<path"));
        assert_eq!(picture::svg_size(outlined.as_bytes()), picture::svg_size(svg.as_bytes()));
        // 不是 SVG 的内容原样返回
        assert_eq!(super::outlined("not svg"), "not svg");
    }

    #[test]
    fn pictures_are_embedded() {
        let mut image = element(Kind::Image, 0., 0., 40., 20.);
        image.picture = picture::from_data_url("p", "data:image/svg+xml;base64,PHN2Zy8+");
        let svg = export(&[&image], measure, false).unwrap();
        assert!(svg.contains(r#"href="data:image/svg+xml;base64,PHN2Zy8+""#));
    }

    #[test]
    fn cropped_and_flipped_pictures_stay_that_way() {
        let mut image = element(Kind::Image, 0., 0., 40., 20.);
        image.picture = picture::from_data_url("p", "data:image/svg+xml;base64,PHN2Zy8+");
        image.crop = Some(Rect { x: 0.5, y: 0., w: 0.5, h: 1. });
        image.flip = (true, false);
        let svg = export(&[&image], measure, false).unwrap();
        assert!(svg.contains(r#"<g transform="translate(40 0) scale(-1 1)"><svg width="40" height="20"><image x="-40" y="0" width="80" height="20""#), "{svg}");
    }

    #[test]
    fn control_characters_do_not_break_the_svg() {
        // 从 Word 粘过来的软换行是 \u{b}，XML 里不允许出现
        assert_eq!(escape("a\u{b}b\u{0}<\t\n"), "ab&lt;\t\n");
    }
}
