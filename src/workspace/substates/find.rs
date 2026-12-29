//! 查找 / 替换面板的开合状态、匹配列表与当前匹配下标（文档级 `FindState` 与代码块级 `CodeFindState` 相互独立）。
//!
//! 查找框、替换框输入框是 GPUI 实体，留在工作区上；这里只放纯数据与纯算法，不依赖 GPUI 就能单测。

use std::ops::Range;

use regex::RegexBuilder;

use crate::markdown::richtext::SearchHit;

pub(in crate::workspace) struct FindState {
    pub(in crate::workspace) open: bool,
    /// 查找浮层是否停留在「替换」标签页。
    pub(in crate::workspace) replace_tab: bool,
    pub(in crate::workspace) hits: Vec<SearchHit>,
    pub(in crate::workspace) current: usize,
    /// 只匹配整个单词（关面板后保留，下次打开沿用）
    pub(in crate::workspace) whole_word: bool,
    /// 面板入场动画版本号（仅在从关到开时递增）
    pub(in crate::workspace) anim_epoch: u64,
}

impl Default for FindState {
    fn default() -> Self {
        Self {
            open: false,
            replace_tab: false,
            hits: Vec::new(),
            current: 0,
            whole_word: false,
            anim_epoch: 1,
        }
    }
}

impl FindState {
    pub(in crate::workspace) fn clear_hits(&mut self) {
        self.hits.clear();
        self.current = 0;
    }

    /// 关面板并清空匹配
    pub(in crate::workspace) fn close(&mut self) {
        self.open = false;
        self.clear_hits();
    }

    /// 打开面板到查找或替换页；从关到开时换动画版本号
    pub(in crate::workspace) fn open_tab(&mut self, replace: bool) {
        if !self.open {
            self.anim_epoch = self.anim_epoch.wrapping_add(1);
        }
        self.open = true;
        self.replace_tab = replace;
    }

    pub(in crate::workspace) fn current_hit(&self) -> Option<&SearchHit> {
        self.hits.get(self.current)
    }

    /// 换成新的匹配列表；原下标越界就回到第一个
    pub(in crate::workspace) fn set_hits(&mut self, hits: Vec<SearchHit>) {
        self.hits = hits;
        if self.current >= self.hits.len() {
            self.current = 0;
        }
    }

    /// 把外部（源码编辑器搜索会话）给的当前下标夹到匹配范围内
    pub(in crate::workspace) fn set_current_clamped(&mut self, index: usize) {
        self.current = index.min(self.hits.len().saturating_sub(1));
    }

    /// 前后循环步进当前匹配；没有匹配时不动
    pub(in crate::workspace) fn step(&mut self, forward: bool) {
        let len = self.hits.len();
        if len == 0 {
            return;
        }
        self.current = if forward {
            (self.current + 1) % len
        } else if self.current == 0 {
            len - 1
        } else {
            self.current - 1
        };
    }
}

/// 单个代码块内的局部「查找 / 替换」状态（与文档级 `FindState` 和工作区 `GlobalSearchState` 完全隔离）。
pub(in crate::workspace) struct CodeFindState {
    /// 当前打开查找条的代码块 ID；`None` 表示关闭
    pub(in crate::workspace) block_id: Option<u64>,
    /// 是否展开「替换」输入行
    pub(in crate::workspace) replace_open: bool,
    /// 区分大小写（默认关闭，关面板后保留选项）
    pub(in crate::workspace) case_sensitive: bool,
    /// 全词匹配
    pub(in crate::workspace) whole_word: bool,
    /// 正则表达式模式
    pub(in crate::workspace) use_regex: bool,
    /// 正则语法无效标记（用于轻提示，不报错弹窗）
    pub(in crate::workspace) regex_error: bool,
    /// 当前代码块内的有序匹配字节区间
    pub(in crate::workspace) hits: Vec<Range<usize>>,
    /// 当前激活匹配下标
    pub(in crate::workspace) current: usize,
    /// 打开或切换目标代码块时递增的入场动效版本号
    pub(in crate::workspace) anim_epoch: u64,
}

impl Default for CodeFindState {
    fn default() -> Self {
        Self {
            block_id: None,
            replace_open: false,
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
            regex_error: false,
            hits: Vec::new(),
            current: 0,
            anim_epoch: 1,
        }
    }
}

impl CodeFindState {
    pub(in crate::workspace) fn is_open(&self) -> bool {
        self.block_id.is_some()
    }

    pub(in crate::workspace) fn clear_hits(&mut self) {
        self.hits.clear();
        self.current = 0;
        self.regex_error = false;
    }

    pub(in crate::workspace) fn open(&mut self, block_id: u64, replace: bool) {
        if self.block_id != Some(block_id) {
            self.anim_epoch = self.anim_epoch.wrapping_add(1);
            self.hits.clear();
            self.current = 0;
            self.regex_error = false;
        }
        self.block_id = Some(block_id);
        if replace {
            self.replace_open = true;
        }
    }

    pub(in crate::workspace) fn close(&mut self) -> Option<u64> {
        let prev = self.block_id.take();
        self.clear_hits();
        prev
    }

    pub(in crate::workspace) fn current_hit(&self) -> Option<Range<usize>> {
        self.hits.get(self.current).cloned()
    }

    pub(in crate::workspace) fn set_hits(&mut self, hits: Vec<Range<usize>>) {
        self.regex_error = false;
        self.hits = hits;
        if self.current >= self.hits.len() {
            self.current = 0;
        }
    }

    pub(in crate::workspace) fn step(&mut self, forward: bool) {
        let len = self.hits.len();
        if len == 0 {
            return;
        }
        self.current = if forward {
            (self.current + 1) % len
        } else if self.current == 0 {
            len - 1
        } else {
            self.current - 1
        };
    }

    /// 替换单个匹配后，将当前匹配定位到 `after_byte` 之后的首个命中（若已到末尾则回绕到 0）。
    pub(in crate::workspace) fn select_at_or_after(&mut self, after_byte: usize) {
        if self.hits.is_empty() {
            self.current = 0;
            return;
        }
        self.current = self
            .hits
            .iter()
            .position(|r| r.start >= after_byte)
            .unwrap_or(0);
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn whole_word_ok(text: &str, start: usize, end: usize) -> bool {
    !text[..start].chars().next_back().is_some_and(is_word_char)
        && !text[end..].chars().next().is_some_and(is_word_char)
}

fn build_code_regex(
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
) -> Result<regex::Regex, regex::Error> {
    let pattern = if whole_word {
        format!(r"\b(?:{query})\b")
    } else {
        query.to_string()
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .multi_line(true)
        .build()
}

/// 在单个代码块正文内搜索匹配区间，支持区分大小写、全词匹配与正则表达式。
/// 返回 `Err(())` 表示正则表达式语法无效。
pub(in crate::workspace) fn search_code_ranges(
    code: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    use_regex: bool,
) -> Result<Vec<Range<usize>>, ()> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    if use_regex {
        let re = build_code_regex(query, case_sensitive, whole_word).map_err(|_| ())?;
        let mut out = Vec::new();
        for m in re.find_iter(code) {
            // 忽略零宽匹配（如 `^`、`a*` 在空位），避免渲染空高亮或替换死循环
            if m.start() < m.end() {
                out.push(m.start()..m.end());
            }
        }
        return Ok(out);
    }

    if case_sensitive {
        let mut out = Vec::new();
        let mut from = 0usize;
        while let Some(rel) = code[from..].find(query) {
            let start = from + rel;
            let end = start + query.len();
            if !whole_word || whole_word_ok(code, start, end) {
                out.push(start..end);
                from = end;
            } else {
                from = start + code[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        return Ok(out);
    }

    // Unicode 安全的大小写折叠搜索（兼容变长大小写字符，精确映回原文 UTF-8 字节边界）
    let q = query.to_lowercase();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let mut folded = String::with_capacity(code.len());
    let mut map: Vec<(usize, usize)> = Vec::with_capacity(code.len() + 1);
    for (orig_start, ch) in code.char_indices() {
        let f_start = folded.len();
        for lc in ch.to_lowercase() {
            folded.push(lc);
        }
        map.push((f_start, orig_start));
    }
    map.push((folded.len(), code.len()));

    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = folded[from..].find(&q) {
        let f_start = from + rel;
        let f_end = f_start + q.len();
        let mut accepted = false;
        if let (Ok(si), Ok(ei)) = (
            map.binary_search_by_key(&f_start, |(fb, _)| *fb),
            map.binary_search_by_key(&f_end, |(fb, _)| *fb),
        ) {
            let orig_start = map[si].1;
            let orig_end = map[ei].1;
            if orig_start < orig_end
                && (!whole_word || whole_word_ok(code, orig_start, orig_end))
                && code.is_char_boundary(orig_start)
                && code.is_char_boundary(orig_end)
            {
                out.push(orig_start..orig_end);
                accepted = true;
            }
        }
        from = if accepted {
            f_end
        } else {
            f_start + folded[f_start..].chars().next().map_or(1, char::len_utf8)
        };
    }
    Ok(out)
}

/// 替换代码块内指定区间的单个匹配（正则模式下基于完整正文上下文匹配，支持 `\b`/`\B`/`^`/`$` 与 `$1` 捕获组展开），
/// 返回 `(新正文, 替换后结束字节偏移)`。
pub(in crate::workspace) fn replace_code_range(
    code: &str,
    range: Range<usize>,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    whole_word: bool,
    use_regex: bool,
) -> Option<(String, usize)> {
    if range.start >= range.end
        || range.end > code.len()
        || !code.is_char_boundary(range.start)
        || !code.is_char_boundary(range.end)
    {
        return None;
    }
    let expanded = if use_regex {
        let re = build_code_regex(query, case_sensitive, whole_word).ok()?;
        let caps = re.captures_at(code, range.start)?;
        let m = caps.get(0)?;
        if m.start() != range.start || m.end() != range.end {
            return None;
        }
        let mut buf = String::new();
        caps.expand(replacement, &mut buf);
        buf
    } else {
        replacement.to_string()
    };
    let mut out = String::with_capacity(code.len() - range.len() + expanded.len());
    out.push_str(&code[..range.start]);
    out.push_str(&expanded);
    let new_end = out.len();
    out.push_str(&code[range.end..]);
    Some((out, new_end))
}

/// 替换代码块内全部匹配（单步生效，不触及块外内容），返回 `(新正文, 替换次数)`。
pub(in crate::workspace) fn replace_all_code_ranges(
    code: &str,
    query: &str,
    replacement: &str,
    case_sensitive: bool,
    whole_word: bool,
    use_regex: bool,
) -> Option<(String, usize)> {
    if query.is_empty() {
        return None;
    }
    if use_regex {
        let re = build_code_regex(query, case_sensitive, whole_word).ok()?;
        let mut out = String::with_capacity(code.len());
        let mut last = 0usize;
        let mut count = 0usize;
        for caps in re.captures_iter(code) {
            let Some(m) = caps.get(0) else { continue };
            if m.start() >= m.end() {
                continue;
            }
            out.push_str(&code[last..m.start()]);
            caps.expand(replacement, &mut out);
            last = m.end();
            count += 1;
        }
        if count == 0 {
            return Some((code.to_string(), 0));
        }
        out.push_str(&code[last..]);
        return Some((out, count));
    }

    let ranges = search_code_ranges(code, query, case_sensitive, whole_word, false).ok()?;
    let count = ranges.len();
    if count == 0 {
        return Some((code.to_string(), 0));
    }
    let mut out = String::with_capacity(code.len());
    let mut last = 0usize;
    for r in ranges {
        out.push_str(&code[last..r.start]);
        out.push_str(replacement);
        last = r.end;
    }
    out.push_str(&code[last..]);
    Some((out, count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::richtext::LeafAddr;

    fn hits(n: usize) -> Vec<SearchHit> {
        (0..n)
            .map(|i| SearchHit {
                block_index: i,
                leaf_key: 0,
                addr: LeafAddr::Block(i),
                byte_range: 0..1,
            })
            .collect()
    }

    #[test]
    fn open_bumps_anim_epoch_only_when_closed() {
        let mut f = FindState::default();
        f.open_tab(false);
        assert!(f.open && !f.replace_tab);
        assert_eq!(f.anim_epoch, 2);
        f.open_tab(true);
        assert!(f.replace_tab);
        assert_eq!(f.anim_epoch, 2, "切到替换页不重播动画");
        f.set_hits(hits(3));
        f.close();
        assert!(!f.open && f.hits.is_empty() && f.current == 0);
    }

    #[test]
    fn step_wraps_both_ways() {
        let mut f = FindState::default();
        f.step(true);
        assert_eq!(f.current, 0, "没有匹配时不动");
        f.set_hits(hits(3));
        f.step(false);
        assert_eq!(f.current, 2);
        f.step(true);
        assert_eq!(f.current, 0);
        f.step(true);
        assert_eq!(f.current_hit().unwrap().block_index, 1);
    }

    #[test]
    fn set_hits_and_clamp_keep_index_in_range() {
        let mut f = FindState::default();
        f.set_hits(hits(5));
        f.current = 4;
        f.set_hits(hits(2));
        assert_eq!(f.current, 0, "越界回到第一个");
        f.current = 1;
        f.set_hits(hits(3));
        assert_eq!(f.current, 1, "没越界保持原位");
        f.set_current_clamped(9);
        assert_eq!(f.current, 2);
        f.clear_hits();
        f.set_current_clamped(9);
        assert_eq!(f.current, 0);
    }

    #[test]
    fn code_find_supports_case_whole_word_and_regex_replace() {
        let code = "appname:soar status=500\n| stats count() as cnt by SOAR_host\n| eval tag=\"soar\"";

        // 默认不区分大小写
        let ci = search_code_ranges(code, "soar", false, false, false).unwrap();
        assert_eq!(ci.len(), 3);

        // 区分大小写 + 全词
        let cs_ww = search_code_ranges(code, "soar", true, true, false).unwrap();
        assert_eq!(cs_ww.len(), 2);
        assert_eq!(&code[cs_ww[0].clone()], "soar");
        assert_eq!(&code[cs_ww[1].clone()], "soar");

        // 正则捕获组单处替换
        let re_hits = search_code_ranges(code, r"status=(\d+)", true, false, true).unwrap();
        assert_eq!(re_hits.len(), 1);
        let (one, new_end) = replace_code_range(
            code,
            re_hits[0].clone(),
            r"status=(\d+)",
            "http_code=$1",
            true,
            false,
            true,
        )
        .unwrap();
        assert!(one.contains("http_code=500"));
        assert!(new_end > re_hits[0].start);

        // 全部替换与正则语法错误容错
        let (all, n) = replace_all_code_ranges(code, "soar", "soc", true, true, false).unwrap();
        assert_eq!(n, 2);
        assert!(all.contains("appname:soc"));
        assert!(all.contains("SOAR_host"));
        assert!(all.contains("tag=\"soc\""));
        assert!(search_code_ranges(code, "[unclosed", false, false, true).is_err());

        // 零宽正则不死循环也不产出空区间
        let zw = search_code_ranges("abc", "a*", false, false, true).unwrap();
        assert_eq!(zw, vec![0..1]);

        // 正则上下文断言（\B / ^ / $）在单处替换时保留完整上下文
        let ctx_text = "foobar\nbar\nbazbar";
        let ctx_hits = search_code_ranges(ctx_text, r"\B(bar)", true, false, true).unwrap();
        assert_eq!(ctx_hits, vec![3..6, 14..17]);
        let (ctx_one, _) = replace_code_range(
            ctx_text,
            ctx_hits[0].clone(),
            r"\B(bar)",
            "_$1",
            true,
            false,
            true,
        )
        .unwrap();
        assert_eq!(ctx_one, "foo_bar\nbar\nbazbar");

        // 全词匹配拒绝前一个候选后不漏掉后续重叠合法匹配（大小写敏感与不敏感均成立）
        let overlap = "xaa a a";
        let ov_cs = search_code_ranges(overlap, "a a", true, true, false).unwrap();
        assert_eq!(ov_cs, vec![4..7]);
        let ov_ci = search_code_ranges("xAA a A", "a a", false, true, false).unwrap();
        assert_eq!(ov_ci, vec![4..7]);

        // CodeFindState 切换代码块递增动效号并定位下一处
        let mut st = CodeFindState::default();
        st.open(10, false);
        let ep1 = st.anim_epoch;
        st.open(10, true);
        assert_eq!(st.anim_epoch, ep1);
        assert!(st.replace_open);
        st.open(20, false);
        assert_eq!(st.anim_epoch, ep1 + 1);
        st.set_hits(vec![2..5, 10..13, 20..23]);
        st.select_at_or_after(11);
        assert_eq!(st.current, 2);
        st.select_at_or_after(25);
        assert_eq!(st.current, 0);
    }
}
