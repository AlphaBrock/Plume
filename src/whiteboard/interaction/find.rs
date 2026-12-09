//! 在画布上查找文字：哪些元素里有要找的字，按从上到下、从左到右排好；找到以后画面挪到哪里。
//!
//! 找的是元素上写着的字：文字、形状和便签里的字、画框的名称，还有评论和它的回复。不分大小写。

use std::ops::Range;

use crate::whiteboard::interaction::editor::MIN_ZOOM;
use crate::whiteboard::core::layout::{self, Measure};
use crate::whiteboard::core::model::{Element, Kind, Rect, Vec2, vec2};
use crate::whiteboard::render::{Camera, extent};

/// 挪过去以后，找到的东西离窗口边至少这么远（屏幕像素）
const MARGIN: f32 = 72.;
/// 比这个还小的缩放字看不清，挪过去时顺便放大一点（最多到 100%）
const READABLE_ZOOM: f32 = 0.5;
/// 结果列表里，找到的字前面最多留几个字
#[cfg(test)]
const CONTEXT: usize = 10;

/// 有 query 这几个字的元素的 id，按位置从上到下、同一高度从左到右排。query 是空的时候什么也找不到。
pub fn matches(elements: &[Element], query: &str) -> Vec<String> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<(Vec2, &str)> = elements
        .iter()
        .filter(|element| contains(element, &query))
        .filter_map(|element| Some((area(element)?.center(), element.id.as_str())))
        .collect();
    found.sort_by(|a, b| a.0.y.total_cmp(&b.0.y).then(a.0.x.total_cmp(&b.0.x)));
    found.into_iter().map(|(_, id)| id.to_string()).collect()
}

/// query 已经是小写的。
fn contains(element: &Element, query: &str) -> bool {
    let hit = |text: &str| text.to_lowercase().contains(query);
    hit(&element.text) || (element.kind == Kind::Comment && element.replies.iter().any(|reply| hit(&reply.text)))
}

/// element 上 query 出现的每一处要铺底色的地方：每处每行一块，四个角是画布坐标，元素转了跟着转。
/// 评论的字不画在画布上，没有。
pub fn highlights(element: &Element, query: &str, measure: Measure) -> Vec<[Vec2; 4]> {
    let query: Vec<char> = query.trim().chars().flat_map(char::to_lowercase).collect();
    if query.is_empty() || element.kind == Kind::Comment {
        return Vec::new();
    }
    let layout = layout::layout(element, measure);
    // 自动换行把一处拆到了两行时，每行各铺一块
    occurrences(&element.text, &query)
        .into_iter()
        .flat_map(|found| layout::range_quads(element, &layout, &found, false, measure))
        .collect()
}

/// 结果列表里这个元素的那一行：第一处找到的地方，前面最多留几个字，换行和连续空白合成一个空格。
/// 第二项是要加粗的那几个字在这一行里的范围；评论找到的是回复时显示那条回复。
#[cfg(test)]
pub fn snippet(element: &Element, query: &str) -> (String, Option<Range<usize>>) {
    let query: Vec<char> = query.trim().chars().flat_map(char::to_lowercase).collect();
    let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let replies = element.replies.iter().filter(|_| element.kind == Kind::Comment).map(|reply| reply.text.as_str());
    let found = std::iter::once(element.text.as_str()).chain(replies).find_map(|text| {
        let line = flat(text);
        let first = occurrences(&line, &query).into_iter().next()?;
        Some((line, first))
    });
    let Some((line, found)) = found.filter(|_| !query.is_empty()) else {
        return (flat(&element.text), None);
    };
    let before: Vec<usize> = line[..found.start].char_indices().map(|(index, _)| index).collect();
    if before.len() <= CONTEXT {
        return (line, Some(found));
    }
    // 前面太长时剪掉，用省略号开头，免得找到的字被挤到看不见的地方
    let cut = before[before.len() - CONTEXT];
    let shift = '…'.len_utf8();
    let text = format!("…{}", &line[cut..]);
    (text, Some(found.start - cut + shift..found.end - cut + shift))
}

/// text 里不分大小写出现 query（已经是小写）的每一处，字节范围，互不重叠。
fn occurrences(text: &str, query: &[char]) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    for (start, _) in text.char_indices() {
        if start < from {
            continue;
        }
        let mut matched = 0;
        let mut end = None;
        'scan: for (offset, character) in text[start..].char_indices() {
            for lower in character.to_lowercase() {
                if query.get(matched) != Some(&lower) {
                    break 'scan;
                }
                matched += 1;
            }
            if matched == query.len() {
                end = Some(start + offset + character.len_utf8());
                break;
            }
        }
        if let Some(end) = end {
            found.push(start..end);
            from = end;
        }
    }
    found
}

/// 元素在画布上占的地方（画布坐标）。评论只有一个尖角，就是那一点。
pub fn area(element: &Element) -> Option<Rect> {
    if element.kind == Kind::Comment {
        let tip = element.tip();
        return Some(Rect { x: tip.x, y: tip.y, w: 0., h: 0. });
    }
    extent(std::iter::once(element))
}

/// 把 area 放到窗口正中间的相机。放得下就不改缩放；放不下就缩小到刚好放下；缩得太小看不清字时放大一点。
pub fn focus(camera: Camera, area: Rect, viewport: Vec2) -> Camera {
    let room = vec2((viewport.x - MARGIN * 2.).max(1.), (viewport.y - MARGIN * 2.).max(1.));
    let fitting = (room.x / area.w.max(1.)).min(room.y / area.h.max(1.));
    let mut zoom = camera.zoom;
    if area.w * zoom > room.x || area.h * zoom > room.y {
        zoom = fitting.max(MIN_ZOOM);
    } else if zoom < READABLE_ZOOM {
        zoom = fitting.min(1.).max(zoom);
    }
    Camera {
        scroll: viewport * (0.5 / zoom) - area.center(),
        zoom,
    }
}

/// 两个相机之间的第 t 段（0 到 1）。缩放和画面中心一起变，中间不会先跑偏再回来。
#[cfg(test)]
pub fn between(from: Camera, to: Camera, t: f32, viewport: Vec2) -> Camera {
    let center = |camera: Camera| viewport * (0.5 / camera.zoom) - camera.scroll;
    let zoom = from.zoom + (to.zoom - from.zoom) * t;
    let middle = center(from) + (center(to) - center(from)) * t;
    Camera {
        scroll: viewport * (0.5 / zoom) - middle,
        zoom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::Reply;
    use crate::whiteboard::core::model::tests::element;

    fn assert_near(a: Vec2, b: Vec2) {
        assert!((a.x - b.x).abs() < 0.01 && (a.y - b.y).abs() < 0.01, "{a:?} != {b:?}");
    }

    fn labelled(kind: Kind, x: f32, y: f32, text: &str) -> Element {
        let mut shape = element(kind, x, y, 100., 40.);
        shape.text = text.into();
        shape
    }

    #[test]
    fn finds_labels_frames_and_comments_in_reading_order() {
        let mut comment = element(Kind::Comment, 10., 300., 0., 0.);
        comment.text = "看一下".into();
        comment.replies.push(Reply { text: "部署好了".into(), date: String::new() });
        let elements = vec![
            labelled(Kind::Rectangle, 400., 100., "部署 API"),
            labelled(Kind::Text, 50., 100., "先部署数据库"),
            labelled(Kind::Frame, 0., 0., "部署流程"),
            labelled(Kind::Sticky, 0., 500., "别忘了"),
            comment,
        ];
        let ids: Vec<String> = matches(&elements, "  部署 ");
        assert_eq!(ids[0], elements[2].id, "画框在最上面");
        assert_eq!(ids.len(), 4);
        assert_eq!(&ids[1..3], &[elements[1].id.clone(), elements[0].id.clone()], "同一高度从左到右");
        assert_eq!(ids[3], elements[4].id, "评论的回复里也算");
    }

    /// 每个字宽 10，行高 20。
    fn measure(text: &str, _: f32, _: crate::whiteboard::core::model::Font) -> (f32, f32) {
        (text.chars().count() as f32 * 10., 20.)
    }

    #[test]
    fn highlights_cover_only_the_matched_characters() {
        let text = labelled(Kind::Text, 100., 50., "先部署数据库\n再部署 API");
        let quads = highlights(&text, "部署", measure);
        assert_eq!(quads.len(), 2);
        assert_near(quads[0][0], vec2(110., 50.));
        assert_near(quads[0][2], vec2(130., 70.));
        assert_near(quads[1][0], vec2(110., 70.));
        assert_eq!(highlights(&text, "api", measure).len(), 1, "不分大小写");
        assert!(highlights(&text, "", measure).is_empty());
    }

    #[test]
    fn snippets_keep_a_little_context_and_point_at_the_match() {
        let short = labelled(Kind::Text, 0., 0., "先部署\n数据库");
        let (text, bold) = snippet(&short, "部署");
        assert_eq!(text, "先部署 数据库", "换行合成空格");
        assert_eq!(&text[bold.unwrap()], "部署");

        let long = labelled(Kind::Text, 0., 0., "这是一段很长很长很长很长的说明文字然后才部署");
        let (text, bold) = snippet(&long, "部署");
        assert!(text.starts_with('…'), "{text}");
        assert_eq!(text.chars().count(), 1 + CONTEXT + 2);
        assert_eq!(&text[bold.unwrap()], "部署");

        let mut comment = element(Kind::Comment, 0., 0., 0., 0.);
        comment.text = "看一下".into();
        comment.replies.push(Reply { text: "API 部署好了".into(), date: String::new() });
        let (text, bold) = snippet(&comment, "api");
        assert_eq!(text, "API 部署好了", "找到的是回复就显示回复");
        assert_eq!(bold, Some(0..3));
        assert_eq!(snippet(&comment, "没有").1, None);
    }

    #[test]
    fn occurrences_do_not_overlap_and_end_on_character_boundaries() {
        let query: Vec<char> = "aa".chars().collect();
        assert_eq!(occurrences("aaaa", &query), vec![0..2, 2..4]);
        let query: Vec<char> = "部署".chars().collect();
        assert_eq!(occurrences("先部署，再部署", &query), vec![3..9, 15..21]);
    }

    #[test]
    fn ignores_case_and_empty_queries() {
        let elements = vec![labelled(Kind::Text, 0., 0., "Login Flow")];
        assert_eq!(matches(&elements, "login").len(), 1);
        assert_eq!(matches(&elements, "FLOW").len(), 1);
        assert!(matches(&elements, "   ").is_empty());
        assert!(matches(&elements, "signup").is_empty());
    }

    #[test]
    fn focus_keeps_the_zoom_when_the_target_fits() {
        let viewport = vec2(1000., 800.);
        let camera = Camera { scroll: vec2(0., 0.), zoom: 1.5 };
        let area = Rect { x: 2000., y: 3000., w: 100., h: 40. };
        let moved = focus(camera, area, viewport);
        assert_eq!(moved.zoom, 1.5);
        assert_near(moved.to_screen(area.center()), viewport * 0.5);
    }

    #[test]
    fn focus_zooms_out_for_big_targets_and_in_when_text_is_unreadable() {
        let viewport = vec2(1000., 800.);
        let big = Rect { x: 0., y: 0., w: 4000., h: 1000. };
        let moved = focus(Camera { scroll: vec2(0., 0.), zoom: 1. }, big, viewport);
        assert!(big.w * moved.zoom <= viewport.x - MARGIN * 2. + 0.01);
        assert_near(moved.to_screen(big.center()), viewport * 0.5);

        let small = Rect { x: 0., y: 0., w: 100., h: 40. };
        assert_eq!(focus(Camera { scroll: vec2(0., 0.), zoom: 0.2 }, small, viewport).zoom, 1.);
    }

    #[test]
    fn between_ends_on_both_cameras() {
        let viewport = vec2(1000., 800.);
        let from = Camera { scroll: vec2(10., 20.), zoom: 1. };
        let to = Camera { scroll: vec2(-500., 300.), zoom: 0.5 };
        assert_eq!(between(from, to, 0., viewport), from);
        let end = between(from, to, 1., viewport);
        assert!((end.scroll.x - to.scroll.x).abs() < 0.001 && (end.scroll.y - to.scroll.y).abs() < 0.001);
        assert_eq!(end.zoom, to.zoom);
    }
}
