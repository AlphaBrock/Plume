//! 源码编辑器用的高亮器：编辑时同步或延后解析、行装饰、空闲后可释放引擎。

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, LineDecoration, LineDecorationProvider, Rope,
};
use gpui_kit::{App, Context, HighlightStyle, SharedString, Task, Window};

use crate::markdown::highlight::palette::{is_current_dark, markdown_line_band_color};

use super::{
    SYNC_PARSE_MAX_BYTES, SemanticHighlights, canonical_lang, get_cached_source_highlights,
    global_engine, hash_source_key, is_builtin_lang, is_plain_lang, parse_language,
    put_cached_source_highlights, resolve_styles,
};
use super::markdown_source::{
    FencedBlockCache, parse_markdown_source, splice_fenced_code_highlights,
};

const PARSE_DEBOUNCE: Duration = Duration::from_millis(120);
/// 超过此大小的 Markdown 源码在打字时不再同步做结构高亮：只平移旧结果，停顿后在后台重解析。
const MD_SYNC_STRUCTURE_MAX_BYTES: usize = 256 * 1024;
/// 只有这么小的增删才算打字走推迟路径；整篇 `set_value` 等大替换（编辑器同样会合成一个 edit）照旧同步出首帧。
const MD_DEFER_EDIT_MAX_BYTES: usize = 4 * 1024;

/// 编辑后即时平移未受影响的高亮区间，确保大文档后台重解析完成前不闪烁。
fn shift(highlights: &mut SemanticHighlights, edit: &InputEdit) {
    let delta = edit.new_end_byte as isize - edit.old_end_byte as isize;
    highlights.retain_mut(|(range, _)| {
        if range.end <= edit.start_byte {
            true
        } else if range.start >= edit.old_end_byte {
            range.start = range.start.saturating_add_signed(delta);
            range.end = range.end.saturating_add_signed(delta);
            true
        } else {
            false
        }
    });
}

/// 编辑增删了换行时同步平移行分类表，后台重解析完成前整行色带不会错位。
pub(super) fn shift_line_kinds(line_kinds: &SourceLineKinds, edit: &InputEdit) {
    let removed = edit.old_end_position.row.saturating_sub(edit.start_position.row);
    let added = edit.new_end_position.row.saturating_sub(edit.start_position.row);
    if removed == added {
        return;
    }
    let mut guard = line_kinds.kinds.borrow_mut();
    if guard.is_empty() {
        return;
    }
    let kinds = Arc::make_mut(&mut *guard);
    let at = (edit.start_position.row + 1).min(kinds.len());
    let end = (at + removed).min(kinds.len());
    // 新行沿用其后一行的分类：代码块内换行仍是代码底色，标题末尾回车得到普通行
    let fill = kinds.get(end).copied().unwrap_or(0);
    kinds.splice(at..end, std::iter::repeat_n(fill, added));
}

/// 源码编辑器与整行装饰器共享的行分类表（每行 1 字节，Arc 原子替换，零拷贝）。
#[derive(Clone, Default)]
pub struct SourceLineKinds {
    pub(super) kinds: Rc<RefCell<Arc<Vec<u8>>>>,
}

impl SourceLineKinds {
    pub fn new() -> Self {
        Self {
            kinds: Rc::new(RefCell::new(Arc::new(Vec::new()))),
        }
    }

    pub(super) fn set(&self, kinds: Arc<Vec<u8>>) {
        *self.kinds.borrow_mut() = kinds;
    }

    fn clear(&self) {
        *self.kinds.borrow_mut() = Arc::new(Vec::new());
    }
}

struct MarkdownLineDecorationProvider {
    line_kinds: SourceLineKinds,
}

impl LineDecorationProvider for MarkdownLineDecorationProvider {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        let kinds = self.line_kinds.kinds.borrow();
        if kinds.is_empty() || rows.is_empty() {
            return Vec::new();
        }
        let dark = is_current_dark();
        let end = rows.end.min(kinds.len());
        let mut out = Vec::new();
        for row in rows.start..end {
            if let Some(bg) = markdown_line_band_color(kinds[row], dark) {
                out.push(LineDecoration::new(row).with_background(bg));
            }
        }
        out
    }
}

/// 构造源码模式 Markdown 整行装饰器（为 H1/H2 提供柔和章节色带，为围栏代码块提供淡灰底色）。
pub fn markdown_line_decoration_provider(
    line_kinds: SourceLineKinds,
) -> Rc<dyn LineDecorationProvider> {
    Rc::new(MarkdownLineDecorationProvider { line_kinds })
}

/// 源码模式 `EditorState` 适配器：
/// - Markdown 源码采用专属单遍结构高亮（< 0.2ms 首帧完整呈现 H1–H6 层级、粗体、行内代码胶囊与链接），
///   仅在文档存在带语言标识的围栏代码块时后台按需调用 `syntect` 精准拼入代码块语法，纯文本文档 0 字节 `SyntaxSet`；
/// - 非 Markdown 语言沿用可释放 `syntect` 引擎与轻量结果缓存。
struct ReleasableSyntectHighlighter {
    language: SharedString,
    highlights: Rc<RefCell<Arc<SemanticHighlights>>>,
    line_kinds: Option<SourceLineKinds>,
    folds: Rc<RefCell<Vec<FoldRange>>>,
    parse_task: Option<Task<()>>,
    fenced_cache: FencedBlockCache,
}

impl ReleasableSyntectHighlighter {
    fn new(language: &str, line_kinds: Option<SourceLineKinds>) -> Self {
        Self {
            language: language.to_owned().into(),
            highlights: Rc::new(RefCell::new(Arc::new(Vec::new()))),
            line_kinds,
            folds: Rc::default(),
            parse_task: None,
            fenced_cache: FencedBlockCache::default(),
        }
    }
}

impl ReleasableSyntectHighlighter {
    /// 大 Markdown 文档打字：UI 线程只平移已有高亮与行分类（已在 `update` 开头做了高亮平移），
    /// 复制全文、结构扫描与围栏代码块拼接都放到停顿后的后台任务里。
    fn defer_markdown_parse(
        &mut self,
        edit: &InputEdit,
        text: &Rope,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(lk) = &self.line_kinds {
            shift_line_kinds(lk, edit);
        }
        let rope = text.clone();
        let language = self.language.clone();
        let highlights = self.highlights.clone();
        let line_kinds = self.line_kinds.clone();
        let fenced_cache = Arc::clone(&self.fenced_cache);
        // 新按键替换 parse_task 即取消旧任务（防抖期内取消，不会叠起多个整篇解析），旧文本的结果不会落地
        self.parse_task = Some(cx.spawn_in(window, async move |entity, cx| {
            cx.background_executor().timer(PARSE_DEBOUNCE).await;
            let (hl, kinds) = cx
                .background_executor()
                .spawn(async move {
                    let text_str = rope.to_string();
                    let cache_key = hash_source_key(language.as_ref(), &text_str);
                    if let Some(hit) = get_cached_source_highlights(cache_key) {
                        return hit;
                    }
                    let parsed = parse_markdown_source(&text_str);
                    let kinds = Arc::new(parsed.line_kinds);
                    let hl = Arc::new(splice_fenced_code_highlights(
                        parsed.highlights,
                        &parsed.fenced_blocks,
                        &text_str,
                        &fenced_cache,
                    ));
                    put_cached_source_highlights(cache_key, Arc::clone(&hl), Arc::clone(&kinds));
                    (hl, kinds)
                })
                .await;
            *highlights.borrow_mut() = hl;
            if let Some(lk) = &line_kinds {
                lk.set(kinds);
            }
            let _ = entity.update(cx, |_, cx| {
                cx.notify();
            });
        }));
    }
}

impl InputHighlighter for ReleasableSyntectHighlighter {
    fn language(&self) -> SharedString {
        self.language.clone()
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(edit) = edit {
            let mut guard = self.highlights.borrow_mut();
            let owned = Arc::make_mut(&mut *guard);
            shift(owned, &edit);
        }

        // 启动时源码编辑器为空文本：直接清空并返回，绝不提前加载 SyntaxSet
        if text.len() == 0 {
            self.parse_task = None;
            *self.highlights.borrow_mut() = Arc::new(Vec::new());
            if let Some(lk) = &self.line_kinds {
                lk.clear();
            }
            self.folds.borrow_mut().clear();
            return;
        }

        let is_markdown = canonical_lang(self.language.as_ref()) == "markdown";
        if let Some(edit) = edit.filter(|e| {
            is_markdown
                && text.len() > MD_SYNC_STRUCTURE_MAX_BYTES
                && e.old_end_byte - e.start_byte <= MD_DEFER_EDIT_MAX_BYTES
                && e.new_end_byte - e.start_byte <= MD_DEFER_EDIT_MAX_BYTES
        }) {
            self.defer_markdown_parse(&edit, text, window, cx);
            return;
        }

        let text_str = text.to_string();
        let cache_key = hash_source_key(self.language.as_ref(), &text_str);
        if let Some((cached_hl, cached_kinds)) = get_cached_source_highlights(cache_key) {
            self.parse_task = None;
            *self.highlights.borrow_mut() = cached_hl;
            if let Some(lk) = &self.line_kinds {
                lk.set(cached_kinds);
            }
            *self.folds.borrow_mut() = if folding {
                brace_fold_ranges(&text_str)
            } else {
                Vec::new()
            };
            return;
        }

        // Markdown 源码模式：首帧即刻完成全量结构高亮与行装饰表（< 0.2ms），
        // 仅当存在带语言的围栏代码块时才后台异步升级代码块内部 syntect 高亮。
        if is_markdown {
            let parsed_md = parse_markdown_source(&text_str);
            let line_kinds_arc = Arc::new(parsed_md.line_kinds);
            if let Some(lk) = &self.line_kinds {
                lk.set(Arc::clone(&line_kinds_arc));
            }
            *self.folds.borrow_mut() = Vec::new();

            if parsed_md.fenced_blocks.is_empty() {
                self.parse_task = None;
                let hl_arc = Arc::new(parsed_md.highlights);
                put_cached_source_highlights(cache_key, Arc::clone(&hl_arc), line_kinds_arc);
                *self.highlights.borrow_mut() = hl_arc;
                return;
            }

            let base_highlights = parsed_md.highlights;
            let fenced_blocks = parsed_md.fenced_blocks;
            *self.highlights.borrow_mut() = Arc::new(base_highlights.clone());

            let is_typing = edit.is_some();
            let highlights = self.highlights.clone();
            let fenced_cache = Arc::clone(&self.fenced_cache);
            self.parse_task = Some(cx.spawn_in(window, async move |entity, cx| {
                if is_typing {
                    cx.background_executor().timer(PARSE_DEBOUNCE).await;
                }
                let upgraded = cx
                    .background_executor()
                    .spawn(async move {
                        let merged = Arc::new(splice_fenced_code_highlights(
                            base_highlights,
                            &fenced_blocks,
                            &text_str,
                            &fenced_cache,
                        ));
                        put_cached_source_highlights(cache_key, Arc::clone(&merged), line_kinds_arc);
                        merged
                    })
                    .await;
                *highlights.borrow_mut() = upgraded;
                let _ = entity.update(cx, |_, cx| {
                    cx.notify();
                });
            }));
            return;
        }

        // 非 Markdown 语言：仅当引擎已热加载且为小文档增量打字时同步重解析；
        // Mermaid / LogEase SPL / Splunk SPL 走内置轻量词法，不依赖引擎，小文档始终同步解析（首帧即有颜色）
        if text_str.len() <= SYNC_PARSE_MAX_BYTES
            && (is_builtin_lang(self.language.as_ref())
                || (edit.is_some() && global_engine().is_loaded()))
        {
            self.parse_task = None;
            let parsed = Arc::new(parse_language(self.language.as_ref(), &text_str));
            put_cached_source_highlights(cache_key, Arc::clone(&parsed), Arc::new(Vec::new()));
            *self.highlights.borrow_mut() = parsed;
            *self.folds.borrow_mut() = if folding {
                brace_fold_ranges(&text_str)
            } else {
                Vec::new()
            };
            return;
        }

        let is_typing = edit.is_some();
        let language = self.language.clone();
        let highlights = self.highlights.clone();
        let folds = self.folds.clone();
        self.parse_task = Some(cx.spawn_in(window, async move |entity, cx| {
            if is_typing {
                cx.background_executor().timer(PARSE_DEBOUNCE).await;
            }
            let (parsed, folded) = cx
                .background_executor()
                .spawn(async move {
                    let folded = if folding {
                        brace_fold_ranges(&text_str)
                    } else {
                        Vec::new()
                    };
                    let parsed = Arc::new(parse_language(language.as_ref(), &text_str));
                    put_cached_source_highlights(
                        cache_key,
                        Arc::clone(&parsed),
                        Arc::new(Vec::new()),
                    );
                    (parsed, folded)
                })
                .await;
            *highlights.borrow_mut() = parsed;
            *folds.borrow_mut() = folded.clone();
            let _ = entity.update(cx, |state, cx| {
                state.apply_highlighter_fold_candidates(folded, cx);
            });
        }));
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        resolve_styles(self.highlights.borrow().as_slice(), range, resolver)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.folds.borrow().clone()
    }
}

/// 构造供 `EditorState::set_highlighter_factory` 使用的高亮工厂（工厂创建期零 `SyntaxSet` 初始化）。
/// Mermaid 卡片源码编辑器用它取得与代码块同源的配色。
pub fn input_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        (!is_plain_lang(language))
            .then(|| Box::new(ReleasableSyntectHighlighter::new(language, None)) as _)
    })
}

/// 构造带整行装饰同步的 Markdown 源码编辑器高亮工厂。
pub fn markdown_editor_highlighter_factory(line_kinds: SourceLineKinds) -> InputHighlighterFactory {
    Rc::new(move |language| {
        (!is_plain_lang(language)).then(|| {
            Box::new(ReleasableSyntectHighlighter::new(
                language,
                Some(line_kinds.clone()),
            )) as _
        })
    })
}

fn brace_fold_ranges(text: &str) -> Vec<FoldRange> {
    let mut starts = Vec::new();
    let mut ranges = Vec::new();

    for (line_number, line) in text.lines().enumerate() {
        let mut chars = line.chars().peekable();
        let mut quote = None;
        let mut escaped = false;
        while let Some(character) = chars.next() {
            match quote {
                Some(open) => {
                    if escaped {
                        escaped = false;
                    } else if character == '\\' {
                        escaped = true;
                    } else if character == open {
                        quote = None;
                    }
                }
                None => match character {
                    '/' if chars.peek() == Some(&'/') => break,
                    '#' => break,
                    '"' | '\'' | '`' => quote = Some(character),
                    '{' => starts.push(line_number),
                    '}' => {
                        if let Some(start) = starts.pop()
                            && line_number.saturating_sub(start) >= 2
                        {
                            ranges.push(FoldRange::new(start, line_number));
                        }
                    }
                    _ => {}
                },
            }
        }
    }
    ranges.sort_by_key(|range| range.start_line);
    ranges.dedup_by_key(|range| range.start_line);
    ranges
}
