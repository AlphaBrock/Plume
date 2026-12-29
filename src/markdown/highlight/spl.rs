//! LogEase SPL 与 Splunk SPL 轻量词法高亮及格式化引擎：
//! - 零外部运行时依赖、不加载 `SyntaxSet`，单遍扫描产出与 syntect 路径完全一致的语义区间，
//!   仅作用于代码块（WYSIWYG 代码块、源码模式围栏代码块、HTML/PDF 与 Word 导出代码块）；
//! - LogEase SPL 高亮规则与格式化逻辑移植自 LogeaseTools（支持 100+ 命令、函数调用、
//!   `[[ ... ]]` 子管道、`${var}` / `$var$` / `` `macro` ``、`//` / `/* */` / ```` ``` ```` 注释）；
//! - Splunk SPL 支持 Splunk Enterprise / Cloud / SPL2 常用命令、函数调用、`[ ... ]` 子搜索、
//!   ```` ``` ... ``` ```` 原生注释与 `` `comment(...)` `` 宏、相对时间修饰符、`$token$` 及标准管道缩进格式化。

use std::ops::Range;

/// 支持的 SPL 方言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplDialect {
    LogEase,
    Splunk,
}

/// 根据代码块语言标识识别 SPL 方言。
pub(crate) fn dialect_for_lang(lang: &str) -> Option<SplDialect> {
    let token = lang.split_whitespace().next().unwrap_or("");
    if token.eq_ignore_ascii_case("spl")
        || token.eq_ignore_ascii_case("logease")
        || token.eq_ignore_ascii_case("logease-spl")
        || token.eq_ignore_ascii_case("logease_spl")
        || token.eq_ignore_ascii_case("rizhiyi")
    {
        Some(SplDialect::LogEase)
    } else if token.eq_ignore_ascii_case("splunk")
        || token.eq_ignore_ascii_case("splunk-spl")
        || token.eq_ignore_ascii_case("splunk_spl")
        || token.eq_ignore_ascii_case("spl-splunk")
        || token.eq_ignore_ascii_case("spl2")
    {
        Some(SplDialect::Splunk)
    } else {
        None
    }
}

/// 当前语言是否支持内置代码格式化。
pub fn can_format_code(lang: &str) -> bool {
    dialect_for_lang(lang).is_some()
}

/// 按语言标识格式化代码文本；不支持的语言返回 `None`。
pub fn format_code(lang: &str, text: &str) -> Option<String> {
    match dialect_for_lang(lang)? {
        SplDialect::LogEase => Some(format_logease(text)),
        SplDialect::Splunk => Some(format_splunk(text)),
    }
}

// ==========================================
// 词表定义（已按 ASCII 小写排序，使用二分查找 O(log N)）
// ==========================================

/// LogEase SPL 内置命令（来自 LogeaseTools `spl_grammars.json` 与 `spl_editor.py`）。
const LOGEASE_COMMANDS: &[&str] = &[
    "_sleep", "_toscript", "accum", "addcoltotals", "addinfo", "addtotals", "append",
    "appendcols", "appendpipe", "autoregress", "bucket", "chart", "collect", "composite",
    "convert", "correlation", "dbxexec", "dbxlookup", "dbxoutput", "dbxquery", "dedup", "delete",
    "download", "esma", "eval", "eventstats", "fields", "filldown", "fillnull", "foreach",
    "format", "fromes", "fromkafka", "fromkafkapy", "fromsplunk", "gentimes", "geostats", "head",
    "history", "inputlookup", "iplocation", "join", "jpath", "kvextract", "ldapfetch",
    "ldapfilter", "ldapgroup", "ldapsearch", "ldaptestconnection", "limit", "loadjob", "localop",
    "lookup", "lookup2", "makecontinuous", "makemv", "makeresults", "map", "mcatalog", "mcollect",
    "metadata", "movingavg", "mpreview", "msearch", "mstats", "multireport", "multisearch",
    "mvcombine", "mvexpand", "nomv", "outputlookup", "parse", "parsehex", "partition", "rare",
    "rename", "replace", "rest", "reval", "rex", "rollingstd", "save", "search", "sendemail",
    "sort", "stats", "strcat", "streamstats", "table", "timechart", "timewrap", "top", "trace",
    "transaction", "transpose", "typeahead", "union", "unpivot", "untable", "where", "xpath",
];

/// Splunk Enterprise / Cloud / SPL2 搜索命令。
const SPLUNK_COMMANDS: &[&str] = &[
    "abstract", "accum", "addcoltotals", "addinfo", "addtotals", "analyzefields", "anomalies",
    "anomalousvalue", "anomalydetection", "append", "appendcols", "appendpipe", "arules",
    "associate", "autoregress", "bin", "branch", "bucket", "bucketdir", "chart", "cluster",
    "cofilter", "collect", "concurrency", "contingency", "convert", "correlate", "ctable",
    "datamodel", "dbinspect", "dbxlookup", "dbxoutput", "dbxquery", "dedup", "delete", "delta",
    "diff", "erex", "eval", "eventcount", "eventstats", "expand", "extract", "fieldformat",
    "fields", "fieldsummary", "filldown", "fillnull", "findtypes", "flatten", "folderize",
    "foreach", "format", "from", "fromjson", "gauge", "gentimes", "geom", "geomfilter",
    "geostats", "head", "highlight", "history", "iconify", "inputcsv", "inputintelligence",
    "inputlookup", "into", "iplocation", "join", "kmeans", "kv", "kvform", "loadjob", "localize",
    "localop", "lookup", "makecontinuous", "makemv", "makeresults", "map", "mcatalog", "mcollect",
    "metadata", "metasearch", "meventcollect", "mpreview", "msearch", "mstats", "multikv",
    "multisearch", "mvcombine", "mvexpand", "nomv", "noop", "outlier", "outputcsv", "outputlookup",
    "outputtext", "overlap", "pivot", "predict", "rangemap", "rare", "redistribute", "regex",
    "relevancy", "reltime", "rename", "replace", "require", "rest", "return", "reverse", "rex",
    "rtorder", "run", "runshellscript", "savedsearch", "script", "scrub", "search", "searchtxn",
    "select", "selfjoin", "sendalert", "sendemail", "set", "setfields", "sichart", "sirare",
    "sistats", "sitimechart", "sitop", "sort", "spath", "stats", "strcat", "streamstats", "table",
    "tags", "tail", "through", "timechart", "timewrap", "tojson", "top", "transaction",
    "transpose", "trendline", "tscollect", "tstats", "typeahead", "typelearner", "typer", "union",
    "uniq", "untable", "walklex", "where", "x11", "xmlkv", "xmlunescape", "xpath", "xyseries",
];

/// LogEase 查询段选项参数（`starttime="..."` 等）。
const LOGEASE_QUERY_OPTIONS: &[&str] = &["endtime", "index", "now", "starttime"];

/// Splunk 检索段常用元字段/修饰符（`index=main sourcetype=... earliest=-24h`）。
const SPLUNK_SEARCH_MODIFIERS: &[&str] = &[
    "earliest", "eventtype", "host", "index", "latest", "source", "sourcetype", "splunk_server",
    "tag",
];

/// Splunk 内置下划线元字段。
const SPLUNK_META_FIELDS: &[&str] = &[
    "_bkt", "_cd", "_index", "_indextime", "_raw", "_serial", "_si", "_sourcetype",
    "_subsecond", "_time",
];

/// 命令子句关键字（不区分大小写，不带 `=` 时生效）。
const LOGEASE_CLAUSE_KEYWORDS: &[&str] = &[
    "as", "by", "default", "endswith", "from", "in", "on", "output", "outputnew", "over",
    "startswith", "to", "where", "with",
];

const SPLUNK_CLAUSE_KEYWORDS: &[&str] = &[
    "as", "asc", "by", "desc", "from", "groupby", "in", "like", "output", "outputnew", "over",
    "sortby", "to", "where", "with",
];

/// 合法的时间跨度单位后缀（用于数字后如 `1h`、`5m`、`30d`、`500ms`、`1mon`）。
const TIMESPAN_UNITS: &[&str] = &[
    "d", "day", "days", "h", "hour", "hours", "hr", "hrs", "m", "min", "mins", "minute",
    "minutes", "mon", "mons", "month", "months", "ms", "ns", "q", "qtr", "qtrs", "quarter",
    "quarters", "s", "sec", "second", "seconds", "secs", "us", "w", "week", "weeks", "y", "year",
    "years", "yr", "yrs",
];

fn contains_ci(sorted_lower: &[&str], word: &str) -> bool {
    if word.len() > 32 || !word.is_ascii() {
        return false;
    }
    let mut buf = [0u8; 32];
    for (dst, &src) in buf.iter_mut().zip(word.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    let lower = std::str::from_utf8(&buf[..word.len()]).unwrap_or("");
    sorted_lower.binary_search(&lower).is_ok()
}

fn is_command(dialect: SplDialect, word: &str) -> bool {
    match dialect {
        SplDialect::LogEase => contains_ci(LOGEASE_COMMANDS, word),
        SplDialect::Splunk => contains_ci(SPLUNK_COMMANDS, word),
    }
}

fn is_clause_keyword(dialect: SplDialect, word: &str) -> bool {
    match dialect {
        SplDialect::LogEase => contains_ci(LOGEASE_CLAUSE_KEYWORDS, word),
        SplDialect::Splunk => contains_ci(SPLUNK_CLAUSE_KEYWORDS, word),
    }
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn next_char_step(text: &str, i: usize) -> usize {
    let b = text.as_bytes()[i];
    if b < 0x80 {
        1
    } else {
        text[i..].chars().next().map_or(1, char::len_utf8)
    }
}

fn push(out: &mut Vec<(Range<usize>, &'static str)>, range: Range<usize>, name: &'static str) {
    if range.is_empty() {
        return;
    }
    match out.last_mut() {
        Some((last, last_name)) if last.end == range.start && *last_name == name => {
            last.end = range.end;
        }
        Some((last, _)) if range.start < last.end => {}
        _ => out.push((range, name)),
    }
}

// ==========================================
// 语法高亮扫描器
// ==========================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum CmdMode {
    /// `eval` / `reval` / `fieldformat` / `where`：等号左侧是赋值字段而非命令选项
    EvalLike,
    /// `stats` / `chart` / `timechart` / `eventstats` / `streamstats` 等聚合命令（允许无括号 `count`）
    StatsLike,
    /// 常规流式/变换命令：`span=1h`、`type=left`、`field=_raw` 视为命令选项
    Standard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentPhase {
    /// 首段检索查询或 `| search ...` 后半段
    Query,
    /// 子管道 / 子搜索刚开启：首个词若为命令名则按命令高亮，否则按查询段处理
    SubStart,
    /// 紧跟管道符 `|`：下一个标识符为命令名
    ExpectCommand,
    /// 命令参数与表达式区
    CommandArgs(CmdMode),
}

fn cmd_phase_for(name: &str) -> SegmentPhase {
    if name.eq_ignore_ascii_case("search") {
        SegmentPhase::Query
    } else if name.eq_ignore_ascii_case("eval")
        || name.eq_ignore_ascii_case("reval")
        || name.eq_ignore_ascii_case("fieldformat")
        || name.eq_ignore_ascii_case("where")
    {
        SegmentPhase::CommandArgs(CmdMode::EvalLike)
    } else if name.eq_ignore_ascii_case("stats")
        || name.eq_ignore_ascii_case("eventstats")
        || name.eq_ignore_ascii_case("streamstats")
        || name.eq_ignore_ascii_case("chart")
        || name.eq_ignore_ascii_case("timechart")
        || name.eq_ignore_ascii_case("geostats")
        || name.eq_ignore_ascii_case("sistats")
        || name.eq_ignore_ascii_case("sichart")
        || name.eq_ignore_ascii_case("sitimechart")
        || name.eq_ignore_ascii_case("tstats")
        || name.eq_ignore_ascii_case("mstats")
    {
        SegmentPhase::CommandArgs(CmdMode::StatsLike)
    } else {
        SegmentPhase::CommandArgs(CmdMode::Standard)
    }
}

/// 扫描带反斜杠转义的引号字符串（`"` 或 `'`），返回闭合后的字节下标。
fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// 扫描 ```` ``` ... ``` ```` 注释（Splunk 内部不处理反斜杠转义），返回闭合后的字节下标。
fn scan_triple_backtick_comment(bytes: &[u8], start: usize, allow_escape: bool) -> usize {
    let mut i = start + 3;
    while i + 2 < bytes.len() {
        if allow_escape && bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if &bytes[i..i + 3] == b"```" {
            return i + 3;
        }
        i += 1;
    }
    bytes.len()
}

/// 扫描 `/* ... */` 块注释，返回闭合后的字节下标。
fn scan_block_comment(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

/// 扫描单行单反引号宏 `` `macro` `` / `` `macro(arg)` ``：
/// 不跨换行、不吞入 ```` ``` ```` 注释定界符，避免未闭合反引号破坏后续整段文本。
fn scan_single_backtick_macro(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 1;
    while j < bytes.len() {
        if bytes[j] == b'\n' || bytes[j..].starts_with(b"```") {
            return None;
        }
        if bytes[j] == b'`' {
            return (j > start + 1).then_some(j + 1);
        }
        j += 1;
    }
    None
}

/// 扫描 LogEase `${var}` 变量：不跨换行与管道符，防止未闭合 `${` 吞掉后续管道与引号。
fn scan_logease_brace_var(bytes: &[u8], start: usize) -> Option<usize> {
    let mut j = start + 2;
    while j < bytes.len() && !matches!(bytes[j], b'}' | b'\n' | b'|') {
        j += 1;
    }
    (bytes.get(j) == Some(&b'}')).then_some(j + 1)
}

/// 扫描 LogEase 行注释 `//[^|\n]*`。
fn scan_logease_line_comment(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 2;
    while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'|' {
        i += 1;
    }
    i
}

/// 扫描数字字面量、时间跨度（`1h`、`5m`、`30d`）与 Splunk 相对时间快照（`24h@h`）。
/// 返回 `Some(end)` 表示应当作为 `"number"` 高亮；若属于 IPv4（含两个及以上小数点）返回 `None` 及整段长度。
fn scan_number_or_timespan(bytes: &[u8], start: usize, dialect: SplDialect) -> (usize, bool) {
    let mut i = start;
    // 十六进制 0x...
    if bytes[i] == b'0' && matches!(bytes.get(i + 1), Some(b'x' | b'X')) {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
            j += 1;
        }
        if j > i + 2 && !bytes.get(j).is_some_and(|&c| is_ident_cont(c)) {
            return (j, true);
        }
    }

    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let mut dots = 0usize;
    while i < bytes.len() && bytes[i] == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        dots += 1;
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    // IPv4 / 版本号（如 10.0.0.1 或 192.168.1.0/24）：整体按正文处理，避免半截上色
    if dots >= 2 {
        if bytes.get(i) == Some(&b'/') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        return (i, false);
    }

    // 科学计数法（仅无时间单位时）
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        if j < bytes.len() && bytes[j].is_ascii_digit() {
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if !bytes.get(j).is_some_and(|&c| is_ident_cont(c)) {
                return (j, true);
            }
        }
    }

    // 时间跨度单位后缀（`1h`、`15m`、`30d`、`500ms`、`1mon`）
    if dots == 0 && i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        let u_start = i;
        let mut u_end = i;
        while u_end < bytes.len() && bytes[u_end].is_ascii_alphabetic() {
            u_end += 1;
        }
        let unit = std::str::from_utf8(&bytes[u_start..u_end]).unwrap_or("");
        if contains_ci(TIMESPAN_UNITS, unit) && !bytes.get(u_end).is_some_and(|&c| is_ident_cont(c))
        {
            i = u_end;
            // Splunk 相对时间对齐后缀（如 `-24h@h`、`-7d@w0`）
            if dialect == SplDialect::Splunk && bytes.get(i) == Some(&b'@') {
                let mut s = i + 1;
                while s < bytes.len() && bytes[s].is_ascii_alphanumeric() {
                    s += 1;
                }
                if s > i + 1 {
                    i = s;
                }
            }
            return (i, true);
        }
        // 数字后紧跟非时间单位字母（如 `5xx`、`2026-01-01` 中的非纯数字 token）：不半截染数字
        if bytes[u_start].is_ascii_alphabetic() {
            while u_end < bytes.len() && is_ident_cont(bytes[u_end]) {
                u_end += 1;
            }
            return (u_end, false);
        }
    }

    // 普通数字字面量
    (i, true)
}

/// 跳过水平空白，返回下一个非空格/制表符的下标。
fn skip_hws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

/// 解析 LogEase SPL 或 Splunk SPL 为有序、不重叠的 `(字节区间, 语义名)` 列表。
pub(super) fn parse(dialect: SplDialect, text: &str) -> Vec<(Range<usize>, &'static str)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let splunk_brackets = if dialect == SplDialect::Splunk {
        classify_splunk_brackets(bytes)
    } else {
        Vec::new()
    };
    let mut stack = vec![SegmentPhase::Query];
    let mut splunk_bracket_stack: Vec<bool> = Vec::new();
    let mut in_range_bracket = false;
    let mut at_query_start = true;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // 1. 注释：```...```、/*...*/、LogEase 的 //...
        if bytes[i..].starts_with(b"```") {
            let end = scan_triple_backtick_comment(bytes, i, dialect == SplDialect::LogEase);
            push(&mut out, i..end, "comment");
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let end = scan_block_comment(bytes, i);
            push(&mut out, i..end, "comment");
            i = end;
            continue;
        }
        if dialect == SplDialect::LogEase
            && bytes[i..].starts_with(b"//")
            && (i == 0 || bytes[i - 1] != b':')
        {
            let end = scan_logease_line_comment(bytes, i);
            push(&mut out, i..end, "comment");
            i = end;
            continue;
        }

        let is_first_token = at_query_start;
        at_query_start = false;

        // 2. 宏 `macro` / `macro(arg)` 与 Splunk `comment("...")`
        if b == b'`' {
            if let Some(end) = scan_single_backtick_macro(bytes, i) {
                let inner = std::str::from_utf8(&bytes[i + 1..end - 1])
                    .unwrap_or("")
                    .trim_start();
                let is_splunk_comment_macro = dialect == SplDialect::Splunk
                    && inner
                        .get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case("comment"))
                    && inner.as_bytes().get(7) == Some(&b'(');
                push(
                    &mut out,
                    i..end,
                    if is_splunk_comment_macro {
                        "comment"
                    } else {
                        "variable.shell"
                    },
                );
                i = end;
                continue;
            }
            push(&mut out, i..i + 1, "punctuation");
            i += 1;
            continue;
        }

        // 3. 字符串 `"..."` 与单引号字段 `'...'`
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            push(&mut out, i..end, "string");
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(bytes, i, b'\'');
            push(&mut out, i..end, "property");
            i = end;
            continue;
        }

        // 4. 变量：LogEase `${var}`、Splunk/LogEase `$token$`、`foreach` 占位符 `<<FIELD>>`
        if b == b'$' {
            if bytes[i..].starts_with(b"${") {
                if let Some(end) = scan_logease_brace_var(bytes, i) {
                    push(&mut out, i..end, "variable.shell");
                    i = end;
                    continue;
                }
            } else if bytes.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
                let mut j = i + 2;
                while j < bytes.len() && (is_ident_cont(bytes[j]) || bytes[j] == b'.') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'$') {
                    push(&mut out, i..j + 1, "variable.shell");
                    i = j + 1;
                    continue;
                }
            }
        }
        if bytes[i..].starts_with(b"<<") && bytes.get(i + 2).is_some_and(|&c| is_ident_start(c)) {
            let mut j = i + 3;
            while j < bytes.len() && is_ident_cont(bytes[j]) {
                j += 1;
            }
            if bytes[j..].starts_with(b">>") {
                push(&mut out, i..j + 2, "variable.shell");
                i = j + 2;
                continue;
            }
        }

        // 5. 子管道 / 子搜索方括号
        if dialect == SplDialect::LogEase && bytes[i..].starts_with(b"[[") {
            push(&mut out, i..i + 2, "title");
            stack.push(SegmentPhase::SubStart);
            i += 2;
            continue;
        }
        if dialect == SplDialect::LogEase && bytes[i..].starts_with(b"]]") {
            push(&mut out, i..i + 2, "title");
            if stack.len() > 1 {
                stack.pop();
            }
            i += 2;
            continue;
        }
        if dialect == SplDialect::Splunk && b == b'[' {
            let is_sub = is_classified_subsearch(&splunk_brackets, i);
            splunk_bracket_stack.push(is_sub);
            if is_sub {
                push(&mut out, i..i + 1, "title");
                stack.push(SegmentPhase::SubStart);
            } else {
                push(&mut out, i..i + 1, "punctuation.bracket");
            }
            i += 1;
            continue;
        }
        if dialect == SplDialect::Splunk && b == b']' {
            if splunk_bracket_stack.pop() == Some(true) {
                push(&mut out, i..i + 1, "title");
                if stack.len() > 1 {
                    stack.pop();
                }
            } else {
                push(&mut out, i..i + 1, "punctuation.bracket");
            }
            i += 1;
            continue;
        }

        // 6. 管道符 `|` 与逻辑或 `||`
        if bytes[i..].starts_with(b"||") {
            push(&mut out, i..i + 2, "operator");
            i += 2;
            continue;
        }
        if b == b'|' {
            push(&mut out, i..i + 1, "operator");
            if let Some(top) = stack.last_mut() {
                *top = SegmentPhase::ExpectCommand;
            }
            in_range_bracket = false;
            i += 1;
            continue;
        }

        // 7. Splunk 相对时间修饰符（`-24h@h`、`+1h`、`@d`）
        if dialect == SplDialect::Splunk {
            if matches!(b, b'-' | b'+')
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
                && (i == 0 || matches!(bytes[i - 1], b'=' | b' ' | b'\t' | b'(' | b','))
            {
                let (end, is_num) = scan_number_or_timespan(bytes, i + 1, dialect);
                // 仅当包含时间单位或 `@` 对齐时把符号一并归为相对时间字面量，普通 `-10` 仍将 `-` 标为运算符
                let has_time_suffix = bytes[i + 1..end]
                    .iter()
                    .any(|c| c.is_ascii_alphabetic() || *c == b'@');
                if is_num && has_time_suffix {
                    push(&mut out, i..end, "number");
                    i = end;
                    continue;
                }
            }
            if b == b'@'
                && bytes.get(i + 1).is_some_and(u8::is_ascii_alphabetic)
                && (i == 0 || matches!(bytes[i - 1], b'=' | b' ' | b'\t' | b'(' | b','))
            {
                let mut end = i + 1;
                while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                    end += 1;
                }
                push(&mut out, i..end, "number");
                i = end;
                continue;
            }
        }

        // 8. 路径字面量（如 LogEase `rest /api/v3/alerts/`、`save /tmp/a.csv`）：
        // 仅在非 eval/where 表达式区且确实形如多段路径或文件扩展名时跳过，避免误吞 `a /2` 或 `a /len(b)`
        if b == b'/'
            && !matches!(stack.last(), Some(SegmentPhase::CommandArgs(CmdMode::EvalLike)))
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes
                .get(i + 1)
                .is_some_and(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
        {
            let mut end = i + 1;
            let mut has_nested_slash = false;
            let mut has_file_dot = false;
            let mut has_paren = false;
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !matches!(bytes[end], b'|' | b')' | b']' | b',')
            {
                if bytes[end] == b'/' {
                    has_nested_slash = true;
                } else if bytes[end] == b'.'
                    && bytes.get(end + 1).is_some_and(u8::is_ascii_alphabetic)
                {
                    has_file_dot = true;
                } else if bytes[end] == b'(' {
                    has_paren = true;
                    break;
                }
                end += 1;
            }
            if !has_paren && (has_nested_slash || has_file_dot) {
                i = end;
                continue;
            }
        }

        // 9. 多字符 / 单字符运算符与标点
        if bytes[i..].starts_with(b"==")
            || bytes[i..].starts_with(b"!=")
            || bytes[i..].starts_with(b"<>")
            || bytes[i..].starts_with(b">=")
            || bytes[i..].starts_with(b"<=")
            || bytes[i..].starts_with(b"&&")
        {
            push(&mut out, i..i + 2, "operator");
            i += 2;
            continue;
        }
        if matches!(
            b,
            b'=' | b'>' | b'<' | b'!' | b'+' | b'-' | b'*' | b'/' | b'%' | b':' | b'?'
        ) {
            push(&mut out, i..i + 1, "operator");
            i += 1;
            continue;
        }
        if matches!(b, b'(' | b')' | b'{' | b'}' | b'[' | b']') {
            if dialect == SplDialect::LogEase && matches!(stack.last(), Some(SegmentPhase::Query)) {
                if matches!(b, b'[' | b'{') {
                    in_range_bracket = true;
                } else if matches!(b, b']' | b'}') {
                    in_range_bracket = false;
                }
            }
            push(&mut out, i..i + 1, "punctuation.bracket");
            i += 1;
            continue;
        }
        if matches!(b, b',' | b';') {
            push(&mut out, i..i + 1, "punctuation.delimiter");
            i += 1;
            continue;
        }

        // 10. 数字与时间跨度
        if b.is_ascii_digit() {
            let (end, is_num) = scan_number_or_timespan(bytes, i, dialect);
            if is_num {
                push(&mut out, i..end, "number");
            }
            i = end;
            continue;
        }

        // 11. 标识符、命令、函数、关键字、字段、选项、常量
        if is_ident_start(b) {
            let mut end = i + 1;
            while end < bytes.len() {
                let c = bytes[end];
                if is_ident_cont(c)
                    || (c == b'.' && bytes.get(end + 1).is_some_and(|&n| is_ident_start(n)))
                {
                    end += 1;
                } else {
                    break;
                }
            }
            let word = std::str::from_utf8(&bytes[i..end]).unwrap_or("");
            let next_after_ws = skip_hws(bytes, end);
            let immediate_paren = bytes.get(end) == Some(&b'(');
            let followed_by_colon = bytes.get(end) == Some(&b':');
            let followed_by_assign = bytes.get(next_after_ws) == Some(&b'=')
                && bytes.get(next_after_ws + 1) != Some(&b'=');
            let followed_by_cmp = followed_by_assign
                || bytes
                    .get(next_after_ws..)
                    .is_some_and(|rest| {
                        rest.starts_with(b"!=")
                            || rest.starts_with(b">=")
                            || rest.starts_with(b"<=")
                            || rest.starts_with(b">")
                            || rest.starts_with(b"<")
                    });

            let mut phase = *stack.last().unwrap_or(&SegmentPhase::Query);
            let mut next_phase = phase;

            // 子管道/子搜索起始：若首个单词是命令名（且非 `field:val`、`opt=val`、`fn()`），按命令处理
            if phase == SegmentPhase::SubStart {
                if is_command(dialect, word)
                    && !followed_by_colon
                    && !followed_by_assign
                    && !immediate_paren
                {
                    phase = SegmentPhase::ExpectCommand;
                } else {
                    phase = SegmentPhase::Query;
                    next_phase = SegmentPhase::Query;
                }
            } else if is_first_token
                && phase == SegmentPhase::Query
                && word.eq_ignore_ascii_case("search")
                && !followed_by_colon
                && !followed_by_assign
                && !immediate_paren
            {
                // 段首显式 `search index=main | ...`（无前置 `|`）
                phase = SegmentPhase::ExpectCommand;
            }

            let semantic: Option<&'static str> = match phase {
                SegmentPhase::ExpectCommand => {
                    next_phase = cmd_phase_for(word);
                    Some("type")
                }
                SegmentPhase::Query => {
                    if matches!(word, "AND" | "OR" | "NOT" | "XOR")
                        || (dialect == SplDialect::LogEase && in_range_bracket && word == "TO")
                        || (dialect == SplDialect::Splunk && word == "IN")
                    {
                        Some("keyword")
                    } else if matches!(word, "true" | "false" | "null" | "TRUE" | "FALSE" | "NULL")
                    {
                        Some("constant")
                    } else if dialect == SplDialect::LogEase {
                        if followed_by_assign && contains_ci(LOGEASE_QUERY_OPTIONS, word) {
                            Some("attribute")
                        } else if followed_by_colon || followed_by_assign {
                            Some("property")
                        } else {
                            None
                        }
                    } else {
                        // Splunk 检索段
                        if immediate_paren && matches!(word, "TERM" | "CASE" | "PREFIX") {
                            Some("function")
                        } else if followed_by_cmp {
                            if contains_ci(SPLUNK_SEARCH_MODIFIERS, word) {
                                Some("attribute")
                            } else {
                                Some("property")
                            }
                        } else if contains_ci(SPLUNK_META_FIELDS, word) {
                            Some("property")
                        } else {
                            None
                        }
                    }
                }
                SegmentPhase::CommandArgs(mode) => {
                    if matches!(word, "AND" | "OR" | "NOT" | "XOR")
                        || (dialect == SplDialect::Splunk && word == "IN")
                    {
                        Some("keyword")
                    } else if immediate_paren {
                        Some("function")
                    } else if matches!(word, "true" | "false" | "null" | "TRUE" | "FALSE" | "NULL")
                    {
                        Some("constant")
                    } else if followed_by_assign {
                        match mode {
                            CmdMode::Standard | CmdMode::StatsLike => Some("attribute"),
                            CmdMode::EvalLike => {
                                if dialect == SplDialect::Splunk
                                    && contains_ci(SPLUNK_META_FIELDS, word)
                                {
                                    Some("property")
                                } else {
                                    None
                                }
                            }
                        }
                    } else if is_clause_keyword(dialect, word) {
                        Some("keyword")
                    } else if mode == CmdMode::StatsLike && word.eq_ignore_ascii_case("count") {
                        // `stats count by host`（聚合命令内的无括号聚合函数）
                        Some("function")
                    } else if dialect == SplDialect::Splunk && contains_ci(SPLUNK_META_FIELDS, word)
                    {
                        Some("property")
                    } else {
                        None
                    }
                }
                SegmentPhase::SubStart => None,
            };

            if let Some(name) = semantic {
                push(&mut out, i..end, name);
            }
            if let Some(top) = stack.last_mut() {
                *top = next_phase;
            }
            i = end;
            continue;
        }

        // 其余字符（含多字节 UTF-8、`.` 等）安全推进
        i += next_char_step(text, i);
    }

    out
}

/// 单遍 O(N) 预分类 Splunk 文本中每个 `[` 属于子搜索（true）还是数组字面量 / 下标访问（false）。
/// 返回按 `[` 字节下标严格递增排列的 `(open_idx, is_subsearch)` 列表，彻底杜绝嵌套 `[` 引发的 O(N^2) 扫描。
fn classify_splunk_brackets(bytes: &[u8]) -> Vec<(usize, bool)> {
    if !bytes.contains(&b'[') {
        return Vec::new();
    }
    struct OpenBracket {
        slot: usize,
        starts_like_subsearch: bool,
        non_subsearch_ctx: bool,
        has_top_pipe: bool,
    }
    let mut results: Vec<(usize, bool)> = Vec::new();
    let mut stack: Vec<OpenBracket> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i..].starts_with(b"```") {
            i = scan_triple_backtick_comment(bytes, i, false);
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            i = scan_block_comment(bytes, i);
            continue;
        }
        match bytes[i] {
            b'"' => {
                i = scan_quoted(bytes, i, b'"');
                continue;
            }
            b'\'' => {
                i = scan_quoted(bytes, i, b'\'');
                continue;
            }
            b'`' => {
                if let Some(end) = scan_single_backtick_macro(bytes, i) {
                    i = end;
                    continue;
                }
            }
            b'[' => {
                // 紧贴标识符/闭合括号/引号（如 `items[0]`、`a[0][1]`、`fn()[0]`）或值上下文（`=`/`(`/`,`/`:`/`[` 后）默认按非子搜索处理
                let attached = i > 0
                    && (is_ident_cont(bytes[i - 1])
                        || matches!(bytes[i - 1], b']' | b')' | b'"' | b'\''));
                let mut prev = i;
                while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
                    prev -= 1;
                }
                let after_value_ctx =
                    prev > 0 && matches!(bytes[prev - 1], b'=' | b'(' | b',' | b':' | b'[');

                // 检查括号内首个 token 是否明确为 `|` 或 Splunk 命令（如 `[| inputlookup ...]`、`[search ...]`）
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let starts_like_subsearch = if bytes.get(j) == Some(&b'|') {
                    true
                } else if bytes.get(j).is_some_and(|&c| is_ident_start(c)) {
                    let mut e = j + 1;
                    while e < bytes.len() && is_ident_cont(bytes[e]) {
                        e += 1;
                    }
                    let first_word = std::str::from_utf8(&bytes[j..e]).unwrap_or("");
                    is_command(SplDialect::Splunk, first_word)
                        && bytes
                            .get(e)
                            .is_some_and(|&c| c.is_ascii_whitespace() || c == b'|')
                } else {
                    false
                };

                let slot = results.len();
                results.push((i, false));
                stack.push(OpenBracket {
                    slot,
                    starts_like_subsearch,
                    non_subsearch_ctx: attached || after_value_ctx,
                    has_top_pipe: false,
                });
            }
            b']' => {
                if let Some(open) = stack.pop() {
                    results[open.slot].1 =
                        open.starts_like_subsearch || open.has_top_pipe || !open.non_subsearch_ctx;
                }
            }
            b'|' => {
                if bytes.get(i + 1) == Some(&b'|') {
                    i += 2;
                    continue;
                }
                if let Some(top) = stack.last_mut() {
                    top.has_top_pipe = true;
                }
            }
            _ => {}
        }
        i += 1;
    }

    for open in stack {
        results[open.slot].1 =
            open.starts_like_subsearch || open.has_top_pipe || !open.non_subsearch_ctx;
    }
    results
}

#[inline]
fn is_classified_subsearch(table: &[(usize, bool)], open_idx: usize) -> bool {
    table
        .binary_search_by_key(&open_idx, |&(idx, _)| idx)
        .is_ok_and(|pos| table[pos].1)
}

// ==========================================
// 格式化器（LogEase SPL & Splunk SPL）
// ==========================================

fn trim_trailing_hws(out: &mut String) {
    while out.ends_with([' ', '\t']) {
        out.pop();
    }
}

fn trim_trailing_ws_and_blank_lines(out: &mut String) {
    while out.ends_with([' ', '\t', '\n', '\r']) {
        out.pop();
    }
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level * 4 {
        out.push(' ');
    }
}

/// 格式化 LogEase SPL：
/// - 按 `|` 换行（紧贴命令名 `|stats` / `|eval`，与 LogeaseTools `format_spl_text` 风格一致）；
/// - `[[ ... ]]` 子管道按 4 空格逐层缩进；
/// - 完整保护双引号字符串、单引号字段、宏、`${var}`、`$var$` 与 `//` / `/* */` / ```` ``` ```` 注释内容不被拆分；
/// - 保持幂等（重复格式化输出完全一致）。
pub fn format_logease(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let bytes = normalized.as_bytes();
    let mut out = String::with_capacity(normalized.len() + 32);
    let mut indent_level = 0usize;
    let mut i = 0usize;

    // 跳过开头空白
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }

    while i < bytes.len() {
        let b = bytes[i];

        // 注释与字面量原样保留
        if bytes[i..].starts_with(b"```") {
            let end = scan_triple_backtick_comment(bytes, i, true);
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let end = scan_block_comment(bytes, i);
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"//") && (i == 0 || bytes[i - 1] != b':') {
            let end = scan_logease_line_comment(bytes, i);
            out.push_str(normalized[i..end].trim_end_matches([' ', '\t']));
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(bytes, i, b'\'');
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if b == b'`'
            && let Some(end) = scan_single_backtick_macro(bytes, i)
        {
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"${")
            && let Some(end) = scan_logease_brace_var(bytes, i)
        {
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }

        // 子管道起始 `[[`
        if bytes[i..].starts_with(b"[[") {
            trim_trailing_hws(&mut out);
            if !out.is_empty() && !out.ends_with(['\n', '(', '[']) {
                out.push(' ');
            }
            out.push_str("[[");
            indent_level += 1;
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push('\n');
            push_indent(&mut out, indent_level);
            continue;
        }

        // 子管道结束 `]]`
        if bytes[i..].starts_with(b"]]") {
            indent_level = indent_level.saturating_sub(1);
            trim_trailing_ws_and_blank_lines(&mut out);
            if !out.is_empty() {
                out.push('\n');
                push_indent(&mut out, indent_level);
            }
            out.push_str("]]");
            i += 2;
            // 若紧跟换行前仅剩水平空白，一并吸收
            let after = skip_hws(bytes, i);
            if after < bytes.len() && bytes[after] == b'\n' {
                i = after;
            }
            continue;
        }

        // 逻辑或 `||` 保持原样
        if bytes[i..].starts_with(b"||") {
            out.push_str("||");
            i += 2;
            continue;
        }

        // 管道符 `|`：换行并按当前层缩进，紧贴后续命令名（`|stats`）
        if b == b'|' {
            trim_trailing_ws_and_blank_lines(&mut out);
            if !out.is_empty() {
                out.push('\n');
                push_indent(&mut out, indent_level);
            }
            out.push('|');
            i += 1;
            let after = skip_hws(bytes, i);
            if after < bytes.len() && is_ident_start(bytes[after]) {
                i = after;
            }
            continue;
        }

        // 保留正文内的手动换行并统一行尾空白与缩进
        if b == b'\n' {
            trim_trailing_hws(&mut out);
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            // 折叠连续空行；若下一非空 token 是 `|` 或 `]]`，交给对应分支统一换行
            let mut look = i;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if look >= bytes.len()
                || (bytes[look] == b'|' && bytes.get(look + 1) != Some(&b'|'))
                || bytes[look..].starts_with(b"]]")
            {
                i = look;
                continue;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
                push_indent(&mut out, indent_level);
            }
            continue;
        }

        let step = next_char_step(&normalized, i);
        out.push_str(&normalized[i..i + step]);
        i += step;
    }

    trim_trailing_ws_and_blank_lines(&mut out);
    out
}

/// 格式化 Splunk SPL（对齐 Splunk Web `Ctrl+\` / `Ctrl+Shift+F` 自动排版风格）：
/// - 每级管道 `| cmd` 独占一行，管道符与命令之间保留单个空格；
/// - `[ ... ]` 子搜索另起一行并按 4 空格逐层缩进（行内 SPL2 数组字面量如 `[1, 2, 3]` 保持行内）；
/// - 完整保护双引号字符串、单引号字段、宏、```` ``` ... ``` ```` 原生注释与 `/* */` 注释；
/// - 保持幂等（重复格式化输出完全一致）。
pub fn format_splunk(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let bytes = normalized.as_bytes();
    let splunk_brackets = classify_splunk_brackets(bytes);
    let mut out = String::with_capacity(normalized.len() + 32);
    let mut indent_level = 0usize;
    let mut bracket_stack: Vec<bool> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }

    while i < bytes.len() {
        let b = bytes[i];

        // 注释与字面量原样保留
        if bytes[i..].starts_with(b"```") {
            let end = scan_triple_backtick_comment(bytes, i, false);
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            let end = scan_block_comment(bytes, i);
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if b == b'"' {
            let end = scan_quoted(bytes, i, b'"');
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if b == b'\'' {
            let end = scan_quoted(bytes, i, b'\'');
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }
        if b == b'`'
            && let Some(end) = scan_single_backtick_macro(bytes, i)
        {
            out.push_str(&normalized[i..end]);
            i = end;
            continue;
        }

        // 子搜索 `[ ... ]` vs 行内数组/下标 `[1, 2, 3]` / `items[0]`
        if b == b'[' {
            if is_classified_subsearch(&splunk_brackets, i) {
                bracket_stack.push(true);
                indent_level += 1;
                trim_trailing_ws_and_blank_lines(&mut out);
                if !out.is_empty() {
                    out.push('\n');
                    push_indent(&mut out, indent_level);
                }
                out.push('[');
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
            } else {
                bracket_stack.push(false);
                out.push('[');
                i += 1;
            }
            continue;
        }
        if b == b']' {
            if bracket_stack.pop() == Some(true) {
                trim_trailing_ws_and_blank_lines(&mut out);
                out.push(']');
                indent_level = indent_level.saturating_sub(1);
                i += 1;
                let after = skip_hws(bytes, i);
                if after < bytes.len() && bytes[after] == b'\n' {
                    i = after;
                }
            } else {
                out.push(']');
                i += 1;
            }
            continue;
        }

        // 逻辑或 `||` 保持原样
        if bytes[i..].starts_with(b"||") {
            out.push_str("||");
            i += 2;
            continue;
        }

        // 管道符 `|`：换行并按当前层缩进，管道后统一单空格（`| stats`）
        if b == b'|' {
            if out.ends_with('[') {
                // 子搜索以生成命令开头：`[| inputlookup ...`
                out.push('|');
            } else {
                trim_trailing_ws_and_blank_lines(&mut out);
                if !out.is_empty() {
                    out.push('\n');
                    push_indent(&mut out, indent_level);
                }
                out.push('|');
            }
            i += 1;
            let after = skip_hws(bytes, i);
            i = after;
            if i < bytes.len() && !matches!(bytes[i], b'\n' | b']') {
                out.push(' ');
            }
            continue;
        }

        // 换行：若紧接管道、子搜索开关则交由对应分支处理；否则保留手动换行（如独立注释行、多行 eval）
        if b == b'\n' {
            trim_trailing_hws(&mut out);
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            let mut look = i;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if look >= bytes.len()
                || (bytes[look] == b'|' && bytes.get(look + 1) != Some(&b'|'))
                || (bytes[look] == b'[' && is_classified_subsearch(&splunk_brackets, look))
                || (bytes[look] == b']' && bracket_stack.last() == Some(&true))
            {
                i = look;
                continue;
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
                push_indent(&mut out, indent_level);
            }
            continue;
        }

        let step = next_char_step(&normalized, i);
        out.push_str(&normalized[i..i + step]);
        i += step;
    }

    trim_trailing_ws_and_blank_lines(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named<'a>(src: &'a str, spans: &[(Range<usize>, &'static str)]) -> Vec<(&'a str, &'static str)> {
        spans.iter().map(|(r, n)| (&src[r.clone()], *n)).collect()
    }

    fn assert_well_formed(src: &str, spans: &[(Range<usize>, &'static str)]) {
        let mut prev = 0usize;
        for (r, _) in spans {
            assert!(
                r.start >= prev && r.start < r.end && r.end <= src.len(),
                "invalid span {r:?} after {prev} in {src:?}"
            );
            assert!(src.is_char_boundary(r.start) && src.is_char_boundary(r.end));
            prev = r.end;
        }
    }

    #[test]
    fn sorted_vocabularies_for_binary_search() {
        for (name, list) in [
            ("LOGEASE_COMMANDS", LOGEASE_COMMANDS),
            ("SPLUNK_COMMANDS", SPLUNK_COMMANDS),
            ("LOGEASE_QUERY_OPTIONS", LOGEASE_QUERY_OPTIONS),
            ("SPLUNK_SEARCH_MODIFIERS", SPLUNK_SEARCH_MODIFIERS),
            ("SPLUNK_META_FIELDS", SPLUNK_META_FIELDS),
            ("LOGEASE_CLAUSE_KEYWORDS", LOGEASE_CLAUSE_KEYWORDS),
            ("SPLUNK_CLAUSE_KEYWORDS", SPLUNK_CLAUSE_KEYWORDS),
            ("TIMESPAN_UNITS", TIMESPAN_UNITS),
        ] {
            for w in list.windows(2) {
                assert!(w[0] < w[1], "{name} not strictly sorted at {w:?}");
            }
        }
    }

    #[test]
    fn logease_highlights_commands_keywords_functions_and_sub_pipelines() {
        let src = r#"starttime="now-1h" appname:nginx AND status:>=500
| stats count() as cnt, avg(resp_time) as avg_rt by hostname
| timechart span=1h avg(resp_time)
| eval msg=if(cnt > 10, "stats by as", 'field name'), x=${limit}
| join type=left hostname [[ | inputlookup hosts.csv ]] /* 块注释 */ // 行注释"#;
        let sp = parse(SplDialect::LogEase, src);
        assert_well_formed(src, &sp);
        let t = named(src, &sp);
        for want in [
            ("starttime", "attribute"),
            ("\"now-1h\"", "string"),
            ("appname", "property"),
            ("AND", "keyword"),
            ("status", "property"),
            ("500", "number"),
            ("stats", "type"),
            ("count", "function"),
            ("as", "keyword"),
            ("avg", "function"),
            ("by", "keyword"),
            ("timechart", "type"),
            ("span", "attribute"),
            ("1h", "number"),
            ("eval", "type"),
            ("if", "function"),
            ("\"stats by as\"", "string"),
            ("'field name'", "property"),
            ("${limit}", "variable.shell"),
            ("join", "type"),
            ("type", "attribute"),
            ("[[", "title"),
            ("inputlookup", "type"),
            ("]]", "title"),
            ("/* 块注释 */", "comment"),
            ("// 行注释", "comment"),
        ] {
            assert!(t.contains(&want), "missing {want:?} in {t:?}");
        }
        // 字符串内的关键字不应被拆开着色
        assert!(!t.iter().any(|(w, k)| *w == "stats" && *k != "type"));
    }

    #[test]
    fn logease_highlights_macros_foreach_and_triple_backtick_comments() {
        let src = "* | foreach a* [[ eval <<FIELD>>=<<FIELD>>+1 ]] | map \"search a:$x$\" | `my_macro(1)` ``` 注释 ```";
        let sp = parse(SplDialect::LogEase, src);
        assert_well_formed(src, &sp);
        let t = named(src, &sp);
        assert!(t.contains(&("foreach", "type")), "{t:?}");
        assert!(t.contains(&("eval", "type")), "{t:?}");
        assert!(t.contains(&("<<FIELD>>", "variable.shell")), "{t:?}");
        assert!(t.contains(&("`my_macro(1)`", "variable.shell")), "{t:?}");
        assert!(t.contains(&("``` 注释 ```", "comment")), "{t:?}");
    }

    #[test]
    fn splunk_highlights_commands_functions_comments_subsearches_and_times() {
        let src = r#"index=security sourcetype=access_combined earliest=-24h@h latest=now status>=500
``` find top attackers ```
`comment("legacy doc")`
[ search index=threat_intel | return 10 src_ip ]
| eval risk=case(status>=500, "high", true(), "low"), ts=strftime(_time, "%F")
| stats count AS total, dc(src_ip) AS uv, p95(latency) AS p95_ms BY host
| where total > 10 AND host IN ("web1", "web2") AND NOT isnull(host)
| lookup geo ip AS src_ip OUTPUT country
| eval tag=$form.env$ | `alert_macro(5)`"#;
        let sp = parse(SplDialect::Splunk, src);
        assert_well_formed(src, &sp);
        let t = named(src, &sp);
        for want in [
            ("index", "attribute"),
            ("sourcetype", "attribute"),
            ("earliest", "attribute"),
            ("-24h@h", "number"),
            ("latest", "attribute"),
            ("status", "property"),
            ("500", "number"),
            ("``` find top attackers ```", "comment"),
            ("`comment(\"legacy doc\")`", "comment"),
            ("[", "title"),
            ("search", "type"),
            ("return", "type"),
            ("]", "title"),
            ("eval", "type"),
            ("case", "function"),
            ("true", "function"),
            ("strftime", "function"),
            ("_time", "property"),
            ("stats", "type"),
            ("count", "function"),
            ("AS", "keyword"),
            ("dc", "function"),
            ("p95", "function"),
            ("BY", "keyword"),
            ("where", "type"),
            ("IN", "keyword"),
            ("isnull", "function"),
            ("lookup", "type"),
            ("OUTPUT", "keyword"),
            ("$form.env$", "variable.shell"),
            ("`alert_macro(5)`", "variable.shell"),
        ] {
            assert!(t.contains(&want), "missing {want:?} in {t:?}");
        }
    }

    #[test]
    fn format_logease_matches_logeasetools_layout_and_preserves_strings_and_comments() {
        assert_eq!(
            format_logease("index=a | stats count by host"),
            "index=a\n|stats count by host"
        );
        let complex = r#"appname:nginx AND tag:"prod-gateway" | eval status_group=if(status>=500,"5xx | err",if(status>=400,"4xx","ok")) | stats count() as total by status_group | where total > 10 || total == 0 | join a[[ | inputlookup ip.csv | fields a ]] | limit 20"#;
        let formatted = format_logease(complex);
        let expected = concat!(
            "appname:nginx AND tag:\"prod-gateway\"\n",
            "|eval status_group=if(status>=500,\"5xx | err\",if(status>=400,\"4xx\",\"ok\"))\n",
            "|stats count() as total by status_group\n",
            "|where total > 10 || total == 0\n",
            "|join a [[\n",
            "    |inputlookup ip.csv\n",
            "    |fields a\n",
            "]]\n",
            "|limit 20",
        );
        assert_eq!(formatted, expected);
        // 幂等性校验
        assert_eq!(format_logease(&formatted), formatted);
    }

    #[test]
    fn format_splunk_matches_splunk_auto_format_and_is_idempotent() {
        let single = r#"index=security action=failure [ search index=auth_failures | stats count by user | where count > 5 | return 1 user ] | eval msg="a | b" | table _time, user | sort - _time"#;
        let formatted = format_splunk(single);
        let expected = concat!(
            "index=security action=failure\n",
            "    [search index=auth_failures\n",
            "    | stats count by user\n",
            "    | where count > 5\n",
            "    | return 1 user]\n",
            "| eval msg=\"a | b\"\n",
            "| table _time, user\n",
            "| sort - _time",
        );
        assert_eq!(formatted, expected);
        assert_eq!(format_splunk(&formatted), formatted);

        // 生成命令开头与 `[| ...]` 子搜索及三反引号注释
        let generating = "| makeresults count=5 ``` 注释 | 不拆分 ``` | append [ | inputlookup u.csv | fields u ] | eval arr=[1, 2, 3]";
        let gen_fmt = format_splunk(generating);
        let gen_expected = concat!(
            "| makeresults count=5 ``` 注释 | 不拆分 ```\n",
            "| append\n",
            "    [| inputlookup u.csv\n",
            "    | fields u]\n",
            "| eval arr=[1, 2, 3]",
        );
        assert_eq!(gen_fmt, gen_expected);
        assert_eq!(format_splunk(&gen_fmt), gen_fmt);
    }

    #[test]
    fn splunk_array_indexing_and_nested_array_in_subsearch_stay_intact() {
        // 数组下标 `items[0]` / `json_array(1, 2)[0]` / `arr[top]` 不应被误判为子搜索拆行
        let idx_q = "index=main | eval first = items[0], second = json_array(1, 2)[0], v = arr[top] | stats count";
        let expected_idx = concat!(
            "index=main\n",
            "| eval first = items[0], second = json_array(1, 2)[0], v = arr[top]\n",
            "| stats count",
        );
        assert_eq!(format_splunk(idx_q), expected_idx);
        let sp_idx = parse(SplDialect::Splunk, idx_q);
        assert_well_formed(idx_q, &sp_idx);
        let t_idx = named(idx_q, &sp_idx);
        assert!(!t_idx.contains(&("[", "title")), "array index `[` must not be subsearch: {t_idx:?}");
        assert!(!t_idx.contains(&("]", "title")), "array index `]` must not be subsearch: {t_idx:?}");

        // 子搜索内嵌数组字面量 `[1, 2, 3]` 不应提前弹出外层子搜索栈
        let nested = "[ search index=a | eval arr=[1, 2, 3], x=len(y) | return host ]";
        let sp = parse(SplDialect::Splunk, nested);
        assert_well_formed(nested, &sp);
        let t = named(nested, &sp);
        assert_eq!(t.first(), Some(&("[", "title")), "{t:?}");
        assert_eq!(t.last(), Some(&("]", "title")), "{t:?}");
        assert!(t.contains(&("len", "function")), "len after inner `]` must stay EvalLike: {t:?}");
        assert!(!t.contains(&("x", "property")), "x after inner `]` must not fall back to Query: {t:?}");
        assert_eq!(
            t.iter().filter(|&&(tok, k)| tok == "[" && k == "punctuation.bracket").count(),
            1,
            "{t:?}"
        );
        assert_eq!(
            t.iter().filter(|&&(tok, k)| tok == "]" && k == "punctuation.bracket").count(),
            1,
            "{t:?}"
        );
    }

    #[test]
    fn unclosed_macros_and_brace_vars_do_not_swallow_following_pipes_or_comments() {
        let splunk_unclosed = "index=main `unfinished_macro\n| stats count by host\n``` real comment ```";
        let sp = parse(SplDialect::Splunk, splunk_unclosed);
        assert_well_formed(splunk_unclosed, &sp);
        let t = named(splunk_unclosed, &sp);
        assert!(t.contains(&("stats", "type")), "{t:?}");
        assert!(t.contains(&("``` real comment ```", "comment")), "{t:?}");
        assert_eq!(
            format_splunk("index=main `unfinished_macro\n| stats count | limit 5 ``` note ```"),
            "index=main `unfinished_macro\n| stats count\n| limit 5 ``` note ```"
        );

        let logease_unclosed = "appname:nginx ${unclosed | eval j=\"{\\\"a\\\":1}\" | limit 10";
        let sp_le = parse(SplDialect::LogEase, logease_unclosed);
        assert_well_formed(logease_unclosed, &sp_le);
        let t_le = named(logease_unclosed, &sp_le);
        assert!(t_le.contains(&("eval", "type")), "{t_le:?}");
        assert!(t_le.contains(&("limit", "type")), "{t_le:?}");
        assert_eq!(
            format_logease(logease_unclosed),
            "appname:nginx ${unclosed\n|eval j=\"{\\\"a\\\":1}\"\n|limit 10"
        );
    }

    #[test]
    fn division_leading_search_bare_count_and_exclusive_range_highlight_accurately() {
        // eval 内除法不带右侧空格不被路径启发式吞掉；rest 路径依然跳过
        let eval_div = "search index=main | eval x = a /2, y = b /len(c) | table count | rest /api/v3/alerts/";
        let sp = parse(SplDialect::Splunk, eval_div);
        assert_well_formed(eval_div, &sp);
        let t = named(eval_div, &sp);
        assert!(t.contains(&("search", "type")), "leading search should highlight as command: {t:?}");
        assert!(t.contains(&("2", "number")), "divisor `2` must highlight as number: {t:?}");
        assert!(t.contains(&("len", "function")), "divisor `len` must highlight as function: {t:?}");
        assert!(!t.contains(&("count", "function")), "`table count` is a field, not stats count: {t:?}");
        assert!(!t.contains(&("alerts", "type")), "path literal should stay plain: {t:?}");

        // LogEase 排他范围 `{100 TO 500}`
        let range_q = "response_time:{100 TO 500} | stats count by host";
        let sp_r = parse(SplDialect::LogEase, range_q);
        assert_well_formed(range_q, &sp_r);
        let t_r = named(range_q, &sp_r);
        assert!(t_r.contains(&("TO", "keyword")), "{t_r:?}");
        assert!(t_r.contains(&("count", "function")), "{t_r:?}");

        // 退化深层未闭合 `[` 在 O(N) 内完成不卡顿
        let many_brackets = format!("| eval x = {}", "[".repeat(512));
        let sp_deg = parse(SplDialect::Splunk, &many_brackets);
        assert_well_formed(&many_brackets, &sp_deg);
        assert_eq!(format_splunk(&many_brackets), many_brackets);
    }
}
