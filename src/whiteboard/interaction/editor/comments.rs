//! 评论：添加、回复、改写、标为已解决、挪动。

use crate::whiteboard::core::model::{COMMENT_COLOR, COMMENT_SIZE, Reply};
use crate::whiteboard::core::model::{Element, FillStyle, Kind, Style, Vec2, vec2};

use super::Editor;

impl Editor {
    // ---- 评论 ----

    /// 画布上的评论，按添加的先后。
    pub fn comments(&self) -> impl Iterator<Item = &Element> {
        self.elements.iter().filter(|element| element.kind == Kind::Comment)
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

    /// 改写评论里的一条：index 是 0 时改评论本身，1 起是各条回复。改成空的不算数。
    pub fn edit_comment(&mut self, id: &str, index: usize, text: &str) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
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

    /// 删掉一条回复，index 从 1 起。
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

    pub fn delete_comment(&mut self, id: &str) {
        self.change(|editor| editor.elements.retain(|element| element.id != id || element.kind != Kind::Comment));
    }

    /// 拖动评论的标记，tip 是尖角的新位置（画布坐标）。拖完要调 drop_comment，整个拖动算一步撤销。
    pub fn drag_comment(&mut self, id: &str, tip: Vec2) {
        self.begin();
        if let Some(comment) = self.element_mut(id).filter(|element| element.kind == Kind::Comment) {
            (comment.x, comment.y) = (tip.x, tip.y - comment.height);
        }
    }

    pub fn drop_comment(&mut self) {
        self.finish();
    }
}
