//! 样式面板的操作：颜色线宽等样式、连线类型和两头的箭头。

use crate::whiteboard::core::model::{ArrowKind, Head, Kind, Style};

use super::{Editor, Tool};

impl Editor {
    // ---- 样式 ----

    /// 选中了元素时面板显示它的样式，否则显示新元素会用的样式。
    pub fn shown_style(&self) -> Style {
        let editing = self.editing.as_ref().and_then(|edit| self.element(&edit.id));
        self.selected_elements().next().or(editing).map_or(self.style, |element| element.style)
    }

    /// 属性面板针对哪些类型：选中的元素，或者当前要画的类型。
    pub fn styled_kinds(&self) -> Vec<Kind> {
        let mut kinds: Vec<Kind> = self.selected_elements().map(|element| element.kind).collect();
        // 评论没有可调的样式
        if let (true, Tool::Create(kind)) = (kinds.is_empty(), self.tool)
            && kind != Kind::Comment
        {
            kinds.push(kind);
        }
        if let Some(element) = self.editing.as_ref().and_then(|edit| self.element(&edit.id)) {
            kinds.push(element.kind);
        }
        kinds.dedup();
        kinds
    }

    /// 修改样式：新元素以后用它，选中的和正在编辑的元素立即生效。
    pub fn set_style(&mut self, apply: impl Fn(&mut Style)) {
        apply(&mut self.style);
        let editing = self.editing.as_ref().map(|edit| edit.id.clone());
        let targets: Vec<String> = self.selected.iter().cloned().chain(editing).collect();
        if targets.is_empty() {
            return;
        }
        self.begin();
        for id in &targets {
            if let Some(element) = self.element_mut(id) {
                let stroke = element.style.stroke;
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

    /// 换连线的走法。已有的连线只留两端，中间怎么走按新的走法重新来。
    pub fn set_arrow(&mut self, kind: ArrowKind) {
        self.style.arrow = kind;
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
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

    /// 选中的连线两头的样子；没有选中连线时是新箭头的设置。
    pub fn shown_heads(&self) -> (Option<Head>, Option<Head>) {
        self.selected_elements()
            .find(|element| element.kind.is_linear())
            .map_or(self.heads, |element| (element.start_head, element.end_head))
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
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                if element.kind.is_linear() {
                    *(if end { &mut element.end_head } else { &mut element.start_head }) = head;
                }
            }
        });
    }
}
