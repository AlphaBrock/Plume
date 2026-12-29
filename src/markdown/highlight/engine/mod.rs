//! 单实例可释放的 `syntect` + `two-face` 语法高亮引擎（200+ 语言）：
//! - 启动与浏览纯文本文档时完全不加载 `SyntaxSet`（堆占用 0 字节）；
//! - 首次解析代码块、进入非空源码模式或导出时按需加载唯一一份 `Arc<SyntaxSet>`；
//! - 空闲超过 `ENGINE_IDLE_TIMEOUT`（6 秒）或关闭全部文档时整块释放 `SyntaxSet`（连同内部已解压的
//!   `LazyContexts` 与已编译的 `fancy-regex` 状态机一起归还堆内存），同时保留轻量的渲染结果缓存，零闪烁。

mod input;
mod markdown_source;

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::component::input::HighlightStyleResolver;
use gpui_kit::HighlightStyle;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use super::palette::{is_current_dark, markdown_source_style, semantic_highlight_style};

pub use input::{
    SourceLineKinds, input_highlighter_factory, markdown_editor_highlighter_factory,
    markdown_line_decoration_provider,
};
#[cfg(test)]
pub(super) use markdown_source::{
    FencedBlockCache, parse_markdown_source, splice_fenced_code_highlights,
};

/// 语法引擎空闲释放阈值（秒）：静置阅读命中结果缓存时自动释放 `SyntaxSet`，避免长期占住数十至百 MB 堆内存。
const ENGINE_IDLE_TIMEOUT: Duration = Duration::from_secs(6);
/// 单行最大高亮字节数：超长压缩单行（minified JSON/JS/日志）直接跳过，杜绝 `fancy-regex` 回溯卡顿。
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;
/// 源码编辑器同步解析上限：仅在语法引擎已驻留且为增量小编辑（≤ 4KB）时同步解析；
/// 切换源码模式或引擎未加载时一律先用零正则快速词法秒出首帧高亮，再由后台线程无缝升级完整 syntect 高亮。
const SYNC_PARSE_MAX_BYTES: usize = 4 * 1024;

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

pub(super) fn is_builtin_lang(lang: &str) -> bool {
    canonical_lang(lang) == "mermaid" || super::spl::dialect_for_lang(lang).is_some()
}

pub(super) fn parse_builtin(lang: &str, text: &str) -> Option<SemanticHighlights> {
    if canonical_lang(lang) == "mermaid" {
        return Some(super::mermaid::parse(text));
    }
    super::spl::dialect_for_lang(lang).map(|dialect| super::spl::parse(dialect, text))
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
    // Mermaid / LogEase SPL / Splunk SPL 走内置轻量词法（syntect 语法包里没有），也不必为此加载 SyntaxSet
    if let Some(spans) = parse_builtin(language, text) {
        return spans;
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

#[cfg(test)]
pub(super) fn supports_syntax(language: &str) -> bool {
    if is_plain_lang(language) {
        return false;
    }
    if is_builtin_lang(language) {
        return true;
    }
    let syntaxes = global_engine().acquire();
    find_syntax(&syntaxes, language).is_some()
}

#[cfg(test)]
mod fenced_cache_tests {
    use super::*;
    use super::input::shift_line_kinds;
    use gpui_kit::component::input::InputEdit;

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
