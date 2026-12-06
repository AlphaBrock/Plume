//! 单实例可释放的 `syntect` + `two-face` 语法高亮引擎（200+ 语言）：
//! - 启动与浏览纯文本文档时完全不加载 `SyntaxSet`（堆占用 0 字节）；
//! - 首次解析代码块、进入非空源码模式或导出时按需加载唯一一份 `Arc<SyntaxSet>`；
//! - 空闲超过 `ENGINE_IDLE_TIMEOUT`（20 秒）或关闭全部文档时整块释放 `SyntaxSet`（连同内部已解压的
//!   `LazyContexts` 与已编译的 `fancy-regex` 状态机一起归还堆内存），同时保留轻量的渲染结果缓存，零闪烁。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope,
};
use gpui_kit::{Context, HighlightStyle, SharedString, Task, Window};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

/// 语法引擎空闲释放阈值（秒）：静置阅读命中结果缓存时自动释放 `SyntaxSet`，避免长期占住 15–30MB 堆内存。
const ENGINE_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
/// 单行最大高亮字节数：超长压缩单行（minified JSON/JS/日志）直接跳过，杜绝 `fancy-regex` 回溯卡顿。
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;
/// 源码编辑器同步解析上限：小于 64KB 立即重解析，大文档防抖 150ms 后放后台线程解析。
const SYNC_PARSE_MAX_BYTES: usize = 64 * 1024;
const PARSE_DEBOUNCE: Duration = Duration::from_millis(150);

/// 有序、不重叠的语义高亮区间列表。
pub(super) type SemanticHighlights = Vec<(Range<usize>, &'static str)>;

#[derive(Default)]
struct EngineSlot {
    syntaxes: Option<Arc<SyntaxSet>>,
    last_used: Option<Instant>,
}

/// 可按需加载并整块释放的 `SyntaxSet` 管理器（支持独立实例化以便并行单元测试零竞态验证）。
pub(super) struct EnginePool {
    slot: Mutex<EngineSlot>,
}

impl EnginePool {
    pub(super) fn new() -> Self {
        Self {
            slot: Mutex::new(EngineSlot::default()),
        }
    }

    pub(super) fn acquire(&self) -> Arc<SyntaxSet> {
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_used = Some(Instant::now());
        if let Some(existing) = &guard.syntaxes {
            return Arc::clone(existing);
        }
        drop(guard);

        let built = Arc::new(two_face::syntax::extra_newlines());
        let mut guard = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.last_used = Some(Instant::now());
        Arc::clone(guard.syntaxes.get_or_insert(built))
    }

    pub(super) fn release(&self) -> bool {
        let dropped = {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.last_used = None;
            guard.syntaxes.take()
        };
        let had = dropped.is_some();
        drop(dropped);
        had
    }

    pub(super) fn release_idle_after(&self, timeout: Duration) -> bool {
        let dropped = {
            let mut guard = self
                .slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let expired = guard.syntaxes.is_some()
                && guard
                    .last_used
                    .is_some_and(|last| last.elapsed() >= timeout);
            if expired {
                guard.last_used = None;
                guard.syntaxes.take()
            } else {
                None
            }
        };
        let had = dropped.is_some();
        drop(dropped);
        had
    }

    #[cfg(test)]
    pub(super) fn is_loaded(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .syntaxes
            .is_some()
    }
}

fn global_engine() -> &'static EnginePool {
    static POOL: OnceLock<EnginePool> = OnceLock::new();
    POOL.get_or_init(EnginePool::new)
}

/// 立即释放全局 `SyntaxSet` 实例（关闭全部文档回主页时调用）。返回本次是否实际释放了已加载实例。
pub fn release_engine() -> bool {
    global_engine().release()
}

/// 若语法引擎已空闲超过 `ENGINE_IDLE_TIMEOUT`，释放 `SyntaxSet`（保留已渲染结果缓存，零闪烁）。
pub fn release_idle_engine() -> bool {
    global_engine().release_idle_after(ENGINE_IDLE_TIMEOUT)
}

pub(super) fn canonical_lang(raw: &str) -> Cow<'_, str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Cow::Borrowed("");
    }
    if let Some(spec) = crate::markdown::lang::lookup(trimmed) {
        return Cow::Borrowed(spec.token);
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "plain" | "plaintext" | "text" | "txt" => Cow::Borrowed("text"),
        "jsonc" => Cow::Borrowed("json"),
        "sh" => Cow::Borrowed("bash"),
        "c++" => Cow::Borrowed("cpp"),
        "cs" => Cow::Borrowed("csharp"),
        "ex" => Cow::Borrowed("elixir"),
        "js" => Cow::Borrowed("javascript"),
        "kt" | "kts" | "ktm" => Cow::Borrowed("kotlin"),
        "makefile" => Cow::Borrowed("make"),
        "md" | "mdx" => Cow::Borrowed("markdown"),
        "markdown-inline" => Cow::Borrowed("markdown_inline"),
        "php3" | "php4" | "php5" | "phtml" => Cow::Borrowed("php"),
        "protobuf" => Cow::Borrowed("proto"),
        "py" | "pyi" => Cow::Borrowed("python"),
        "rb" => Cow::Borrowed("ruby"),
        "rs" => Cow::Borrowed("rust"),
        "ts" => Cow::Borrowed("typescript"),
        "yml" => Cow::Borrowed("yaml"),
        _ => Cow::Owned(lower),
    }
}

pub(super) fn is_plain_lang(lang: &str) -> bool {
    let canon = canonical_lang(lang);
    canon.is_empty() || canon == "text"
}

fn find_syntax<'a>(syntaxes: &'a SyntaxSet, language: &str) -> Option<&'a SyntaxReference> {
    if is_plain_lang(language) {
        return None;
    }
    let raw = language.trim();
    let canonical = canonical_lang(raw);
    let alias = match canonical.as_ref() {
        "text" => return None,
        "csharp" => "cs",
        "make" | "makefile" => "Makefile",
        "markdown_inline" => "md",
        "embedded_template" | "ejs" => "erb",
        "dockerfile" => "Dockerfile",
        // `two-face` 的 `fancy-regex` 语法包排除了 PowerShell（依赖 onig 特性），回退到 bash 高亮以覆盖注释/字符串/变量/命令
        "powershell" | "ps1" | "pwsh" => "Bourne Again Shell (bash)",
        "tex" | "latex" => "LaTeX",
        "bash" => "Bourne Again Shell (bash)",
        "protobuf" => "proto",
        "objectivec" => "Objective-C",
        "assembly" => "asm",
        "bat" => "Batch File",
        "cmake" => "CMake",
        other => other,
    };
    [raw, canonical.as_ref(), alias]
        .into_iter()
        .filter(|t| !t.is_empty())
        .find_map(|token| syntaxes.find_syntax_by_token(token))
        .filter(|syntax| syntax.name != "Plain Text")
}

/// 按语言名解析整段代码为有序不重叠语义高亮区间；空文本或纯文本直接返回且绝不加载 `SyntaxSet`。
pub(super) fn parse_language(language: &str, text: &str) -> SemanticHighlights {
    parse_language_with(global_engine(), language, text)
}

pub(super) fn parse_language_with(
    pool: &EnginePool,
    language: &str,
    text: &str,
) -> SemanticHighlights {
    if text.is_empty() || is_plain_lang(language) {
        return Vec::new();
    }
    let syntaxes = pool.acquire();
    let Some(syntax) = find_syntax(&syntaxes, language) else {
        return Vec::new();
    };
    parse_with_syntax(&syntaxes, syntax, text)
}

fn parse_with_syntax(
    syntaxes: &SyntaxSet,
    syntax: &SyntaxReference,
    text: &str,
) -> SemanticHighlights {
    let mut parser = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    let mut names = HashMap::<Scope, Option<&'static str>>::new();
    let mut mapping_key_cache = HashMap::<Scope, bool>::new();
    let mut highlights = SemanticHighlights::new();
    let mut offset = 0usize;

    let mut push = |range: Range<usize>, scopes: &ScopeStack, highlights: &mut SemanticHighlights| {
        if range.is_empty() {
            return;
        }
        // 取最内层有语义归属的 scope；若位于 JSON/YAML 的 `meta.mapping.key` 内且内层为字符串，归类为 `property`
        let mut name = scopes
            .scopes
            .iter()
            .rev()
            .find_map(|scope| *names.entry(*scope).or_insert_with(|| semantic_name(*scope)));
        if name == Some("string")
            && scopes.scopes.iter().any(|scope| {
                *mapping_key_cache
                    .entry(*scope)
                    .or_insert_with(|| is_scope_prefix(&scope.build_string(), "meta.mapping.key"))
            })
        {
            name = Some("property");
        }
        if let Some(name) = name {
            match highlights.last_mut() {
                Some((last, last_name)) if last.end == range.start && *last_name == name => {
                    last.end = range.end;
                }
                _ => highlights.push((range, name)),
            }
        }
    };

    for line in LinesWithEndings::from(text) {
        if line.len() <= MAX_HIGHLIGHT_LINE_BYTES {
            if let Ok(operations) = parser.parse_line(line, syntaxes) {
                let mut cursor = 0usize;
                for (index, operation) in operations {
                    push(offset + cursor..offset + index, &scopes, &mut highlights);
                    let _ = scopes.apply(&operation);
                    cursor = index;
                }
                push(
                    offset + cursor..offset + line.len(),
                    &scopes,
                    &mut highlights,
                );
            }
        }
        offset += line.len();
    }
    highlights
}

#[inline]
fn is_scope_prefix(scope: &str, prefix: &str) -> bool {
    scope == prefix
        || scope
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// 将 TextMate scope 映射到与 `gpui-kit` `HighlightTheme` 完全一致的语义名。
fn semantic_name(scope: Scope) -> Option<&'static str> {
    let scope = scope.build_string();
    let is = |prefix: &str| is_scope_prefix(&scope, prefix);

    let name = if is("punctuation.definition.string")
        || is("punctuation.definition.comment")
        || is("invalid")
        || is("meta")
        || is("source")
        || is("text")
    {
        return None;
    } else if is("comment.block.documentation") || is("comment.line.documentation") {
        "comment.doc"
    } else if is("comment") {
        "comment"
    } else if is("constant.character.escape") {
        "string.escape"
    } else if is("string.regexp") {
        "string.regex"
    } else if is("string") {
        "string"
    } else if is("constant.numeric") {
        "number"
    } else if is("constant.language.boolean") {
        "boolean"
    } else if is("constant") || is("support.constant") || is("entity.name.constant") {
        "constant"
    } else if is("keyword.operator") {
        "operator"
    } else if is("keyword.control.import") || is("meta.preprocessor") {
        "preproc"
    } else if is("keyword") || is("storage.modifier") {
        "keyword"
    } else if is("storage.type") {
        // 明确的类型原语（如 Rust `storage.type.numeric.rust` / `storage.type.primitive`、C/Java/Go 内置类型）归为 `type`；
        // 其余声明词（`fn` / `let` / `var` / `const` / `struct` / `class` / `enum` / `trait` / `impl` 等）归为 `keyword`
        let rest = scope.strip_prefix("storage.type.").unwrap_or("");
        if rest.split('.').any(|seg| {
            matches!(
                seg,
                "numeric" | "primitive" | "builtin" | "built-in" | "core" | "string" | "boolean"
            )
        }) {
            "type"
        } else {
            "keyword"
        }
    } else if is("entity.name.function")
        || is("support.function")
        || is("support.macro")
        || is("variable.function")
        || is("meta.function-call")
    {
        "function"
    } else if is("entity.name.type")
        || is("entity.name.class")
        || is("entity.name.struct")
        || is("entity.name.enum")
        || is("entity.name.trait")
        || is("entity.name.interface")
        || is("entity.other.inherited-class")
        || is("support.type.property-name")
    {
        if is("support.type.property-name") {
            "property"
        } else {
            "type"
        }
    } else if is("support.type") || is("support.class") {
        "type"
    } else if is("entity.name.tag.yaml") {
        "property"
    } else if is("entity.name.tag") {
        "tag"
    } else if is("entity.other.attribute-name") {
        "attribute"
    } else if is("entity.name.label") {
        "label"
    } else if is("entity.name.section") || is("markup.heading") {
        "title"
    } else if is("variable.language") {
        "variable.special"
    } else if is("variable.other.member")
        || is("variable.other.property")
        || is("support.variable.property")
        || is("meta.mapping.key")
    {
        "property"
    } else if is("variable.other.readwrite")
        && (scope.ends_with(".shell") || scope.ends_with(".bash"))
    {
        "type"
    } else if is("variable.other.normal")
        && (scope.ends_with(".shell") || scope.ends_with(".bash"))
    {
        "type"
    } else if is("punctuation.definition.variable")
        && (scope.ends_with(".shell") || scope.ends_with(".bash"))
    {
        "type"
    } else if is("variable") {
        "variable"
    } else if is("markup.bold") {
        "emphasis.strong"
    } else if is("markup.italic") {
        "emphasis"
    } else if is("markup.underline.link") {
        "link_uri"
    } else if is("markup.raw") {
        "text.literal"
    } else if is("markup.list") {
        "punctuation.list_marker"
    } else if is("punctuation.section") || is("punctuation.definition.block") {
        "punctuation.bracket"
    } else if is("punctuation.separator") || is("punctuation.terminator") {
        "punctuation.delimiter"
    } else if is("punctuation") {
        "punctuation"
    } else {
        return None;
    };
    Some(name)
}

/// 将有序不重叠语义区间转为覆盖 `range` 的无间隙 `HighlightStyle` 序列（二分定位，每帧 O(log N + K)）。
fn resolve_styles(
    highlights: &[(Range<usize>, &'static str)],
    range: &Range<usize>,
    resolver: &dyn HighlightStyleResolver,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let first = highlights.partition_point(|(highlight, _)| highlight.end <= range.start);
    let mut runs = Vec::new();
    let mut cursor = range.start;

    for (highlight, name) in &highlights[first..] {
        if highlight.start >= range.end {
            break;
        }
        let start = highlight.start.max(range.start);
        let end = highlight.end.min(range.end);
        if start >= end || end <= cursor {
            continue;
        }
        if cursor < start {
            runs.push((cursor..start, HighlightStyle::default()));
        }
        runs.push((start..end, resolver.style(name).unwrap_or_default()));
        cursor = end;
    }

    if cursor < range.end {
        runs.push((cursor..range.end, HighlightStyle::default()));
    }
    runs
}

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

/// 源码模式 `EditorState` 适配器：不持有 `&'static SyntaxReference`，
/// 仅在 `update()` 且正文非空时临时借用共享 `Arc<SyntaxSet>`，允许空闲与关文档时彻底释放引擎。
struct ReleasableSyntectHighlighter {
    language: SharedString,
    highlights: Rc<RefCell<SemanticHighlights>>,
    folds: Rc<RefCell<Vec<FoldRange>>>,
    parse_task: Option<Task<()>>,
}

impl ReleasableSyntectHighlighter {
    fn new(language: &str) -> Self {
        Self {
            language: language.to_owned().into(),
            highlights: Rc::default(),
            folds: Rc::default(),
            parse_task: None,
        }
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
            shift(&mut self.highlights.borrow_mut(), &edit);
        }

        // 启动时源码编辑器为空文本：直接清空并返回，绝不提前加载 SyntaxSet
        if text.len() == 0 {
            self.parse_task = None;
            self.highlights.borrow_mut().clear();
            self.folds.borrow_mut().clear();
            return;
        }

        if text.len() <= SYNC_PARSE_MAX_BYTES {
            self.parse_task = None;
            let text = text.to_string();
            *self.highlights.borrow_mut() = parse_language(self.language.as_ref(), &text);
            *self.folds.borrow_mut() = if folding {
                brace_fold_ranges(&text)
            } else {
                Vec::new()
            };
            return;
        }

        let language = self.language.clone();
        let highlights = self.highlights.clone();
        let folds = self.folds.clone();
        let text = text.clone();
        self.parse_task = Some(cx.spawn_in(window, async move |entity, cx| {
            cx.background_executor().timer(PARSE_DEBOUNCE).await;
            let (parsed, folded) = cx
                .background_executor()
                .spawn(async move {
                    let text = text.to_string();
                    let folded = if folding {
                        brace_fold_ranges(&text)
                    } else {
                        Vec::new()
                    };
                    (parse_language(language.as_ref(), &text), folded)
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
        resolve_styles(&self.highlights.borrow(), range, resolver)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        self.folds.borrow().clone()
    }
}

/// 构造供 `EditorState::set_highlighter_factory` 使用的高亮工厂（工厂创建期零 `SyntaxSet` 初始化）。
pub fn input_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        (!is_plain_lang(language))
            .then(|| Box::new(ReleasableSyntectHighlighter::new(language)) as _)
    })
}

#[cfg(test)]
pub(super) fn supports_syntax(language: &str) -> bool {
    if is_plain_lang(language) {
        return false;
    }
    let syntaxes = global_engine().acquire();
    find_syntax(&syntaxes, language).is_some()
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
