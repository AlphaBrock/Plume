//! 选中了什么：编组、画框里的元素、选中框，以及画的时候要的选区信息。

use std::collections::HashSet;

use crate::whiteboard::core::model::{Element, Kind, Rect, Vec2};
use crate::whiteboard::render::extent;

use super::{Drag, Editor, Tool, id_set};

impl Editor {
    /// ids 连同它们所在的最外层编组里的其他元素：点中编组里的一个就是选中整组。
    pub(super) fn with_groups(&self, mut ids: Vec<String>) -> Vec<String> {
        let chosen = id_set(&ids);
        let groups: HashSet<&str> = self
            .elements
            .iter()
            .filter(|element| chosen.contains(element.id.as_str()))
            .filter_map(|element| element.groups.last().map(String::as_str))
            .collect();
        if groups.is_empty() {
            return ids;
        }
        let added: Vec<String> = self
            .elements
            .iter()
            .filter(|element| element.groups.last().is_some_and(|group| groups.contains(group.as_str())))
            .filter(|element| !chosen.contains(element.id.as_str()))
            .map(|element| element.id.clone())
            .collect();
        ids.extend(added);
        ids
    }

    /// 选中的元素编成一组（Ctrl+G）：以后点中其中一个就是选中整组，一起拖动。
    pub fn group_selected(&mut self) {
        if self.selected.len() < 2 {
            return;
        }
        let group = self.new_id();
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                element.groups.push(group.clone());
            }
        });
    }

    /// 拆开选中的编组（Ctrl+Shift+G）：去掉最外面那一层，里面还有编组的照旧。
    pub fn ungroup_selected(&mut self) {
        self.change(|editor| {
            let selected = editor.selected.clone();
            for element in editor.elements.iter_mut().filter(|element| selected.contains(&element.id)) {
                element.groups.pop();
            }
        });
    }

    /// 选中的元素里有没有编组：能不能拆开、能不能编组。
    pub fn grouping(&self) -> (bool, bool) {
        let selected: Vec<&Element> = self.selected_elements().collect();
        let outer: Vec<Option<&String>> = selected.iter().map(|element| element.groups.last()).collect();
        let one_group = outer.first().is_some_and(|first| first.is_some() && outer.iter().all(|group| group == first));
        (selected.len() >= 2 && !one_group, outer.iter().any(Option::is_some))
    }

    /// 选中的元素，加上选中的画框里面的元素。移动、复制、删除都按这个范围。
    pub(super) fn grouped_ids(&self) -> Vec<String> {
        self.with_framed(&self.selected)
    }

    /// 同 grouped_ids，不含锁定的：能移动、能删除的范围。没锁的画框带着里面的一起走。
    pub(super) fn movable_ids(&self) -> Vec<String> {
        let free: Vec<String> = self.selected_elements().filter(|element| !element.locked).map(|element| element.id.clone()).collect();
        self.with_framed(&free)
    }

    /// ids 连同其中的画框里面的元素。
    pub(super) fn with_framed(&self, ids: &[String]) -> Vec<String> {
        let chosen = id_set(ids);
        let inside = |element: &&Element| element.frame.as_ref().is_some_and(|frame| chosen.contains(frame.as_str()));
        let added = self.elements.iter().filter(inside).filter(|element| !chosen.contains(element.id.as_str()));
        ids.iter().cloned().chain(added.map(|element| element.id.clone())).collect()
    }

    /// point 在选中框里，按下去能拖动选中的东西。
    pub(super) fn on_selection(&self, point: Vec2) -> bool {
        self.selection_frame().is_some_and(|frame| frame.contains(point)) && !self.selection_locked()
    }

    /// 导出的范围：选中了元素时只导出选中的（连同画框里的），否则导出整个画布。
    /// 评论是给看画布的人留的话，不进导出的图片。
    pub fn export_set(&self) -> Vec<&Element> {
        let drawn = || self.elements.iter().filter(|element| element.kind != Kind::Comment);
        let ids = self.grouped_ids();
        let ids = id_set(&ids);
        // 选中画框就是要里面的东西
        let framed = |element: &Element| element.frame.as_ref().is_some_and(|frame| ids.contains(frame.as_str()));
        let chosen: Vec<&Element> = drawn().filter(|element| ids.contains(element.id.as_str()) || framed(element)).collect();
        if chosen.is_empty() { drawn().collect() } else { chosen }
    }

    /// 围住全部选中元素的框。
    pub fn selection_frame(&self) -> Option<Rect> {
        extent(self.selected_elements())
    }

    /// 选中的元素怎么画框：不在编组里的一个个画，编组里的整组画一个框（和 Excalidraw 一样），
    /// 不然一张表里每格字都框一下，框线横七竖八地穿过表格。
    pub fn selection_outlines(&self) -> (Vec<&Element>, Vec<Rect>) {
        let mut loose = Vec::new();
        let mut groups: Vec<(&String, Rect)> = Vec::new();
        for element in self.selected_elements() {
            match element.groups.last() {
                None => loose.push(element),
                Some(group) => match groups.iter_mut().find(|(id, _)| *id == group) {
                    Some((_, area)) => *area = area.union(element.aabb()),
                    None => groups.push((group, element.aabb())),
                },
            }
        }
        (loose, groups.into_iter().map(|(_, area)| area).collect())
    }

    /// 正在被拖动或编辑的元素。其余元素这段时间不会变，画面可以复用。
    pub fn active(&self) -> HashSet<&str> {
        let mut active = id_set(&self.followers);
        active.extend(self.editing.as_ref().map(|edit| edit.id.as_str()));
        match &self.drag {
            Drag::Create { id, .. }
            | Drag::Draw { id }
            | Drag::Rotate { id }
            | Drag::Point { id, .. }
            | Drag::Segment { id, .. }
            | Drag::Insert { id, .. }
            | Drag::Polyline { id } => {
                active.insert(id);
            }
            Drag::Resize { original, .. } => {
                active.insert(&original.id);
            }
            Drag::Move { ids, .. } | Drag::Erase { ids } => active.extend(ids.iter().map(String::as_str)),
            _ => {}
        }
        active
    }

    pub fn select_all(&mut self) {
        self.settle();
        self.tool = Tool::Select;
        self.selected =
            self.elements.iter().filter(|element| element.kind != Kind::Comment && !element.locked).map(|element| element.id.clone()).collect();
    }
}
