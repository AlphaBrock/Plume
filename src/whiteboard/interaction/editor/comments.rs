//! 评论：添加、补充、改写、标为已解决、挪动。
//!
//! 评论点在哪个元素上就贴住哪个元素（[`Element::on`]），位置按元素现在的样子现算（[`Editor::comment_tip`]），
//! 每次操作结束时才写回评论自己的坐标（[`Editor::settle_pins`]）：移动、缩放、旋转、对齐都不用各管一遍。

use std::collections::{HashMap, HashSet};

use crate::whiteboard::core::model::{Bind, COMMENT_COLOR, COMMENT_SIZE, Color, Reply};
use crate::whiteboard::core::model::{Element, FillStyle, Kind, Style, Vec2, vec2};

use super::{Editor, HIT_TOLERANCE};

impl Editor {
    // ---- 评论 ----

    /// 画布上的评论，按添加的先后。
    pub fn comments(&self) -> impl Iterator<Item = &Element> {
        self.elements.iter().filter(|element| element.kind == Kind::Comment)
    }

    /// 评论指着的地方（画布坐标）。贴着元素的跟着元素走。
    pub fn comment_tip(&self, comment: &Element) -> Vec2 {
        self.comment_tips(&[comment])[0]
    }

    /// 一批评论各自指着的地方。每一帧都要算，元素只过一遍，不一条评论找一遍。
    pub fn comment_tips(&self, comments: &[&Element]) -> Vec<Vec2> {
        let wanted: HashSet<&str> = comments.iter().filter_map(|comment| Some(comment.on.as_ref()?.id.as_str())).collect();
        let hosts: HashMap<&str, &Element> = match wanted.is_empty() {
            true => HashMap::new(),
            false => self.elements.iter().filter(|element| wanted.contains(element.id.as_str())).map(|element| (element.id.as_str(), element)).collect(),
        };
        let tip = |comment: &&Element| {
            let on = comment.on.as_ref().and_then(|on| Some(hosts.get(on.id.as_str())?.point_at(on.ratio)));
            on.unwrap_or_else(|| comment.tip())
        };
        comments.iter().map(tip).collect()
    }

    /// 在 point 留评论会贴在哪个元素上。锁定的也算，常见的是锁住的底图。
    ///
    /// 点中的在前；没填颜色的形状，点在它围起来的空处也算，几个套着时取最小的；最后才是画框。
    pub fn comment_host(&self, point: Vec2) -> Option<&Element> {
        let tolerance = self.reach(HIT_TOLERANCE);
        // 线条只有正好点在线上才算，点中了就是它
        let size = |element: &Element| if element.kind.has_points() && !element.is_loop() { 0. } else { element.width * element.height };
        let mut found: Option<&Element> = None;
        for element in self.elements.iter().rev().filter(|element| !matches!(element.kind, Kind::Comment | Kind::Frame)) {
            let struck = element.hit(point, tolerance) || self.on_label(element, point);
            let around = (element.kind.is_shape() || element.is_loop()) && element.encloses(point);
            if (struck || around) && found.is_none_or(|smaller| size(element) < size(smaller)) {
                found = Some(element);
            }
            // 下面的被它盖住了
            if struck {
                break;
            }
        }
        found.or_else(|| self.elements.iter().rev().find(|element| element.kind == Kind::Frame && element.encloses(point)))
    }

    fn pin_to(&self, point: Vec2) -> Option<Bind> {
        self.comment_host(point).map(|host| Bind { id: host.id.clone(), ratio: host.ratio_of(point) })
    }

    /// 把贴着元素的评论现在的位置写回它自己的坐标；元素没了，评论留在原处。
    pub(super) fn settle_pins(&mut self) {
        if !self.elements.iter().any(|element| element.on.is_some()) {
            return;
        }
        let hosts: HashMap<&str, &Element> = self.elements.iter().map(|element| (element.id.as_str(), element)).collect();
        let tips: Vec<(usize, Option<Vec2>)> = self
            .elements
            .iter()
            .enumerate()
            .filter_map(|(index, comment)| {
                let on = comment.on.as_ref()?;
                Some((index, hosts.get(on.id.as_str()).map(|host| host.point_at(on.ratio))))
            })
            .collect();
        for (index, tip) in tips {
            let comment = &mut self.elements[index];
            match tip {
                Some(tip) => (comment.x, comment.y) = (tip.x, tip.y - comment.height),
                None => comment.on = None,
            }
        }
    }

    /// 在 point（画布坐标）留一条评论，标记的尖角指着这里。返回它的 id；内容是空的就不留。
    pub fn add_comment(&mut self, point: Vec2, text: &str, now: &str) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (id, seed) = (self.new_id(), self.new_seed());
        let style = Style {
            background: Some(COMMENT_COLOR),
            fill: FillStyle::Solid,
            ..Style::default()
        };
        let mut element = Element::new(Kind::Comment, id.clone(), seed, style, point - vec2(0., COMMENT_SIZE));
        (element.width, element.height) = (COMMENT_SIZE, COMMENT_SIZE);
        element.text = text.to_string();
        element.date = now.to_string();
        element.on = self.pin_to(point);
        self.change(|editor| editor.elements.push(element));
        Some(id)
    }

    fn change_comment(&mut self, id: &str, action: impl FnOnce(&mut Element)) {
        self.change(|editor| {
            if let Some(element) = editor.element_mut(id).filter(|element| element.kind == Kind::Comment) {
                action(element);
            }
        });
    }

    pub fn reply_to_comment(&mut self, id: &str, text: &str, now: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let reply = Reply { text: text.to_string(), date: now.to_string() };
        // 有了新的回复，处理完的评论又活过来
        self.change_comment(id, |comment| {
            comment.replies.push(reply);
            comment.resolved = false;
        });
    }

    /// 改写评论里的一条：index 是 0 时改评论本身，1 起是各条补充。补充清空了就是删掉，评论本身清空不算数。
    pub fn edit_comment(&mut self, id: &str, index: usize, text: &str) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return self.delete_reply(id, index);
        }
        self.change_comment(id, |comment| match index {
            0 => comment.text = text,
            _ => {
                if let Some(reply) = comment.replies.get_mut(index - 1) {
                    reply.text = text;
                }
            }
        });
    }

    /// 删掉一条补充，index 从 1 起。
    pub fn delete_reply(&mut self, id: &str, index: usize) {
        self.change_comment(id, |comment| {
            if (1..=comment.replies.len()).contains(&index) {
                comment.replies.remove(index - 1);
            }
        });
    }

    pub fn resolve_comment(&mut self, id: &str, resolved: bool) {
        self.change_comment(id, |comment| comment.resolved = resolved);
    }

    pub fn color_comment(&mut self, id: &str, color: Color) {
        self.change_comment(id, |comment| comment.style.background = Some(color));
    }

    pub fn delete_comment(&mut self, id: &str) {
        self.change(|editor| editor.elements.retain(|element| element.id != id || element.kind != Kind::Comment));
    }

    /// 拖动评论的标记，tip 是尖角的新位置（画布坐标），拖到哪个元素上就贴住哪个。拖完要调 drop_comment，整个拖动算一步撤销。
    pub fn drag_comment(&mut self, id: &str, tip: Vec2) {
        self.begin();
        let on = self.pin_to(tip);
        if let Some(comment) = self.element_mut(id).filter(|element| element.kind == Kind::Comment) {
            (comment.x, comment.y) = (tip.x, tip.y - comment.height);
            comment.on = on;
        }
    }

    pub fn drop_comment(&mut self) {
        self.finish();
    }
}
