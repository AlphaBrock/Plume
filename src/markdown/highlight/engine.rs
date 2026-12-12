//! 单实例可释放的 `syntect` + `two-face` 语法高亮引擎（200+ 语言）：
//! - 启动与浏览纯文本文档时完全不加载 `SyntaxSet`（堆占用 0 字节）；
//! - 首次解析代码块、进入非空源码模式或导出时按需加载唯一一份 `Arc<SyntaxSet>`；
//! - 空闲超过 `ENGINE_IDLE_TIMEOUT`（6 秒）或关闭全部文档时整块释放 `SyntaxSet`（连同内部已解压的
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
    InputHighlighterFactory, LineDecoration, LineDecorationProvider, Rope,
};
use gpui_kit::{App, Context, HighlightStyle, SharedString, Task, Window};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use super::palette::{
    LINE_KIND_CODE, LINE_KIND_H1, LINE_KIND_H2, LINE_KIND_NORMAL, is_current_dark,
    markdown_line_band_color, markdown_source_style, semantic_highlight_style,
};

/// 语法引擎空闲释放阈值（秒）：静置阅读命中结果缓存时自动释放 `SyntaxSet`，避免长期占住数十至百 MB 堆内存。
const ENGINE_IDLE_TIMEOUT: Duration = Duration::from_secs(6);
/// 单行最大高亮字节数：超长压缩单行（minified JSON/JS/日志）直接跳过，杜绝 `fancy-regex` 回溯卡顿。
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;
/// 源码编辑器同步解析上限：仅在语法引擎已驻留且为增量小编辑（≤ 4KB）时同步解析；
/// 切换源码模式或引擎未加载时一律先用零正则快速词法秒出首帧高亮，再由后台线程无缝升级完整 syntect 高亮。
const SYNC_PARSE_MAX_BYTES: usize = 4 * 1024;
const PARSE_DEBOUNCE: Duration = Duration::from_millis(120);
/// 超过此大小的 Markdown 源码在打字时不再同步做结构高亮：只平移旧结果，停顿后在后台重解析。
const MD_SYNC_STRUCTURE_MAX_BYTES: usize = 256 * 1024;
/// 只有这么小的增删才算打字走推迟路径；整篇 `set_value` 等大替换（编辑器同样会合成一个 edit）照旧同步出首帧。
const MD_DEFER_EDIT_MAX_BYTES: usize = 4 * 1024;
/// 源码模式高亮结果缓存严格限量：最多保留 2 篇文档、单篇不超过 12,000 区间（峰值 < 580 KB），
/// 兼顾反复切换源码零阻塞与极低常驻内存。
const MAX_SOURCE_CACHE_ENTRIES: usize = 2;
const MAX_SOURCE_CACHE_SPANS: usize = 12_000;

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

    pub(super) fn is_loaded(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .syntaxes
            .is_some()
    }
}

struct CachedSourceHighlight {
    highlights: Arc<SemanticHighlights>,
    line_kinds: Arc<Vec<u8>>,
}

struct SourceHighlightCache {
    map: HashMap<(u64, u64), CachedSourceHighlight>,
    order: std::collections::VecDeque<(u64, u64)>,
}

fn source_highlight_cache() -> &'static Mutex<SourceHighlightCache> {
    static CACHE: OnceLock<Mutex<SourceHighlightCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(SourceHighlightCache {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
        })
    })
}

fn hash_source_key(lang: &str, text: &str) -> (u64, u64) {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    for b in lang.as_bytes() {
        h1 ^= u64::from(*b);
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut h2: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.as_bytes() {
        h2 ^= u64::from(*b);
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h1, h2 ^ (text.len() as u64).rotate_left(17))
}

fn get_cached_source_highlights(key: (u64, u64)) -> Option<(Arc<SemanticHighlights>, Arc<Vec<u8>>)> {
    source_highlight_cache()
        .lock()
        .ok()
        .and_then(|g| g.map.get(&key).map(|e| (Arc::clone(&e.highlights), Arc::clone(&e.line_kinds))))
}

fn put_cached_source_highlights(
    key: (u64, u64),
    highlights: Arc<SemanticHighlights>,
    line_kinds: Arc<Vec<u8>>,
) {
    if highlights.len() > MAX_SOURCE_CACHE_SPANS {
        return;
    }
    if let Ok(mut g) = source_highlight_cache().lock() {
        if !g.map.contains_key(&key) {
            if g.order.len() >= MAX_SOURCE_CACHE_ENTRIES
                && let Some(old) = g.order.pop_front()
            {
                g.map.remove(&old);
            }
            g.order.push_back(key);
        }
        g.map.insert(key, CachedSourceHighlight { highlights, line_kinds });
    }
}

pub(super) fn clear_source_cache() {
    if let Ok(mut g) = source_highlight_cache().lock() {
        g.map.clear();
        g.map.shrink_to_fit();
        g.order.clear();
        g.order.shrink_to_fit();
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

fn is_mermaid_lang(lang: &str) -> bool {
    canonical_lang(lang) == "mermaid"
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
    // Mermaid 走内置轻量词法（syntect 语法包里没有它），也不必为此加载 SyntaxSet
    if is_mermaid_lang(language) {
        return super::mermaid::parse(text);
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
        if line.len() <= MAX_HIGHLIGHT_LINE_BYTES
            && let Ok(operations) = parser.parse_line(line, syntaxes)
        {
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
    } else if is("constant.numeric") || is("punctuation.definition.numeric") {
        // `0x1F` 的 `0x` 前缀与数字同色
        "number"
    } else if is("constant.language.boolean") {
        "boolean"
    } else if is("constant") || is("support.constant") || is("entity.name.constant") {
        "constant"
    } else if is("keyword.operator") {
        "operator"
    } else if is("keyword.control.import") {
        "preproc"
    } else if is("keyword.declaration") {
        // 部分语法把 `fn` / `struct` / `def` 写成 keyword.declaration.*，与 storage.type 声明词同色
        "keyword.storage"
    } else if is("keyword") || is("storage.modifier") {
        "keyword"
    } else if is("storage.type") {
        // 明确的类型原语（如 Rust `storage.type.numeric.rust` / `storage.type.primitive`、C/Java/Go 内置类型）归为内置类型；
        // 其余声明词（`fn` / `let` / `var` / `const` / `struct` / `class` / `enum` / `trait` / `impl` 等）归为声明词
        let rest = scope.strip_prefix("storage.type.").unwrap_or("");
        if rest.split('.').any(|seg| {
            matches!(
                seg,
                "numeric" | "primitive" | "builtin" | "built-in" | "core" | "string" | "boolean"
            )
        }) {
            "type.builtin"
        } else {
            "keyword.storage"
        }
    } else if is("support.type.primitive") || is("support.type.builtin") {
        "type.builtin"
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
    } else if is("variable.parameter") {
        "variable.parameter"
    } else if is("variable.other.member")
        || is("variable.other.property")
        || is("support.variable.property")
    {
        // 成员访问（`cfg.name`、`this.cache`）保持正文色，只有键 / 属性名定义才着色
        "variable.member"
    } else if (is("variable.other.readwrite")
        || is("variable.other.normal")
        || is("variable.other.special")
        || is("variable.other.positional")
        || is("punctuation.definition.variable"))
        && (scope.ends_with(".shell") || scope.ends_with(".bash"))
    {
        "variable.shell"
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
    } else if is("punctuation.definition.list_item") {
        // 只给列表符号上色；`markup.list` 覆盖整条列表项（含懒续行），不能整段染色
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
    let dark = is_current_dark();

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
        let style = markdown_source_style(name, dark)
            .or_else(|| semantic_highlight_style(name, dark))
            .or_else(|| resolver.style(name))
            .unwrap_or_default();
        runs.push((start..end, style));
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

/// 编辑增删了换行时同步平移行分类表，后台重解析完成前整行色带不会错位。
fn shift_line_kinds(line_kinds: &SourceLineKinds, edit: &InputEdit) {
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
    kinds: Rc<RefCell<Arc<Vec<u8>>>>,
}

impl SourceLineKinds {
    pub fn new() -> Self {
        Self {
            kinds: Rc::new(RefCell::new(Arc::new(Vec::new()))),
        }
    }

    fn set(&self, kinds: Arc<Vec<u8>>) {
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

pub(super) struct ParsedMarkdownSource {
    pub highlights: SemanticHighlights,
    pub line_kinds: Vec<u8>,
    pub fenced_blocks: Vec<(String, Range<usize>)>,
}

#[inline]
fn next_char_step(line: &str, i: usize) -> usize {
    let b = line.as_bytes()[i];
    if b < 0x80 {
        1
    } else {
        line[i..].chars().next().map_or(1, char::len_utf8)
    }
}

fn push_span(out: &mut SemanticHighlights, start: usize, end: usize, name: &'static str) {
    if start >= end {
        return;
    }
    if let Some((last_r, _)) = out.last()
        && start < last_r.end
    {
        return;
    }
    out.push((start..end, name));
}

/// 在 `**...**` 内部允许嵌套行内代码（例如 `**Microsoft Word (\`.docx\`)**`），保持严格有序不重叠。
fn emit_styled_with_inline_code(
    out: &mut SemanticHighlights,
    offset: usize,
    line: &str,
    range: Range<usize>,
    base_name: &'static str,
) {
    let bytes = line.as_bytes();
    let mut i = range.start;
    let mut seg_start = range.start;
    while i < range.end {
        if bytes[i] == b'`' {
            let ticks = bytes[i..range.end].iter().take_while(|&&b| b == b'`').count();
            let mut j = i + ticks;
            let mut closed = None;
            while j + ticks <= range.end {
                if bytes[j..j + ticks].iter().all(|&b| b == b'`')
                    && (j + ticks == range.end || bytes[j + ticks] != b'`')
                {
                    closed = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(close_start) = closed {
                push_span(out, offset + seg_start, offset + i, base_name);
                push_span(out, offset + i, offset + i + ticks, "md.code.delim");
                push_span(out, offset + i + ticks, offset + close_start, "md.code.inline");
                push_span(
                    out,
                    offset + close_start,
                    offset + close_start + ticks,
                    "md.code.delim",
                );
                i = close_start + ticks;
                seg_start = i;
                continue;
            }
            i += ticks;
            continue;
        }
        i += next_char_step(line, i);
    }
    push_span(out, offset + seg_start, offset + range.end, base_name);
}

fn scan_inline_markdown(
    out: &mut SemanticHighlights,
    offset: usize,
    line: &str,
    scan_from: usize,
    in_quote: bool,
) {
    if line.len() > MAX_HIGHLIGHT_LINE_BYTES || scan_from >= line.len() {
        return;
    }
    let bytes = line.as_bytes();
    let has_table_pipes = bytes[scan_from..].iter().filter(|&&b| b == b'|').count() >= 2;
    let mut i = scan_from;
    let mut plain_start = scan_from;

    let flush_quote_gap = |out: &mut SemanticHighlights, from: usize, to: usize| {
        if in_quote && from < to {
            push_span(out, offset + from, offset + to, "md.quote");
        }
    };

    while i < bytes.len() {
        match bytes[i] {
            // 反斜杠转义（\* \` \[ 等）：直接跳过，避免误判语法定界符
            b'\\' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() => {
                i += 2;
            }
            // 行内代码 `` `code` ``（最高优先级，内部 HTML 标签与星号不二次拆解）
            b'`' => {
                let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
                let mut j = i + ticks;
                let mut closed = None;
                while j + ticks <= bytes.len() {
                    if bytes[j..j + ticks].iter().all(|&b| b == b'`')
                        && (j + ticks == bytes.len() || bytes[j + ticks] != b'`')
                    {
                        closed = Some(j);
                        break;
                    }
                    j += 1;
                }
                if let Some(close_start) = closed {
                    flush_quote_gap(out, plain_start, i);
                    push_span(out, offset + i, offset + i + ticks, "md.code.delim");
                    push_span(out, offset + i + ticks, offset + close_start, "md.code.inline");
                    push_span(
                        out,
                        offset + close_start,
                        offset + close_start + ticks,
                        "md.code.delim",
                    );
                    i = close_start + ticks;
                    plain_start = i;
                } else {
                    i += ticks;
                }
            }
            // 行内数学公式 `$...$`
            b'$' if i + 1 < bytes.len()
                && bytes[i + 1] != b'$'
                && !bytes[i + 1].is_ascii_whitespace() =>
            {
                if let Some(rel) = line[i + 1..].find('$') {
                    let close = i + 1 + rel;
                    if close > i + 1
                        && !bytes[close - 1].is_ascii_whitespace()
                        && bytes.get(close + 1) != Some(&b'$')
                    {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + close + 1, "md.math");
                        i = close + 1;
                        plain_start = i;
                        continue;
                    }
                }
                i += 1;
            }
            // 粗斜体 `***...***`
            b'*' if i + 2 < bytes.len() && bytes[i + 1] == b'*' && bytes[i + 2] == b'*' => {
                if let Some(rel) = line[i + 3..].find("***") {
                    let close = i + 3 + rel;
                    if close > i + 3 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 3, "md.syntax");
                        push_span(out, offset + i + 3, offset + close, "md.strong_italic");
                        push_span(out, offset + close, offset + close + 3, "md.syntax");
                        i = close + 3;
                        plain_start = i;
                        continue;
                    }
                }
                i += 3;
            }
            // 粗体 `**...**`（支持内部嵌套行内代码）
            b'*' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                if let Some(rel) = line[i + 2..].find("**") {
                    let close = i + 2 + rel;
                    if close > i + 2 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 2, "md.syntax");
                        emit_styled_with_inline_code(out, offset, line, i + 2..close, "md.strong");
                        push_span(out, offset + close, offset + close + 2, "md.syntax");
                        i = close + 2;
                        plain_start = i;
                        continue;
                    }
                }
                i += 2;
            }
            // 删除线 `~~...~~`
            b'~' if i + 1 < bytes.len() && bytes[i + 1] == b'~' => {
                if let Some(rel) = line[i + 2..].find("~~") {
                    let close = i + 2 + rel;
                    if close > i + 2 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 2, "md.syntax");
                        push_span(out, offset + i + 2, offset + close, "md.strike");
                        push_span(out, offset + close, offset + close + 2, "md.syntax");
                        i = close + 2;
                        plain_start = i;
                        continue;
                    }
                }
                i += 2;
            }
            // 高亮标记 `==...==`
            b'=' if i + 1 < bytes.len() && bytes[i + 1] == b'=' => {
                if let Some(rel) = line[i + 2..].find("==") {
                    let close = i + 2 + rel;
                    if close > i + 2 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 2, "md.syntax");
                        push_span(out, offset + i + 2, offset + close, "md.highlight");
                        push_span(out, offset + close, offset + close + 2, "md.syntax");
                        i = close + 2;
                        plain_start = i;
                        continue;
                    }
                }
                i += 2;
            }
            // 斜体 `*...*`（排除空格开头/结尾及连续星号）
            b'*' if i + 1 < bytes.len()
                && bytes[i + 1] != b'*'
                && !bytes[i + 1].is_ascii_whitespace() =>
            {
                let mut j = i + 1;
                let mut closed = None;
                while j < bytes.len() {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'*' {
                        if bytes.get(j + 1) == Some(&b'*') {
                            j += 2;
                            continue;
                        }
                        if j > i + 1 && !bytes[j - 1].is_ascii_whitespace() {
                            closed = Some(j);
                        }
                        break;
                    }
                    j += next_char_step(line, j);
                }
                if let Some(close) = closed {
                    flush_quote_gap(out, plain_start, i);
                    push_span(out, offset + i, offset + i + 1, "md.syntax");
                    push_span(out, offset + i + 1, offset + close, "md.italic");
                    push_span(out, offset + close, offset + close + 1, "md.syntax");
                    i = close + 1;
                    plain_start = i;
                } else {
                    i += 1;
                }
            }
            // 脚注引用 `[^id]` 或图片/链接 `![alt](url)` / `[text](url)`
            b'!' | b'[' => {
                let is_img = bytes[i] == b'!';
                let open_bracket = if is_img { i + 1 } else { i };
                if open_bracket >= bytes.len() || bytes[open_bracket] != b'[' {
                    i += 1;
                    continue;
                }
                // 脚注引用 `[^id]`
                if !is_img && bytes.get(open_bracket + 1) == Some(&b'^')
                    && let Some(rel) = line[open_bracket + 2..].find(']')
                {
                    let close = open_bracket + 2 + rel;
                    if close > open_bracket + 2 && close - open_bracket <= 48 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + close + 1, "md.footnote");
                        i = close + 1;
                        plain_start = i;
                        continue;
                    }
                }
                // 链接或图片 `[text](url)`
                if let Some(rel_rb) = line[open_bracket + 1..].find("](") {
                    let rb = open_bracket + 1 + rel_rb;
                    // 跳过中间嵌套 `[` 以免跨段误配
                    if !line[open_bracket + 1..rb].contains('[') {
                        let url_start = rb + 2;
                        if let Some(rel_rp) = line[url_start..].find(')') {
                            let url_end = url_start + rel_rp;
                            flush_quote_gap(out, plain_start, i);
                            push_span(out, offset + i, offset + open_bracket + 1, "md.syntax");
                            push_span(out, offset + open_bracket + 1, offset + rb, "md.link.text");
                            push_span(out, offset + rb, offset + url_start, "md.syntax");
                            push_span(out, offset + url_start, offset + url_end, "md.link.uri");
                            push_span(out, offset + url_end, offset + url_end + 1, "md.syntax");
                            i = url_end + 1;
                            plain_start = i;
                            continue;
                        }
                    }
                }
                i += 1;
            }
            // HTML 注释 `<!-- ... -->`、自动链接 `<https://...>` 与 HTML 标签 `<tag ...>`
            b'<' if i + 1 < bytes.len() => {
                if line[i..].starts_with("<!--")
                    && let Some(rel) = line[i + 4..].find("-->")
                {
                    let end = i + 4 + rel + 3;
                    flush_quote_gap(out, plain_start, i);
                    push_span(out, offset + i, offset + end, "comment");
                    i = end;
                    plain_start = i;
                    continue;
                }
                if (line[i + 1..].starts_with("http://") || line[i + 1..].starts_with("https://"))
                    && let Some(rel) = line[i + 1..].find('>')
                {
                    let close = i + 1 + rel;
                    if !line[i + 1..close].contains(char::is_whitespace) {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + i + 1, "md.syntax");
                        push_span(out, offset + i + 1, offset + close, "md.link.uri");
                        push_span(out, offset + close, offset + close + 1, "md.syntax");
                        i = close + 1;
                        plain_start = i;
                        continue;
                    }
                }
                if (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'/')
                    && let Some(rel) = line[i + 1..].find('>')
                {
                    let end = i + 1 + rel + 1;
                    if end - i <= 200 {
                        flush_quote_gap(out, plain_start, i);
                        push_span(out, offset + i, offset + end, "md.html.tag");
                        i = end;
                        plain_start = i;
                        continue;
                    }
                }
                i += 1;
            }
            b'|' if has_table_pipes => {
                flush_quote_gap(out, plain_start, i);
                push_span(out, offset + i, offset + i + 1, "md.syntax");
                i += 1;
                plain_start = i;
            }
            _ => {
                i += next_char_step(line, i);
            }
        }
    }

    flush_quote_gap(out, plain_start, bytes.len());
}

/// 零正则单遍 Markdown 源码语义高亮（< 0.2ms / 50KB，不加载 `SyntaxSet`）：
/// - 完整区分 H1–H6 标题级别与 `#` 弱化前缀，并同步产出每行 1 字节的整行装饰类型；
/// - 高对比粗体/斜体/删除线/高亮、胶囊底色行内代码、链接/图片、引用、任务列表、公式、脚注、HTML 标签与 YAML Front Matter；
/// - 收集非纯文本围栏代码块区间，供后台按需调用 `syntect`（200+ 语言）精准拼入代码块内部高亮。
pub(super) fn parse_markdown_source(text: &str) -> ParsedMarkdownSource {
    let mut out = SemanticHighlights::with_capacity((text.len() / 20).min(4096));
    let mut line_kinds = Vec::with_capacity((text.len() / 40).min(2048));
    let mut fenced_blocks: Vec<(String, Range<usize>)> = Vec::new();
    let mut offset = 0usize;
    let mut line_idx = 0usize;
    let mut in_front_matter = false;
    let mut in_math_block = false;
    let mut fence_state: Option<(u8, usize, String, usize)> = None;

    for raw_line in LinesWithEndings::from(text) {
        let line_len = raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let bytes = line.as_bytes();
        let indent = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
        let trimmed = &bytes[indent..];
        let mut kind = LINE_KIND_NORMAL;

        // YAML Front Matter（仅文档第 0 行 `---` 开启）
        if line_idx == 0 && trimmed == b"---" {
            in_front_matter = true;
            push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }
        if in_front_matter {
            if trimmed == b"---" || trimmed == b"..." {
                in_front_matter = false;
                push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
            } else if let Some(colon) = line.find(':') {
                push_span(&mut out, offset + indent, offset + colon, "property");
                push_span(&mut out, offset + colon, offset + colon + 1, "md.syntax");
                if colon + 1 < line.len() {
                    push_span(&mut out, offset + colon + 1, offset + line.len(), "string");
                }
            } else if !line.is_empty() {
                push_span(&mut out, offset + indent, offset + line.len(), "string");
            }
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 围栏代码块内部与闭合
        if let Some((fch, flen, lang, body_start)) = fence_state.as_ref() {
            let run = trimmed.iter().take_while(|&&b| b == *fch).count();
            if run >= *flen && trimmed[run..].iter().all(|b| b.is_ascii_whitespace()) {
                if !line.is_empty() {
                    push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
                }
                let lang = lang.clone();
                let body_start = *body_start;
                if !is_plain_lang(&lang) && body_start < offset {
                    fenced_blocks.push((lang, body_start..offset));
                }
                fence_state = None;
            } else if !line.is_empty() {
                push_span(&mut out, offset, offset + line.len(), "md.code.block");
            }
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 块级公式 `$$`
        if trimmed == b"$$" {
            in_math_block = !in_math_block;
            push_span(&mut out, offset + indent, offset + line.len(), "md.fence");
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }
        if in_math_block {
            if !line.is_empty() {
                push_span(&mut out, offset + indent, offset + line.len(), "md.math");
            }
            line_kinds.push(LINE_KIND_CODE);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 围栏代码块起始行（``` / ~~~）
        if trimmed.len() >= 3 && (trimmed[0] == b'`' || trimmed[0] == b'~') {
            let fch = trimmed[0];
            let run = trimmed.iter().take_while(|&&b| b == fch).count();
            if run >= 3 && (fch == b'~' || !trimmed[run..].contains(&b'`')) {
                let fence_end = offset + indent + run;
                push_span(&mut out, offset + indent, fence_end, "md.fence");
                let lang_raw = line[indent + run..].trim();
                let lang_token = lang_raw
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches('{')
                    .trim_matches('}');
                if fence_end < offset + line.len() {
                    push_span(&mut out, fence_end, offset + line.len(), "md.fence.lang");
                }
                fence_state = Some((fch, run, lang_token.to_string(), offset + line_len));
                line_kinds.push(LINE_KIND_CODE);
                offset += line_len;
                line_idx += 1;
                continue;
            }
        }

        // ATX 标题行（`# ` .. `###### `）：按 6 级分别着重渲染，弱化 `#` 标记，H1/H2 附加整行淡色带
        if trimmed.first() == Some(&b'#') {
            let hashes = trimmed.iter().take_while(|&&b| b == b'#').count();
            if (1..=6).contains(&hashes)
                && (hashes == trimmed.len() || trimmed[hashes] == b' ' || trimmed[hashes] == b'\t')
            {
                let (marker_name, title_name, h_kind) = match hashes {
                    1 => ("md.h1.marker", "md.h1", LINE_KIND_H1),
                    2 => ("md.h2.marker", "md.h2", LINE_KIND_H2),
                    3 => ("md.h3.marker", "md.h3", LINE_KIND_NORMAL),
                    4 => ("md.h4.marker", "md.h4", LINE_KIND_NORMAL),
                    5 => ("md.h5.marker", "md.h5", LINE_KIND_NORMAL),
                    _ => ("md.h6.marker", "md.h6", LINE_KIND_NORMAL),
                };
                let marker_end = offset + indent + hashes;
                push_span(&mut out, offset + indent, marker_end, marker_name);
                if marker_end < offset + line.len() {
                    push_span(&mut out, marker_end, offset + line.len(), title_name);
                }
                line_kinds.push(h_kind);
                offset += line_len;
                line_idx += 1;
                continue;
            }
        }

        // 分割线（`---` / `***` / `___`）
        if trimmed.len() >= 3
            && matches!(trimmed[0], b'-' | b'*' | b'_')
            && trimmed
                .iter()
                .all(|&b| b == trimmed[0] || b == b' ' || b == b'\t')
        {
            push_span(&mut out, offset + indent, offset + line.len(), "md.hr");
            line_kinds.push(LINE_KIND_NORMAL);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        // 表格对齐分隔行（`| --- | :---: |`）
        if trimmed.first() == Some(&b'|')
            && trimmed.contains(&b'-')
            && trimmed
                .iter()
                .all(|&b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
        {
            push_span(&mut out, offset + indent, offset + line.len(), "md.hr");
            line_kinds.push(LINE_KIND_NORMAL);
            offset += line_len;
            line_idx += 1;
            continue;
        }

        let mut scan_from = indent;
        let mut in_quote = false;

        // 脚注定义前缀 `[^id]:`
        if trimmed.starts_with(b"[^") {
            if let Some(rel) = line[indent + 2..].find("]:") {
                let end = indent + 2 + rel + 2;
                if end - indent <= 48 {
                    push_span(&mut out, offset + indent, offset + end, "md.footnote");
                    scan_from = end;
                }
            }
        } else if trimmed.first() == Some(&b'>') {
            // 引用前缀 (`> `)
            let mut q = indent;
            while q < bytes.len() && (bytes[q] == b'>' || bytes[q] == b' ') {
                q += 1;
            }
            push_span(&mut out, offset + indent, offset + q, "md.quote.marker");
            scan_from = q;
            in_quote = true;
        } else if trimmed.len() >= 2
            && matches!(trimmed[0], b'-' | b'*' | b'+')
            && matches!(trimmed[1], b' ' | b'\t')
        {
            // 无序列表 / 任务列表标记
            push_span(&mut out, offset + indent, offset + indent + 1, "md.list");
            scan_from = indent + 1;
            if bytes.len() >= indent + 5
                && bytes[indent + 2] == b'['
                && matches!(bytes[indent + 3], b' ' | b'x' | b'X')
                && bytes[indent + 4] == b']'
            {
                let box_style = if bytes[indent + 3] == b' ' {
                    "md.list"
                } else {
                    "md.task.done"
                };
                push_span(&mut out, offset + indent + 2, offset + indent + 5, box_style);
                scan_from = indent + 5;
            }
        } else {
            // 有序列表标记 (`1. `)
            let digits = trimmed.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0
                && digits <= 9
                && trimmed.get(digits).is_some_and(|&b| b == b'.' || b == b')')
                && trimmed
                    .get(digits + 1)
                    .is_some_and(|&b| b == b' ' || b == b'\t')
            {
                let m_end = indent + digits + 1;
                push_span(&mut out, offset + indent, offset + m_end, "md.list");
                scan_from = m_end;
            }
        }

        scan_inline_markdown(&mut out, offset, line, scan_from, in_quote);
        let _ = &mut kind;
        line_kinds.push(kind);
        offset += line_len;
        line_idx += 1;
    }

    // 文件末尾未闭合的围栏代码块同样参与后台语法高亮
    if let Some((_, _, lang, body_start)) = fence_state
        && !is_plain_lang(&lang) && body_start < text.len()
    {
        fenced_blocks.push((lang, body_start..text.len()));
    }

    ParsedMarkdownSource {
        highlights: out,
        line_kinds,
        fenced_blocks,
    }
}

/// 每个围栏代码块的 `syntect` 结果，按 (语言, 块内容) 的哈希记下，区间相对块起点。
pub(super) type FencedBlockCache = Arc<Mutex<HashMap<(u64, u64), Arc<SemanticHighlights>>>>;

/// 仅对 Markdown 文档内部的非纯文本围栏代码块调用 `syntect` 精准上色，
/// 外部标题/粗体/行内代码/链接等始终保留专属 `md.*` 高亮不被 TextMate 降级覆盖。
///
/// 内容没变的代码块直接复用 `cache` 里上次的结果：打一个字只重新上色正在改的那一块，
/// 不再每次把全篇几百个代码块都过一遍 `syntect`（大文档里那要好几个核跑满）。
/// 全部命中缓存时连 `SyntaxSet` 都不取，引擎照常空闲释放。
pub(super) fn splice_fenced_code_highlights(
    base: SemanticHighlights,
    fenced_blocks: &[(String, Range<usize>)],
    text: &str,
    cache: &FencedBlockCache,
) -> SemanticHighlights {
    if fenced_blocks.is_empty() {
        return base;
    }
    let previous = cache.lock().map(|c| c.clone()).unwrap_or_default();
    let mut current = HashMap::with_capacity(fenced_blocks.len());
    let mut syntaxes: Option<Arc<SyntaxSet>> = None;
    let mut parsed_blocks: Vec<(Range<usize>, SemanticHighlights)> =
        Vec::with_capacity(fenced_blocks.len());
    for (lang, range) in fenced_blocks {
        let Some(slice) = text.get(range.clone()) else {
            continue;
        };
        let key = hash_source_key(lang, slice);
        let spans = match current.get(&key).or_else(|| previous.get(&key)) {
            Some(hit) => Arc::clone(hit),
            None if is_mermaid_lang(lang) => Arc::new(super::mermaid::parse(slice)),
            None => {
                let set = syntaxes.get_or_insert_with(|| global_engine().acquire());
                let Some(syntax) = find_syntax(set, lang) else {
                    // 认不出的语言也记一笔空结果，免得每次按键都重新取引擎再查一遍
                    current.insert(key, Arc::new(Vec::new()));
                    continue;
                };
                Arc::new(parse_with_syntax(set, syntax, slice))
            }
        };
        current.insert(key, Arc::clone(&spans));
        if !spans.is_empty() {
            let shifted = spans
                .iter()
                .map(|(r, name)| (r.start + range.start..r.end + range.start, *name))
                .collect();
            parsed_blocks.push((range.clone(), shifted));
        }
    }
    // 只留当前文档里还在的块，缓存大小跟着文档走
    if let Ok(mut c) = cache.lock() {
        *c = current;
    }
    if parsed_blocks.is_empty() {
        return base;
    }

    let mut merged = SemanticHighlights::with_capacity(base.len() + parsed_blocks.len() * 24);
    let mut block_ix = 0usize;
    let mut block_emitted = false;
    for (range, name) in base {
        while block_ix < parsed_blocks.len() && parsed_blocks[block_ix].0.end <= range.start {
            if !block_emitted {
                merged.extend(parsed_blocks[block_ix].1.iter().cloned());
            }
            block_ix += 1;
            block_emitted = false;
        }
        if block_ix < parsed_blocks.len() {
            let block_range = &parsed_blocks[block_ix].0;
            if range.start >= block_range.start && range.end <= block_range.end {
                if !block_emitted {
                    merged.extend(parsed_blocks[block_ix].1.iter().cloned());
                    block_emitted = true;
                }
                continue;
            }
        }
        merged.push((range, name));
    }
    while block_ix < parsed_blocks.len() {
        if !block_emitted {
            merged.extend(parsed_blocks[block_ix].1.iter().cloned());
        }
        block_ix += 1;
        block_emitted = false;
    }
    merged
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
        // Mermaid 走内置轻量词法，不依赖引擎，小文档始终同步解析（首帧即有颜色）
        if text_str.len() <= SYNC_PARSE_MAX_BYTES
            && (is_mermaid_lang(self.language.as_ref())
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

#[cfg(test)]
mod fenced_cache_tests {
    use super::*;

    fn row_edit(start: usize, old_end: usize, new_end: usize) -> InputEdit {
        use gpui_kit::component::input::Point;
        InputEdit {
            start_byte: 0,
            old_end_byte: 0,
            new_end_byte: 0,
            start_position: Point::new(start, 3),
            old_end_position: Point::new(old_end, 0),
            new_end_position: Point::new(new_end, 0),
        }
    }

    fn kinds_after(kinds: &[u8], edit: InputEdit) -> Vec<u8> {
        let lk = SourceLineKinds::new();
        lk.set(Arc::new(kinds.to_vec()));
        shift_line_kinds(&lk, &edit);
        lk.kinds.borrow().as_ref().clone()
    }

    #[test]
    fn line_kinds_follow_inserted_and_removed_rows() {
        // 第 1 行内回车两次：新增两行，沿用其后一行的分类
        assert_eq!(kinds_after(&[1, 2, 3, 4], row_edit(1, 1, 3)), vec![1, 2, 3, 3, 3, 4]);
        // 从第 1 行删到第 3 行：三行并成一行
        assert_eq!(kinds_after(&[1, 2, 3, 4], row_edit(1, 3, 1)), vec![1, 2]);
        // 同一行内打字：行数不变，原样保留
        assert_eq!(kinds_after(&[1, 2, 3], row_edit(1, 1, 1)), vec![1, 2, 3]);
        // 在最后一行末尾回车：后面没有行可沿用，记为普通行
        assert_eq!(kinds_after(&[1, 2], row_edit(1, 1, 2)), vec![1, 2, 0]);
    }

    fn splice(text: &str, cache: &FencedBlockCache) -> SemanticHighlights {
        let parsed = parse_markdown_source(text);
        splice_fenced_code_highlights(parsed.highlights, &parsed.fenced_blocks, text, cache)
    }

    #[test]
    fn cached_fenced_block_highlights_match_a_fresh_pass() {
        let doc = "# T\n\n```rust\nfn a() { let x = 1; }\n```\n\ntext\n\n```python\ndef b():\n    return 2\n```\n";
        let cache = FencedBlockCache::default();
        let cold = splice(doc, &cache);
        assert_eq!(cache.lock().unwrap().len(), 2);
        assert_eq!(splice(doc, &cache), cold, "warm cache must give the same result");

        // 改其中一块：只有那一块的缓存换掉，结果和全新计算一致
        let edited = doc.replace("return 2", "return 42");
        let warm = splice(&edited, &cache);
        assert_eq!(warm, splice(&edited, &FencedBlockCache::default()));
        assert_eq!(cache.lock().unwrap().len(), 2, "stale entries are dropped");
        assert_ne!(warm, cold);
    }
}
