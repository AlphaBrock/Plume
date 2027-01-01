//! 时序图逐步播放用的图：底图（参与者、生命线、分支框）和每一步各自的小图分开画，
//! 播放时只改不透明度，不用整张重画（方案见 `docs/design/SEQUENCE_PLAYBACK_DESIGN.md` 第 5 节）。
//!
//! 文字照旧拆出来交给 GPUI 原生绘制；拆不了的图，文字留在位图里。
//! 坐标都是图本来的单位。

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::RenderImage;
use resvg::usvg::{self, Node, roxmltree};
use tiny_skia::{Pixmap, Transform};

use super::labels::{collect, split_text, text_options};
use super::mermaid::svg_text;
use super::{DiagramLabel, Playback};
use crate::media::image_cache::svg_pixmap_to_render_image;

/// 图里的一块
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    fn union(self, o: Self) -> Self {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Self { x, y, w: (self.x + self.w).max(o.x + o.w) - x, h: (self.y + self.h).max(o.y + o.h) - y }
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn mid_x(self) -> f32 {
        self.x + self.w / 2.0
    }

    pub fn mid_y(self) -> f32 {
        self.y + self.h / 2.0
    }
}

/// 一步用什么颜色画
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tint {
    /// 图本来的颜色
    Plain,
    /// 当前这一步：强调色，丢失的消息用失败色
    Hot,
}

/// 当前步骤的颜色，`#rrggbb`：线和箭头，注释的底色
pub struct HotColors {
    pub line: String,
    pub soft: String,
}

pub struct StepBox {
    /// 连同文字的范围，滚动到当前步骤时用
    pub area: Area,
    /// 箭头线的纵坐标；自己发给自己的消息和注释没有
    pub arrow_y: Option<f32>,
    pub labels: Arc<[DiagramLabel]>,
}

pub struct StepLayers {
    pub size: (f32, f32),
    pub steps: Vec<StepBox>,
    /// 每个参与者的框：顶上的，以及底下重复的那个
    pub actors: Vec<Vec<Area>>,
    pub base_labels: Arc<[DiagramLabel]>,
    base: usvg::Tree,
    plain: usvg::Tree,
    /// 强调色、失败色
    hot: [usvg::Tree; 2],
    failed: Vec<bool>,
}

/// 小图四周多画一点：描边、箭头尖可能超出算出来的范围
const BLEED: f32 = 2.0;
/// 参与者的框之间空出这么多才算两个框
const BOX_GAP: f32 = 12.0;

impl StepLayers {
    /// 解析、排版要几十毫秒，请在后台线程调用。`hot`：强调色、失败色
    pub fn new(source: &str, dark: bool, playback: &Playback, hot: [HotColors; 2]) -> Option<Self> {
        let svg = svg_text(source.trim(), dark, true).ok()?;
        let (whole, drawn, native) = match split_text(&svg) {
            Some(split) if collect(split.tree.root(), &mut Vec::new()).is_some() => (split.tree, split.stripped, true),
            _ => (usvg::Tree::from_str(&svg, &text_options()).ok()?, svg, false),
        };
        let count = playback.steps.len();
        let labels = |group: &usvg::Group| -> Arc<[DiagramLabel]> {
            let mut out = Vec::new();
            if native {
                let _ = collect(group, &mut out);
            }
            Arc::from(out)
        };
        let group = |kind: &str, n: usize| match whole.node_by_id(&format!("plume-{kind}-{n}")) {
            Some(Node::Group(g)) => Some(g.as_ref()),
            _ => None,
        };
        let steps = (0..count)
            .map(|i| {
                // 参与者写错的消息画不出来，编号组是空的：留一个空位，不影响别的步骤
                let Some(g) = group("step", i) else {
                    return StepBox { area: Area::default(), arrow_y: None, labels: Arc::from(Vec::new()) };
                };
                let straight = playback.steps[i].to.is_some_and(|to| playback.steps[i].from.first() != Some(&to));
                StepBox {
                    area: area_of(g.abs_bounding_box()),
                    arrow_y: straight.then(|| arrow_line(g)).flatten().map(|r| r.mid_y()),
                    labels: labels(g),
                }
            })
            .collect();
        let actors = (0..playback.actors.len()).map(|i| group("actor", i).map(actor_boxes).unwrap_or_default()).collect();

        let (base, only_steps) = split_steps(&drawn)?;
        let parse = |svg: &str| usvg::Tree::from_str(svg, &text_options()).ok();
        let base = parse(&base)?;
        // 底图的文字单独取：步骤已经不在这张图里了
        let mut base_labels = Vec::new();
        if native {
            for node in whole.root().children() {
                collect_outside_steps(node, &mut base_labels);
            }
        }
        let size = (whole.size().width(), whole.size().height());
        Some(Self {
            size,
            steps,
            actors,
            base_labels: Arc::from(base_labels),
            base,
            plain: parse(&only_steps)?,
            hot: [parse(&recolor(&only_steps, &hot[0])?)?, parse(&recolor(&only_steps, &hot[1])?)?],
            failed: playback.steps.iter().map(|s| s.failed).collect(),
        })
    }

    /// 底图从 `top` 开始、高 `height` 的一条，左右到边。返回图和它在图上占的位置
    pub fn base_strip(&self, top: f32, height: f32, scale: f32) -> Option<(Arc<RenderImage>, Area)> {
        let (w, h) = ((self.size.0 * scale).ceil().max(1.0) as u32, (height * scale).ceil().max(1.0) as u32);
        let mut pixmap = Pixmap::new(w, h)?;
        let y = (top * scale).round();
        resvg::render(&self.base, Transform::from_row(scale, 0.0, 0.0, scale, 0.0, -y), &mut pixmap.as_mut());
        Some((svg_pixmap_to_render_image(&pixmap, false)?, area_px(0.0, y, w, h, scale)))
    }

    /// 一步的小图；只有文字的步骤（文字原生画）没有
    pub fn step(&self, i: usize, tint: Tint, scale: f32) -> Option<(Arc<RenderImage>, Area)> {
        let tree = match tint {
            Tint::Plain => &self.plain,
            Tint::Hot => &self.hot[usize::from(*self.failed.get(i)?)],
        };
        let node = tree.node_by_id(&format!("plume-step-{i}"))?;
        let bbox = node.abs_layer_bounding_box()?;
        // 左上角落在整像素上，和底图对得齐
        let x = ((bbox.x() - BLEED) * scale).floor();
        let y = ((bbox.y() - BLEED) * scale).floor();
        let w = (((bbox.right() + BLEED) * scale).ceil() - x).max(1.0) as u32;
        let h = (((bbox.bottom() + BLEED) * scale).ceil() - y).max(1.0) as u32;
        let mut pixmap = Pixmap::new(w, h)?;
        // `render_node` 自己会把这个节点挪到原点，这里先挪回去
        let place = Transform::from_row(scale, 0.0, 0.0, scale, bbox.x() * scale - x, bbox.y() * scale - y);
        resvg::render_node(node, place, &mut pixmap.as_mut())?;
        Some((svg_pixmap_to_render_image(&pixmap, false)?, area_px(x, y, w, h, scale)))
    }
}

fn area_px(x: f32, y: f32, w: u32, h: u32, scale: f32) -> Area {
    Area { x: x / scale, y: y / scale, w: w as f32 / scale, h: h as f32 / scale }
}

fn area_of(r: tiny_skia::Rect) -> Area {
    Area { x: r.x(), y: r.y(), w: r.width(), h: r.height() }
}

fn is_step(id: &str) -> bool {
    id.starts_with("plume-step-")
}

fn collect_outside_steps(node: &Node, out: &mut Vec<DiagramLabel>) {
    match node {
        Node::Group(g) if is_step(g.id()) => {}
        // 步骤不一定直接挂在根上，往下找到不含步骤的组再整组取
        Node::Group(g) if g.children().iter().any(|n| matches!(n, Node::Group(_))) => {
            for n in g.children() {
                collect_outside_steps(n, out);
            }
        }
        Node::Group(g) => {
            let _ = collect(g, out);
        }
        Node::Text(t) => super::labels::push_text(t, out),
        _ => {}
    }
}

/// 一步里最长的横线就是箭头
fn arrow_line(group: &usvg::Group) -> Option<Area> {
    let mut best: Option<Area> = None;
    let mut stack: Vec<&Node> = group.children().iter().collect();
    while let Some(node) = stack.pop() {
        match node {
            Node::Group(g) => stack.extend(g.children()),
            Node::Path(p) => {
                let a = area_of(p.abs_bounding_box());
                if a.h < 0.5 && a.w > best.map_or(0.0, |b| b.w) {
                    best = Some(a);
                }
            }
            _ => {}
        }
    }
    best
}

/// 参与者组里有顶上、底下两个框（中途销毁的只有一个），按中间的大空隙分开
fn actor_boxes(group: &usvg::Group) -> Vec<Area> {
    let mut parts: Vec<Area> = group.children().iter().map(|n| area_of(n.abs_bounding_box())).collect();
    parts.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut boxes: Vec<Area> = Vec::new();
    for part in parts {
        match boxes.last_mut() {
            Some(last) if part.y - last.bottom() < BOX_GAP => *last = last.union(part),
            _ => boxes.push(part),
        }
    }
    boxes
}

/// 拆成两份 SVG：去掉全部步骤的，和只剩步骤（连同箭头定义）的
fn split_steps(svg: &str) -> Option<(String, String)> {
    let doc = roxmltree::Document::parse(svg).ok()?;
    let root = doc.root_element();
    let steps: Vec<Range<usize>> = root
        .descendants()
        .filter(|n| n.attribute("id").is_some_and(is_step))
        .map(|n| n.range())
        .collect();
    let mut base = String::with_capacity(svg.len());
    let mut last = 0;
    for range in &steps {
        base.push_str(&svg[last..range.start]);
        last = range.end;
    }
    base.push_str(&svg[last..]);

    let open_end = root.first_child()?.range().start;
    let mut only = svg[..open_end].to_string();
    for defs in root.children().filter(|n| matches!(n.tag_name().name(), "defs" | "style")) {
        only.push_str(&svg[defs.range()]);
    }
    for range in steps {
        only.push_str(&svg[range]);
    }
    only.push_str("</svg>");
    Some((base, only))
}

/// 整份步骤图换成强调色：线、箭头、序号圆点用 `line`，有边框的底（注释）用 `soft`。
/// 直接改颜色属性，不另设主题重画：文档可以自定义配色和字号，重画的排版不一定和原图一样
fn recolor(svg: &str, hot: &HotColors) -> Option<String> {
    let doc = roxmltree::Document::parse(svg).ok()?;
    let painted = |v: Option<&str>| v.is_some_and(|v| v != "none");
    let mut edits: Vec<(Range<usize>, &str)> = Vec::new();
    for n in doc.root_element().descendants().filter(|n| n.is_element() && n.parent_element().is_some()) {
        if let Some(stroke) = n.attribute_node("stroke").filter(|a| painted(Some(a.value()))) {
            edits.push((stroke.range_value(), &hot.line));
        }
        let in_marker = n.ancestors().any(|a| a.tag_name().name() == "marker");
        let fill = match n.tag_name().name() {
            "circle" => Some(hot.line.as_str()),
            "rect" if painted(n.attribute("stroke")) => Some(hot.soft.as_str()),
            _ if in_marker => Some(hot.line.as_str()),
            _ => None,
        };
        if let (Some(color), Some(a)) = (fill, n.attribute_node("fill").filter(|a| painted(Some(a.value())))) {
            edits.push((a.range_value(), color));
        }
    }
    edits.sort_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(svg.len() + edits.len() * 4);
    let mut last = 0;
    for (range, color) in edits {
        out.push_str(&svg[last..range.start]);
        out.push_str(color);
        last = range.end;
    }
    out.push_str(&svg[last..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors() -> [HotColors; 2] {
        let pair = |line: &str, soft: &str| HotColors { line: line.into(), soft: soft.into() };
        [pair("#0066cc", "#d6e6f7"), pair("#cc0000", "#f7d6d6")]
    }

    fn layers(source: &str) -> StepLayers {
        StepLayers::new(source, false, &Playback::from_source(source).unwrap(), colors()).unwrap()
    }

    const ORDER: &str = "sequenceDiagram\n  autonumber\n  actor U as 用户\n  participant S as 商城\n  participant P as 支付\n  U->>S: 下单\n  S->>S: 检查\n  alt 成功\n    S->>P: 扣款\n    Note over P: 余额 9 → 8\n  else 失败\n    P--xS: 余额不足\n  end\n  destroy P\n  S->>P: 再见";

    #[test]
    fn every_step_and_actor_has_a_place() {
        let l = layers(ORDER);
        assert_eq!((l.steps.len(), l.actors.len()), (6, 3));
        for (i, pair) in l.steps.windows(2).enumerate() {
            assert!(pair[0].area.h > 1.0 && pair[0].area.mid_y() < pair[1].area.mid_y(), "step {i}");
        }
        let arrows: Vec<bool> = l.steps.iter().map(|s| s.arrow_y.is_some()).collect();
        assert_eq!(arrows, [true, false, true, false, true, true]);
        // 用户、商城上下各一个框；支付中途销毁，只有上面的
        assert_eq!(l.actors.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
        assert!(l.actors[0][0].mid_x() < l.actors[1][0].mid_x());
    }

    #[test]
    fn step_text_is_split_from_the_base() {
        let l = layers(ORDER);
        let texts = |labels: &[DiagramLabel]| labels.iter().map(|l| l.text.to_string()).collect::<Vec<_>>();
        assert_eq!(texts(&l.steps[0].labels), ["下单", "1"]);
        assert_eq!(texts(&l.steps[3].labels), ["余额 9 → 8"]);
        let base = texts(&l.base_labels);
        assert!(base.contains(&"用户".to_string()) && base.contains(&"[失败]".to_string()), "{base:?}");
        assert!(!base.iter().any(|t| t.contains("下单") || t.contains("余额")), "{base:?}");
    }

    fn over(dst: &mut [f32; 4], src: [u8; 4]) {
        let a = f32::from(src[3]) / 255.0;
        for c in 0..3 {
            dst[c] = f32::from(src[c]) * a + dst[c] * (1.0 - a);
        }
        dst[3] = a * 255.0 + dst[3] * (1.0 - a);
    }

    /// 底图 + 每一步的小图叠起来，和整张图一样
    #[test]
    fn the_pieces_add_up_to_the_whole_picture() {
        let styled = format!("%%{{init: {{\"themeVariables\": {{\"fontSize\": \"18px\", \"noteBkgColor\": \"#ffeeee\"}}}}}}%%\n{ORDER}");
        for source in [ORDER, &styled] {
            let (l, scale) = (layers(source), 1.5);
            let svg = svg_text(source, false, true).unwrap();
            let stripped = split_text(&svg).unwrap().stripped;
            let tree = usvg::Tree::from_str(&stripped, &usvg::Options::default()).unwrap();
            let (w, h) = ((l.size.0 * scale).ceil() as usize, (l.size.1 * scale).ceil() as usize);
            let mut whole = Pixmap::new(w as u32, h as u32).unwrap();
            resvg::render(&tree, Transform::from_scale(scale, scale), &mut whole.as_mut());

            let mut canvas = vec![[255.0f32; 4]; w * h];
            let mut pieces = Vec::new();
            // 底图分成两条画，接缝也要对得上
            pieces.extend(l.base_strip(0.0, 100.0, scale));
            pieces.extend(l.base_strip(100.0, l.size.1 - 100.0, scale));
            pieces.extend((0..l.steps.len()).filter_map(|i| l.step(i, Tint::Plain, scale)));
            for (image, area) in &pieces {
                let (x0, y0) = ((area.x * scale).round() as i32, (area.y * scale).round() as i32);
                let size = image.size(0);
                let (pw, ph) = (i32::from(size.width), i32::from(size.height));
                let bytes = image.as_bytes(0).unwrap();
                for y in 0..ph {
                    for x in 0..pw {
                        let (cx, cy) = (x0 + x, y0 + y);
                        if cx >= 0 && cy >= 0 && (cx as usize) < w && (cy as usize) < h {
                            let at = ((y * pw + x) * 4) as usize;
                            over(&mut canvas[cy as usize * w + cx as usize], [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
                        }
                    }
                }
            }
            let (mut worst, mut off) = (0.0f32, 0);
            for (px, got) in whole.pixels().iter().zip(&canvas) {
                let c = px.demultiply();
                let mut want = [255.0f32; 4];
                over(&mut want, [c.blue(), c.green(), c.red(), c.alpha()]);
                let d = (0..3).map(|k| (want[k] - got[k]).abs()).fold(0.0, f32::max);
                worst = worst.max(d);
                off += usize::from(d > 2.0);
            }
            // 分条的边上，圆角的抗锯齿算法不一样，有几十个像素差一点点
            assert!(worst <= 16.0 && off * 5000 < w * h, "max difference {worst}, {off} pixels off");
        }
    }

    #[test]
    fn the_current_step_is_drawn_in_the_hot_colors() {
        let l = layers(ORDER);
        let has = |i: usize, tint: Tint, bgr: [u8; 3]| {
            let (image, _) = l.step(i, tint, 2.0).unwrap();
            image.as_bytes(0).unwrap().as_chunks::<4>().0.iter().any(|p| p[3] == 255 && p[..3] == bgr)
        };
        let (blue, red, soft) = ([0xcc, 0x66, 0x00], [0x00, 0x00, 0xcc], [0xf7, 0xe6, 0xd6]);
        assert!(has(0, Tint::Hot, blue) && !has(0, Tint::Plain, blue));
        assert!(has(3, Tint::Hot, soft) && !has(3, Tint::Plain, soft));
        // 丢失的消息用失败色
        assert!(has(4, Tint::Hot, red) && !has(4, Tint::Hot, blue));
    }

    #[test]
    fn mixed_style_text_stays_in_the_pictures() {
        let source = "sequenceDiagram\nA->>B: 看 <b>这里</b>\nB->>A: 好";
        let l = layers(source);
        if l.base_labels.is_empty() {
            assert!(l.steps.iter().all(|s| s.labels.is_empty()));
            let (_, area) = l.step(0, Tint::Plain, 1.0).unwrap();
            assert!(area.h > 12.0, "text is part of the picture");
        }
    }
}
