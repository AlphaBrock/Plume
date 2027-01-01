//! 样式面板的操作：颜色线宽等样式、连线类型和两头的箭头。

use crate::whiteboard::core::model::{Align, ArrowKind, Element, Form, Head, Kind, Style};
use crate::whiteboard::figure::Look;
use crate::whiteboard::render::formula;

use super::{Editor, Tool};

/// 样式面板改的一样东西：一个元素，或者将要画的那种元素。
pub struct Subject {
    pub kind: Kind,
    pub form: Option<Form>,
    pub style: Style,
    /// 是一条公式：能换颜色和字号
    pub formula: bool,
    /// 里面有字，或者正要往里写字
    pub lettered: bool,
    /// 有一块可以填颜色的内部
    pub fillable: bool,
}

/// applies 挑出有某一项样式的东西，返回它们在这一项上共同的值。
/// 外层 None 是没有东西有这一项，里层 None 是有几个但互相不一样。
pub fn shared_style<T: PartialEq>(subjects: &[Subject], applies: fn(&Subject) -> bool, get: fn(&Style) -> T) -> Option<Option<T>> {
    shared(subjects.iter().filter(|subject| applies(subject)).map(|subject| get(&subject.style)))
}

/// 同 shared_style，get 还能看是哪种东西。
pub fn shared_of<T: PartialEq>(subjects: &[Subject], applies: fn(&Subject) -> bool, get: fn(&Subject) -> T) -> Option<Option<T>> {
    shared(subjects.iter().filter(|subject| applies(subject)).map(get))
}

fn shared<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<Option<T>> {
    let first = values.next()?;
    Some(values.all(|value| value == first).then_some(first))
}

impl Editor {
    // ---- 样式 ----

    /// 选中了元素时面板显示它的样式，否则显示新元素会用的样式。
    pub fn shown_style(&self) -> Style {
        self.styled_elements().next().map_or(self.style, formula::style)
    }

    /// 选中的元素（锁定的不能改，不算），加上正在编辑的。
    fn styled_elements(&self) -> impl Iterator<Item = &Element> {
        let editing = self.editing.as_ref().and_then(|edit| self.element(&edit.id));
        self.selected_elements().filter(|element| !element.locked).chain(editing)
    }

    /// 样式面板改的是哪些东西：选中的和正在编辑的元素，都没有时是当前要画的类型。
    pub fn subjects(&self) -> Vec<Subject> {
        let is_lettered = |element: &Element| {
            // 画框只有名称，面板上不给它换字体
            let editing = self.editing.as_ref().is_some_and(|edit| edit.id == element.id);
            element.kind != Kind::Frame && (editing || element.kind.is_lettered() || !element.text.is_empty())
        };
        let mut subjects: Vec<Subject> = self
            .styled_elements()
            .map(|element| Subject {
                kind: element.kind,
                form: element.form(),
                style: formula::style(element),
                formula: formula::source(element).is_some(),
                lettered: is_lettered(element),
                fillable: element.is_fillable(),
            })
            .collect();
        // 评论没有可调的样式
        if let (true, Tool::Create(kind)) = (subjects.is_empty() && self.selected.is_empty(), self.tool)
            && kind != Kind::Comment
        {
            subjects.push(Subject { kind, form: None, style: self.style, formula: false, lettered: kind.is_lettered(), fillable: kind.is_fillable() });
        }
        subjects
    }

    /// 修改样式：新元素以后用它，选中的和正在编辑的元素立即生效。
    pub fn set_style(&mut self, apply: impl Fn(&mut Style)) {
        apply(&mut self.style);
        let editing = self.editing.as_ref().map(|edit| edit.id.clone());
        let selected = self.selected_elements().filter(|element| !element.locked).map(|element| element.id.clone());
        let targets: Vec<String> = selected.chain(editing).collect();
        if targets.is_empty() {
            return;
        }
        self.begin();
        for id in &targets {
            if let Some(element) = self.element_mut(id) {
                let stroke = element.style.stroke;
                if let Some(tex) = formula::source(element).map(str::to_string) {
                    // 公式的颜色、字号在图里，换了要重排
                    let (before, mut after) = (formula::style(element), formula::style(element));
                    apply(&mut after);
                    element.style = after;
                    if (after.stroke, after.font_size) != (before.stroke, before.font_size) {
                        let _ = formula::set(element, &tex, after.font_size);
                    }
                    continue;
                }
                apply(&mut element.style);
                if element.style.stroke != stroke {
                    // 换了描边色，文字跟着走
                    element.text_color = None;
                }
            }
            self.remeasure(id);
        }
        // 编辑文字时等编辑结束再一起记入撤销；拖滑块时等松手
        if self.editing.is_none() && !self.adjusting {
            self.finish();
        }
    }

    /// 换论文样式、手绘样式管哪些元素：选中的，没选中时是整张图。
    fn look_targets(&self) -> impl Iterator<Item = &Element> {
        let all = self.selected.is_empty();
        self.elements.iter().filter(move |element| Look::applies(element) && (all || self.selected.contains(&element.id)))
    }

    /// 选中的（没选中时整张图）是不是已经全是这个样子；没有元素时看新元素会用的样式。
    pub fn look_is(&self, look: Look) -> bool {
        if self.look_targets().next().is_none() {
            let mut target = self.style;
            look.apply(&mut target);
            return target == self.style;
        }
        look.is_on(self.look_targets())
    }

    /// 一键换成论文样式或手绘样式：只动线条和字体，颜色、线宽、字号不变；之后画的新元素也用它。
    pub fn set_look(&mut self, look: Look) {
        self.change(|editor| {
            look.apply(&mut editor.style);
            let targets: Vec<String> = editor.look_targets().map(|element| element.id.clone()).collect();
            editor.restyle(&targets, look);
        });
    }

    /// 把这几个元素换成论文样式或手绘样式。
    pub(crate) fn restyle(&mut self, ids: &[String], look: Look) {
        for id in ids {
            if let Some(element) = self.element_mut(id) {
                look.apply(&mut element.style);
            }
            // 两种字体宽窄不一样，装不下的形状撑高一点
            self.remeasure(id);
        }
    }

    /// 文字横着靠哪边。和平时一样就不记。
    pub fn set_align(&mut self, align: Align) {
        self.style.align = Some(align);
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id) && !element.locked) {
                if element.kind == Kind::Text || element.kind.is_container() {
                    element.style.align = Some(align).filter(|align| *align != element.kind.usual_align());
                }
            }
        });
    }

    /// 换连线的走法。已有的连线只留两端，中间怎么走按新的走法重新来。
    pub fn set_arrow(&mut self, kind: ArrowKind) {
        self.style.arrow = kind;
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id) && !element.locked) {
                if element.kind.is_linear() && element.style.arrow != kind && element.points.len() >= 2 {
                    element.bake_rotation();
                    let points = element.absolute_points();
                    element.style.arrow = kind;
                    element.fixed.clear();
                    element.set_absolute_points(&[points[0], points[points.len() - 1]]);
                }
            }
        });
    }

    /// 选中的连线一头的样子，end 是终点；几条连线不一样时是 None。没有选中连线时是新箭头的设置。
    pub fn shown_head(&self, end: bool) -> Option<Option<Head>> {
        let lines = self.styled_elements().filter(|element| element.kind.is_linear());
        let heads = lines.map(|line| if end { line.end_head } else { line.start_head });
        shared(heads).unwrap_or(Some(if end { self.heads.1 } else { self.heads.0 }))
    }

    /// 换一头的样子：end 是终点，否则是起点。对选中的连线和之后新画的箭头都生效。
    pub fn set_head(&mut self, end: bool, head: Option<Head>) {
        if end {
            self.heads.1 = head;
        } else {
            self.heads.0 = head;
        }
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id) && !element.locked) {
                if element.kind.is_linear() {
                    *(if end { &mut element.end_head } else { &mut element.start_head }) = head;
                }
            }
        });
    }
}
