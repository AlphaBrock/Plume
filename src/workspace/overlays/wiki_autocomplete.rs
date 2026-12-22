//! 输入 `[[` 触发的文件名补全浮层，外观和操作与 Emoji 补全一致。
//!
//! 文件清单在浮层打开时后台扫描一次，关掉后释放。

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, anchored, deferred, div, point, px,
};

use crate::links::{self, Files};
use crate::markdown::richtext::{InlineFormat, LeafAddr, clamp_str_boundary};
use crate::storage::sidebar::{relative_display_path, same_path};
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::{WikiAutocomplete, WikiSuggestion};

const MAX_SUGGESTIONS: usize = 8;
const ROW_H: f32 = 30.;

/// 光标前面还没写完的 `[[…`：返回 `[[` 的位置和已经输入的文字。写到 `#`、`|` 之后就不再补文件名
fn typing_target(before: &str) -> Option<(usize, &str)> {
    let at = before.rfind("[[")?;
    let query = &before[at + 2..];
    let ok = !before[..at].ends_with(['!', '\\'])
        && query.chars().count() <= 80
        && !query.contains(['[', ']', '#', '|', '\n', '`']);
    ok.then_some((at, query))
}

/// 光标后面属于同一个双链的部分：返回要一起替换掉的长度，和其中要留下的 `#标题`、`|显示文本`
fn rest_of_link(after: &str) -> (usize, &str) {
    let Some(end) = after.find(['[', ']', '\n']).filter(|&i| after[i..].starts_with("]]")) else {
        return (0, "");
    };
    let kept = after[..end].find(['#', '|']).map_or("", |i| &after[i..end]);
    (end + 2, kept)
}

/// 按输入筛选并排序：文件名开头匹配的在前，其次文件名里有的，最后路径里有的；同一档里最近打开过的在前
fn suggest(files: &Files, root: Option<&Path>, current: Option<&Path>, recent: &[String], query: &str) -> Vec<WikiSuggestion> {
    let query = query.trim().to_lowercase().replace('\\', "/");
    let mut found: Vec<(u8, usize, usize, &PathBuf)> = Vec::new();
    for (ix, path) in files.paths().iter().enumerate() {
        if current.is_some_and(|c| same_path(c, path)) {
            continue;
        }
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        let rank = if stem.starts_with(&query) {
            0
        } else if stem.contains(&query) {
            1
        } else if relative_display_path(path, root).is_some_and(|r| r.to_lowercase().contains(&query)) {
            2
        } else {
            continue;
        };
        let used = recent.iter().position(|r| same_path(Path::new(r), path)).unwrap_or(usize::MAX);
        found.push((rank, used, ix, path));
    }
    found.sort_unstable_by_key(|(rank, used, ix, _)| (*rank, *used, *ix));
    found
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(.., path)| WikiSuggestion {
            path: path.clone(),
            name: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            dir: path.parent().and_then(|d| relative_display_path(d, root)).unwrap_or_default(),
        })
        .collect()
}

impl MarkdownWorkspace {
    /// 按光标位置开关补全。返回真表示光标正在 `[[…` 里，其他行内补全让位
    pub(in crate::workspace) fn sync_wiki_autocomplete(&mut self, addr: LeafAddr, caret: usize, cx: &mut Context<Self>) -> bool {
        let typing = self.doc.leaf_rich_text(addr).and_then(|rich| {
            let text = self.doc.leaf_rendered_text(addr);
            let end = clamp_str_boundary(&text, caret);
            let (at, query) = typing_target(&text[..end])?;
            // 后面有自动补上的 `]]`，打了字就已经是完整的双链；否则看是不是在行内代码里
            let linked = rich.link_at(end).is_some_and(|(_, _, url)| url.starts_with("[["));
            (linked || !rich.has_format(at..at + 2, InlineFormat::Code)).then(|| (at, query.to_string()))
        });
        let Some((trigger, query)) = typing.filter(|_| self.overlay.slash_menu.is_none() && self.overlay.fence_menu.is_none()) else {
            self.links.autocomplete = None;
            self.links.files = None;
            return false;
        };
        let Some(files) = self.links.files.clone() else {
            self.load_wiki_files(cx);
            return true;
        };
        let items =
            suggest(&files, self.folder_root.as_deref(), self.doc.file_path.as_deref(), &self.prefs.recent_files, &query);
        if items.is_empty() {
            self.links.autocomplete = None;
            return true;
        }
        if self.links.autocomplete.is_none() {
            self.links.autocomplete_epoch = self.links.autocomplete_epoch.wrapping_add(1);
        }
        // 输入变了就回到第一条
        let selected = self
            .links
            .autocomplete
            .as_ref()
            .filter(|ac| ac.addr == addr && ac.trigger == trigger && ac.query == query)
            .map_or(0, |ac| ac.selected.min(items.len() - 1));
        self.links.autocomplete = Some(WikiAutocomplete { addr, trigger, query, items: Rc::new(items), selected });
        true
    }

    fn load_wiki_files(&mut self, cx: &mut Context<Self>) {
        if self.links.files_loading {
            return;
        }
        let Some(root) = self.folder_root.clone() else { return };
        self.links.files_loading = true;
        cx.spawn(async move |this, cx| {
            let paths = cx
                .background_spawn({
                    let root = root.clone();
                    async move { Files::scan(Some(&root), &|| false) }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.links.files_loading = false;
                this.links.files = Some(Rc::new(paths));
                // 扫描期间又打了几个字，按现在的光标再算一次；光标已经离开就不显示，清单也放掉
                let caret = this.cursor_head.index;
                if let Some(addr) = this.cursor_leaf {
                    this.sync_wiki_autocomplete(addr, caret, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 光标还停在触发它的那个 `[[…` 里才算开着
    fn active_wiki_autocomplete(&self) -> Option<&WikiAutocomplete> {
        self.links.autocomplete.as_ref().filter(|ac| {
            !self.show_home && self.cursor_leaf == Some(ac.addr) && {
                let text = self.doc.leaf_rendered_text(ac.addr);
                let end = clamp_str_boundary(&text, self.cursor_head.index);
                typing_target(&text[..end]).is_some_and(|(at, q)| at == ac.trigger && q == ac.query)
            }
        })
    }

    /// 补全开着时接管方向键、回车、Tab 和 Esc；处理了返回真
    pub(in crate::workspace) fn handle_wiki_autocomplete_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((len, selected)) = self.active_wiki_autocomplete().map(|ac| (ac.items.len(), ac.selected)) else {
            return false;
        };
        let select = |this: &mut Self, ix: usize| {
            if let Some(ac) = &mut this.links.autocomplete {
                ac.selected = ix;
            }
        };
        match key {
            "escape" => self.links.autocomplete = None,
            "up" => select(self, (selected + len - 1) % len),
            "down" => select(self, (selected + 1) % len),
            "enter" | "tab" => self.apply_wiki_autocomplete(selected, window, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    fn apply_wiki_autocomplete(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ac) = self.links.autocomplete.take() else { return };
        let Some(item) = ac.items.get(ix) else { return };
        let from = self.doc.file_path.clone().unwrap_or_default();
        let text = self.doc.leaf_rendered_text(ac.addr);
        let start = clamp_str_boundary(&text, ac.trigger);
        let caret = clamp_str_boundary(&text, self.cursor_head.index).max(start);
        let (len, kept) = rest_of_link(&text[caret..]);
        let name = self.links.files.as_ref().and_then(|f| f.wiki_name(&item.path, &from));
        let inserted = match name {
            Some(name) => format!("[[{name}{kept}]]"),
            // 名字里有 `#`、方括号之类写不成双链，插入普通链接
            None => {
                let label: String = item.name.chars().flat_map(|c| matches!(c, '[' | ']').then_some('\\').into_iter().chain([c])).collect();
                format!("[{label}]({})", links::markdown_dest(from.parent().unwrap_or(Path::new("")), &item.path))
            }
        };
        let (pos, _) = self.doc.replace_in_leaf(ac.addr, start..caret + len, &inserted);
        self.links.files = None;
        self.place_caret(ac.addr, Caret::new(pos), false);
        window.focus(&self.focus_handle, cx);
        self.schedule_caret_reveal(window, cx);
        cx.notify();
    }

    /// 光标离开（点到别处、切了文档）后收起，并释放文件清单。每帧调用
    pub(in crate::workspace) fn drop_stale_wiki_autocomplete(&mut self) {
        if self.links.autocomplete.is_some() && self.active_wiki_autocomplete().is_none() {
            self.links.autocomplete = None;
            self.links.files = None;
        }
    }

    pub(in crate::workspace) fn render_wiki_autocomplete_overlay(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let active: Option<(Point<Pixels>, WikiAutocomplete)> = self.active_wiki_autocomplete().and_then(|ac| {
            let key = self.doc.leaf_key_for(ac.addr)?;
            let geoms = self.view_cache.geometries.borrow();
            let geom = geoms.get(&key)?;
            let pos = geom.position_for_index(ac.trigger);
            Some((point(pos.x, pos.y + geom.line_height().max(px(20.)) + px(6.)), ac.clone()))
        });
        let last = window.use_keyed_state("wiki-ac-last", cx, |_, _| None::<(Point<Pixels>, WikiAutocomplete)>);
        if let Some(cur) = active.clone() {
            last.update(cx, |s, _| *s = Some(cur));
        }
        let presence = motion::overlay_presence_with(
            "wiki-ac-presence",
            active.is_some(),
            self.links.autocomplete_epoch,
            motion::SPRING_MENU,
            window,
            cx,
        );
        if !presence.visible() {
            if last.read(cx).is_some() {
                last.update(cx, |s, _| *s = None);
            }
            return None;
        }
        let (anchor_pos, ac) = active.or_else(|| last.read(cx).clone())?;
        let interactive = presence.open;
        let selected = ac.selected;
        let lens_y = motion::spring_px(
            "wiki-ac-lens-y",
            selected as f32 * motion::lens_pitch(ROW_H, 2.0, window),
            motion::LENS_SPRING,
            window,
            cx,
        );
        let mut list = v_flex().relative().w_full().gap(px(2.)).child(motion::offset(
            0.0,
            lens_y,
            div().absolute().top_0().left_0().right_0().h(px(ROW_H)).rounded(px(6.)).bg(pal.popover_active_bg),
        ));
        for (ix, item) in ac.items.iter().enumerate() {
            let is_sel = ix == selected;
            let hover_bg = pal.hover_bg;
            list = list.child(
                h_flex()
                    .id(("wiki-ac-item", ix))
                    .w_full()
                    .h(px(ROW_H))
                    .px(px(8.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(!is_sel, |d| d.hover(move |s| s.bg(hover_bg)))
                    .when(interactive, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(cx.listener(
                            move |this, _, window, cx| this.apply_wiki_autocomplete(ix, window, cx),
                        ))
                    })
                    .child(Icon::default().path("icons/file-text.svg").size(px(13.)).flex_none().text_color(pal.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(if is_sel { pal.text } else { pal.text_muted })
                            .child(item.name.clone()),
                    )
                    .when(!item.dir.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .max_w(px(120.))
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(pal.text_dimmed)
                                .child(item.dir.clone()),
                        )
                    }),
            );
        }
        let card = theme::floating_panel(cx)
            .w(px(300.))
            .p(px(6.))
            .when(interactive, |d| d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()))
            .child(list);
        Some(
            deferred(
                anchored()
                    .position(anchor_pos)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(12.))
                    .child(presence.apply(card, motion::PopoverDirection::Down(6.0))),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_unfinished_link_before_the_caret() {
        assert_eq!(typing_target("看 [["), Some((4, "")));
        assert_eq!(typing_target("[[a]] [[我 的"), Some((6, "我 的")));
        for none in ["[a", "[[a]]", "[[a]", "[[a#", "[[a|b", "![[a", "\\[[a", "[[a\nb"] {
            assert_eq!(typing_target(none), None, "{none}");
        }
    }

    #[test]
    fn replaces_the_rest_of_the_link_but_keeps_heading_and_label() {
        assert_eq!(rest_of_link("]] 后"), (2, ""));
        assert_eq!(rest_of_link("旧#节|字]]"), ("旧#节|字]]".len(), "#节|字"));
        assert_eq!(rest_of_link(" 普通文字"), (0, ""));
        assert_eq!(rest_of_link("] ]]"), (0, ""));
    }

    #[test]
    fn suggestions_rank_name_matches_and_recent_files_first() {
        let root = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
        let p = |s: &str| root.join(s.replace('/', std::path::MAIN_SEPARATOR_STR));
        let files = Files::new(Some(root), ["me.md", "plan.md", "my plan.md", "plan/x.md", "Plan B.md"].map(p).to_vec());
        let recent = vec![p("Plan B.md").to_string_lossy().into_owned()];
        let names = |q: &str| {
            suggest(&files, Some(root), Some(&p("me.md")), &recent, q)
                .into_iter()
                .map(|s| (s.name, s.dir))
                .collect::<Vec<_>>()
        };
        let s = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(names("plan"), [s("Plan B", ""), s("plan", ""), s("my plan", ""), s("x", "plan")]);
        assert_eq!(names("")[0], s("Plan B", ""));
        assert!(names("zzz").is_empty());
    }
}
