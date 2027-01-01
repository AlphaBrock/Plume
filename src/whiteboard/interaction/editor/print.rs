//! 画框的印刷宽度，和画框里的字按印出来的大小（磅）来定字号。

use crate::whiteboard::core::model::{Element, Kind};
use crate::whiteboard::figure::paper;

use super::Editor;

/// 选中的画框印出来是什么样
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Printed {
    /// 几个画框不一样时是 None；里层 None 是没定宽度
    pub width: Option<Option<f32>>,
    /// 只选了一个定了宽度的画框时，它印出来多高（毫米）
    pub height: Option<f32>,
    /// 里面最小的字多少磅
    pub smallest: Option<f32>,
}

impl Editor {
    /// 选中的全是画框时，它们的印刷宽度；否则是 None。
    pub fn printed(&self) -> Option<Printed> {
        let frames: Vec<&Element> = self.selected_elements().collect();
        let first = frames.first()?;
        if frames.iter().any(|frame| frame.kind != Kind::Frame || frame.locked) {
            return None;
        }
        let width = paper::width(first);
        let mut printed = Printed { width: frames.iter().all(|frame| paper::width(frame) == width).then_some(width), height: None, smallest: None };
        if let ([frame], Some(scale)) = (&frames[..], paper::points_per_unit(first)) {
            printed.height = Some(frame.height * scale / paper::POINTS_PER_MM);
            let inside = self.elements.iter().filter(|element| element.frame.as_ref() == Some(&frame.id));
            printed.smallest = paper::smallest_text(inside).map(|size| size * scale);
        }
        Some(printed)
    }

    /// 定下选中的画框印出来多宽；None 是不管。
    pub fn set_print_width(&mut self, mm: Option<f32>) {
        let frames: Vec<String> = self
            .selected_elements()
            .filter(|element| element.kind == Kind::Frame && !element.locked)
            .map(|element| element.id.clone())
            .collect();
        self.begin();
        for id in &frames {
            if let Some(frame) = self.element_mut(id) {
                paper::set_width(frame, mm);
            }
        }
        // 正在输入框里打字时，等输完再一起记入撤销
        if !self.adjusting {
            self.finish();
        }
    }

    /// 选中的字都在定了印刷宽度的画框里时，印出来多少磅；大小不一样时里层是 None。
    pub fn printed_points(&self) -> Option<Option<f32>> {
        let mut shared: Option<Option<f32>> = None;
        for element in self.selected_elements().filter(|element| element.kind != Kind::Frame) {
            let Some(size) = paper::smallest_text([element]) else { continue };
            let points = size * paper::points_per_unit(paper::home(element, &self.elements)?)?;
            shared = Some(match shared {
                Some(Some(known)) if (known - points).abs() > 0.05 => None,
                Some(None) => None,
                _ => Some(points),
            });
        }
        shared
    }

    /// 让选中的字印出来正好 `points` 磅。
    pub fn set_printed_points(&mut self, points: f32) {
        let sizes: Vec<f32> = self
            .selected_elements()
            .filter_map(|element| paper::points_per_unit(paper::home(element, &self.elements)?))
            .map(|scale| points / scale)
            .collect();
        // 选中的东西在大小不同的画框里时没有一个共同的字号，按第一个的来
        if let Some(size) = sizes.first().copied() {
            self.set_style(|style| style.font_size = size);
        }
    }
}
