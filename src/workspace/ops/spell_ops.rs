//! 拼写检查的操作：查画面上没见过的词、画波浪线、右键的建议词和加入词典。

use std::ops::Range;
use std::time::Duration;

use futures::future::{Either, select};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::{Context, Hsla, Pixels, Point, UnderlineStyle, point, px};

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::spell;
use crate::storage;
use crate::ui::i18n::Locale;
use crate::ui::wysiwyg::SurfaceOverlay;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::substates::{PageKey, PageWord, SpellState};

/// 停下来这么久再查，打字和滚动时不反复发起
const CHECK_DELAY: Duration = Duration::from_millis(400);
/// 右键时最多等建议词这么久，等不到就先开菜单
const SUGGEST_WAIT: Duration = Duration::from_millis(400);

/// 光标处拼错的词
#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::workspace) struct Typo {
    addr: LeafAddr,
    range: Range<usize>,
    word: String,
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn set_spell_check(&mut self, on: bool, cx: &mut Context<Self>) {
        self.prefs.spell_check = on;
        storage::save_prefs(&self.prefs);
        self.spell.replace(SpellState::default());
        if on {
            // 顺便看看系统里有没有词典，设置页要告诉用户
            self.check_words(Vec::new(), Duration::ZERO, cx);
        }
        cx.notify();
    }

    /// 本帧画出来的是第 `blocks` 块：查里面没见过的词，返回画波浪线的装饰层
    pub(in crate::workspace) fn spelling_overlay(
        &self,
        blocks: Range<usize>,
        color: Hsla,
        cx: &mut Context<Self>,
    ) -> Option<SurfaceOverlay> {
        if !self.prefs.spell_check || self.spell.borrow().no_dictionary {
            return None;
        }
        let reveal = self.cursor_leaf.map(|addr| (addr, self.doc.leaf_rich_text(addr).and_then(|rt| rt.reveal_offset())));
        let key = PageKey { doc: self.doc_cache_key(), reveal, blocks: blocks.clone() };
        let doc = &self.doc;
        self.spell.borrow_mut().set_page(key, || {
            let mut out = Vec::new();
            let mut add = |addr: LeafAddr| {
                if let (Some(leaf_key), Some(text)) = (doc.leaf_key_for(addr), doc.leaf_rich_text(addr)) {
                    out.extend(spell::prose_words(text).into_iter().map(|(range, word)| PageWord { leaf_key, range, word }));
                }
            };
            for block in blocks {
                match doc.blocks.get(block) {
                    Some(RichBlock::Table { headers, rows, .. }) => {
                        (0..headers.len()).for_each(|col| add(LeafAddr::TableCell { block, row: None, col }));
                        for (r, row) in rows.iter().enumerate() {
                            (0..row.len()).for_each(|col| add(LeafAddr::TableCell { block, row: Some(r), col }));
                        }
                    }
                    Some(_) => add(LeafAddr::Block(block)),
                    None => {}
                }
            }
            out
        });
        let typing = self.word_being_typed();
        let unknown = match self.spell.borrow() {
            spell if spell.busy => Vec::new(),
            spell => spell.unknown(typing),
        };
        if !unknown.is_empty() {
            self.check_words(unknown, CHECK_DELAY, cx);
        }
        let marks = self.spell.borrow_mut().marks();
        if marks.is_empty() {
            return None;
        }
        Some(Box::new(move |geometries, window, _| {
            let style = UnderlineStyle { thickness: px(1.), color: Some(color), wavy: true };
            for (leaf_key, range) in marks.iter().filter(|(key, r)| typing != Some((*key, r.end))) {
                let Some(geo) = geometries.get(leaf_key).filter(|g| range.end <= g.len()) else { continue };
                let start = geo.position_for_caret(Caret::new(range.start));
                let end = geo.position_for_caret(Caret::upstream(range.end));
                // 长词在行尾断开时只画第一行的部分
                let right = if (end.y - start.y).abs() < px(1.) { end.x } else { geo.bounds().right() };
                let baseline = start.y + (geo.line_height() + geo.caret_height()) / 2. - px(3.);
                if right > start.x {
                    window.paint_underline(point(start.x, baseline), right - start.x, &style);
                }
            }
        }))
    }

    /// 光标停在哪个叶子的哪个位置（没有选区时）；词的末尾正好在这里就是还没打完
    fn word_being_typed(&self) -> Option<(u64, usize)> {
        let key = self.doc.leaf_key_for(self.cursor_leaf?)?;
        (!self.has_selection()).then_some((key, self.cursor_head.index))
    }

    fn check_words(&self, words: Vec<String>, delay: Duration, cx: &mut Context<Self>) {
        self.spell.borrow_mut().busy = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            // 等的时候可能又打了字、滚到了别处：以现在画面上的为准
            let words = this.update(cx, |this, _| match words.is_empty() {
                true => words,
                false => this.spell.borrow().unknown(this.word_being_typed()),
            });
            let Ok(words) = words else { return };
            let checked = spell::run(move |s| words.into_iter().map(|w| (s.is_correct(&w), w)).map(|(ok, w)| (w, ok)).collect::<Vec<_>>());
            let checked = checked.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                let mut spell = this.spell.borrow_mut();
                spell.busy = false;
                match checked {
                    Some(checked) => spell.learn(checked),
                    None => spell.no_dictionary = true,
                }
                drop(spell);
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn typo_at_caret(&self) -> Option<Typo> {
        if !self.prefs.spell_check || self.has_selection() {
            return None;
        }
        let addr = self.cursor_leaf?;
        let at = self.cursor_head.index;
        let words = spell::prose_words(self.doc.leaf_rich_text(addr)?);
        let (range, word) = words.into_iter().find(|(r, w)| (r.start..=r.end).contains(&at) && self.spell.borrow().is_wrong(w))?;
        Some(Typo { addr, range, word })
    }

    /// 在拼错的词上开右键菜单：取到建议词后排在原来的菜单前面
    pub(in crate::workspace) fn open_spelling_menu(
        &mut self,
        typo: Typo,
        at: Point<Pixels>,
        entries: Vec<MenuEntry>,
        cx: &mut Context<Self>,
    ) {
        let word = typo.word.clone();
        let suggestions = spell::run(move |s| s.suggest(&word));
        cx.spawn(async move |this, cx| {
            let timeout = cx.background_executor().timer(SUGGEST_WAIT);
            let suggestions = match select(suggestions, timeout).await {
                Either::Left((found, _)) => found.ok().flatten().unwrap_or_default(),
                Either::Right(_) => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                // 等的时候光标去了别处就不开了
                if this.typo_at_caret().as_ref() != Some(&typo) {
                    return;
                }
                let mut menu = spelling_entries(Self::locale(cx), &typo, suggestions);
                menu.push(MenuEntry::separator());
                menu.extend(entries);
                this.open_context_menu(menu_key("editor", 0), at, menu, cx);
            });
        })
        .detach();
    }

    fn replace_typo(&mut self, typo: &Typo, with: &str, cx: &mut Context<Self>) {
        if self.typo_at_caret().as_ref() != Some(typo) {
            return;
        }
        let (caret, _) = self.doc.replace_in_leaf(typo.addr, typo.range.clone(), with);
        self.place_caret(typo.addr, Caret::new(caret), false);
        cx.notify();
    }

    fn add_to_dictionary(&mut self, word: String, cx: &mut Context<Self>) {
        self.spell.borrow_mut().accept(&word);
        drop(spell::run(move |s| s.add(&word)));
        cx.notify();
    }
}

fn spelling_entries(locale: Locale, typo: &Typo, suggestions: Vec<String>) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = suggestions
        .into_iter()
        .map(|s| {
            let typo = typo.clone();
            MenuEntry::item(s.clone(), move |this, _, cx| this.replace_typo(&typo, &s, cx)).icon("icons/spell-check.svg", None)
        })
        .collect();
    if out.is_empty() {
        out.push(MenuEntry::label(locale.text("spell_no_suggestions")));
    }
    let word = typo.word.clone();
    out.push(
        MenuEntry::item(locale.text("spell_add_word"), move |this, _, cx| this.add_to_dictionary(word.clone(), cx))
            .icon("icons/book-plus.svg", None),
    );
    out
}
