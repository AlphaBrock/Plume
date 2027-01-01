//! 选中几个元素时的排列（对齐、等距分布），以及锁定、换形状、复制粘贴样式。

use crate::whiteboard::core::model::{Element, Form, Head, Kind, Rect, Style, Vec2, vec2};

use super::{Editor, id_set};

/// 离边的中点这么近就算连在中点上（画布单位）
const ANCHORED: f32 = 1.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrange {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
    /// 左右、上下等距分布
    SpreadX,
    SpreadY,
}

impl Arrange {
    /// 至少要有几块才有意义：分布时最外面两块不动。
    pub fn minimum(self) -> usize {
        if matches!(self, Self::SpreadX | Self::SpreadY) { 3 } else { 2 }
    }
}

impl Editor {
    /// 排列时当成一整块的东西：单个元素或一个编组。锁定的不动；
    /// 画框里的跟着画框；两头有一头连在选中形状上的线跟着形状走，也不单独算。
    fn blocks(&self) -> Vec<(Vec<String>, Rect)> {
        let selected = id_set(&self.selected);
        let follows = |element: &Element| {
            let framed = element.frame.as_ref().is_some_and(|frame| selected.contains(frame.as_str()));
            framed || [&element.start_bind, &element.end_bind].into_iter().flatten().any(|bind| selected.contains(bind.id.as_str()))
        };
        let mut blocks: Vec<(Option<&String>, Vec<String>, Rect)> = Vec::new();
        for element in self.selected_elements().filter(|element| !element.locked) {
            let (group, area) = (element.groups.last(), element.aabb());
            match blocks.iter_mut().find(|(known, ..)| group.is_some() && *known == group) {
                Some((_, ids, all)) => {
                    ids.push(element.id.clone());
                    *all = all.union(area);
                }
                None if group.is_none() && follows(element) => {}
                None => blocks.push((group, vec![element.id.clone()], area)),
            }
        }
        blocks.into_iter().map(|(_, ids, area)| (self.with_framed(&ids), area)).collect()
    }

    /// 选中的东西能分成几块来排列。
    pub fn block_count(&self) -> usize {
        if self.selected.len() < 2 { 0 } else { self.blocks().len() }
    }

    pub fn arrange(&mut self, how: Arrange) {
        self.settle();
        let mut blocks = self.blocks();
        if blocks.len() < how.minimum() {
            return;
        }
        let Some(all) = blocks.iter().map(|(_, area)| *area).reduce(Rect::union) else {
            return;
        };
        let deltas: Vec<Vec2> = match how {
            Arrange::SpreadX | Arrange::SpreadY => {
                let across = how == Arrange::SpreadX;
                let span = |area: Rect| if across { (area.x, area.w) } else { (area.y, area.h) };
                blocks.sort_by(|(_, a), (_, b)| {
                    let middle = |area: Rect| span(area).0 + span(area).1 / 2.;
                    middle(*a).total_cmp(&middle(*b))
                });
                let taken: f32 = blocks.iter().map(|(_, area)| span(*area).1).sum();
                let gap = (span(all).1 - taken) / (blocks.len() - 1) as f32;
                let mut next = span(all).0;
                blocks
                    .iter()
                    .map(|(_, area)| {
                        let delta = next - span(*area).0;
                        next += span(*area).1 + gap;
                        if across { vec2(delta, 0.) } else { vec2(0., delta) }
                    })
                    .collect()
            }
            _ => blocks
                .iter()
                .map(|(_, area)| match how {
                    Arrange::Left => vec2(all.x - area.x, 0.),
                    Arrange::CenterX => vec2(all.center().x - area.center().x, 0.),
                    Arrange::Right => vec2(all.right() - area.right(), 0.),
                    Arrange::Top => vec2(0., all.y - area.y),
                    Arrange::CenterY => vec2(0., all.center().y - area.center().y),
                    _ => vec2(0., all.bottom() - area.bottom()),
                })
                .collect(),
        };
        self.change(|editor| {
            let moving: Vec<String> = blocks.iter().flat_map(|(ids, _)| ids.iter().cloned()).collect();
            editor.detach(&moving);
            for ((ids, _), delta) in blocks.iter().zip(deltas) {
                let ids = id_set(ids);
                for element in editor.elements.iter_mut().filter(|element| ids.contains(element.id.as_str())) {
                    element.translate(delta);
                }
            }
        });
    }

    // ---- 锁定 ----

    /// 选中的全是锁定的：不能拖、不能改，只能解锁。
    pub fn selection_locked(&self) -> bool {
        let mut selected = self.selected_elements().peekable();
        selected.peek().is_some() && selected.all(|element| element.locked)
    }

    /// 锁定选中的元素（连同画框里的）；已经都锁定时解锁。
    pub fn toggle_lock(&mut self) {
        if self.selected.is_empty() {
            return;
        }
        let lock = !self.selection_locked();
        self.change(|editor| {
            let ids = editor.with_framed(&editor.selected);
            let ids = id_set(&ids);
            for element in editor.elements.iter_mut().filter(|element| ids.contains(element.id.as_str())) {
                element.locked = lock;
            }
        });
    }

    // ---- 换形状 ----

    /// 把选中的形状换成另一种，大小、文字和连线都留着。
    pub fn set_shape(&mut self, (kind, form): (Kind, Option<Form>)) {
        self.change(|editor| {
            let changed: Vec<String> = editor
                .selected_elements()
                .filter(|element| element.kind.is_shape() && !element.locked && (element.kind, element.form()) != (kind, form))
                .map(|element| element.id.clone())
                .collect();
            editor.reshape(&changed, kind, form);
        });
    }

    /// 把这几个形状换成另一种。
    pub(crate) fn reshape(&mut self, ids: &[String], kind: Kind, form: Option<Form>) {
        for id in ids {
            if let Some(element) = self.element_mut(id) {
                element.kind = kind;
                element.set_form(form);
            }
            self.remeasure(id);
        }
        // 连接点原来在旧轮廓上，挪到新轮廓上最近的地方；连在边的中点上的不用动
        let shapes: Vec<Element> = ids.iter().filter_map(|id| self.element(id)).cloned().collect();
        for line in self.elements.iter_mut().filter(|element| element.kind.is_linear()) {
            for bind in [&mut line.start_bind, &mut line.end_bind].into_iter().flatten() {
                let Some(shape) = shapes.iter().find(|shape| shape.id == bind.id) else {
                    continue;
                };
                let point = shape.point_at(bind.ratio);
                if shape.anchors().iter().all(|anchor| (*anchor - point).length() > ANCHORED) {
                    bind.ratio = shape.ratio_of(shape.nearest_on_outline(point));
                }
            }
        }
    }

    // ---- 复制样式 ----

    /// 记住选中元素的样子。选中几个时取最上面的。
    pub fn copy_style(&mut self) {
        let Some(mut source) = self.selected_elements().last().cloned() else {
            return;
        };
        source.picture = None;
        self.copied_style = Some(source);
    }

    pub fn can_paste_style(&self) -> bool {
        self.copied_style.is_some()
    }

    /// 把记住的样子用到选中的元素上，只改两边都有的那些项。
    pub fn paste_style(&mut self) {
        let Some(source) = self.copied_style.clone() else {
            return;
        };
        self.change(|editor| {
            let targets: Vec<String> = editor.selected_elements().filter(|element| !element.locked).map(|element| element.id.clone()).collect();
            for id in &targets {
                if let Some(element) = editor.element_mut(id) {
                    dress(element, &source);
                }
                editor.remeasure(id);
            }
        });
    }
}

fn dress(target: &mut Element, source: &Element) {
    let from: &Style = &source.style;
    let drawn = |kind: Kind| kind.is_shape() || kind.is_linear();
    let cornered = |kind: Kind| matches!(kind, Kind::Rectangle | Kind::Diamond);
    let lettered = |element: &Element| element.kind != Kind::Frame && (element.kind.is_lettered() || !element.text.is_empty());
    let fillable = target.is_fillable();
    let (kind, style) = (target.kind, &mut target.style);
    style.opacity = from.opacity;
    if kind == Kind::Image || source.kind == Kind::Image {
        return;
    }
    // 便签的描边色是字的颜色，别的地方也是字或线的颜色，可以互相用
    style.stroke = from.stroke;
    if source.is_fillable() && fillable {
        // 便签总得有底色，也只有实心一种
        if kind == Kind::Sticky {
            style.background = from.background.or(style.background);
        } else {
            (style.background, style.fill) = (from.background, from.fill);
        }
    }
    if (drawn(kind) || kind == Kind::Draw) && (drawn(source.kind) || source.kind == Kind::Draw) {
        style.stroke_width = from.stroke_width;
    }
    if drawn(kind) && drawn(source.kind) {
        (style.stroke_style, style.roughness) = (from.stroke_style, from.roughness);
    }
    if cornered(kind) && cornered(source.kind) {
        style.round = from.round;
    }
    if lettered(source) && lettered(target) {
        target.text_color = source.text_color;
        let style = &mut target.style;
        (style.font, style.font_size) = (from.font, from.font_size);
        if kind.usual_align() == source.kind.usual_align() && !kind.is_linear() && !source.kind.is_linear() {
            (style.align, style.vertical_align) = (from.align, from.vertical_align);
        }
    }
    if kind.is_linear() && source.kind.is_linear() {
        let heads: (Option<Head>, Option<Head>) = (source.start_head, source.end_head);
        (target.start_head, target.end_head) = heads;
    }
}
