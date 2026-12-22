//! 表格的整行整列副本、按列排序，以及把一片格子（Excel、网页表格、Plume 自己复制的表格）按格填进来。

use std::cmp::Ordering;
use std::ops::Range;

use crate::markdown::TableAlign;
use crate::markdown::html_to_md::escape_inline_text;
use crate::markdown::richtext::RichDoc;
use crate::markdown::richtext::block::RichBlock;
use crate::markdown::richtext::rich_text::RichText;

impl RichDoc {
    /// 把数据行 `range`（左闭右开）复制一份插在它们下面（单步撤销）；返回副本的起始下标。
    pub fn table_duplicate_rows(&mut self, block_index: usize, range: Range<usize>) -> Option<usize> {
        match self.blocks.get(block_index) {
            Some(RichBlock::Table { rows, .. }) if !range.is_empty() && range.end <= rows.len() => {}
            _ => return None,
        }
        self.push_undo();
        if let Some(RichBlock::Table { rows, .. }) = self.blocks.get_mut(block_index) {
            let copy = rows[range.clone()].to_vec();
            rows.splice(range.end..range.end, copy);
        }
        self.dirty = true;
        Some(range.end)
    }

    /// 把列 `range` 连表头和对齐方式复制一份插在右边（单步撤销）；返回副本的起始列。
    pub fn table_duplicate_cols(&mut self, block_index: usize, range: Range<usize>) -> Option<usize> {
        match self.blocks.get(block_index) {
            Some(RichBlock::Table { headers, .. }) if !range.is_empty() && range.end <= headers.len() => {}
            _ => return None,
        }
        self.push_undo();
        if let Some(RichBlock::Table { alignments, headers, rows, .. }) = self.blocks.get_mut(block_index) {
            let ncols = headers.len();
            alignments.resize(ncols, TableAlign::None);
            let copy = alignments[range.clone()].to_vec();
            alignments.splice(range.end..range.end, copy);
            for line in std::iter::once(headers).chain(rows.iter_mut()) {
                line.resize_with(ncols, RichText::default);
                let copy = line[range.clone()].to_vec();
                line.splice(range.end..range.end, copy);
            }
        }
        self.dirty = true;
        Some(range.end)
    }

    /// 按第 `col` 列给数据行排序，表头不动（单步撤销）。返回新顺序：第 `i` 项是排好后第 `i` 行原来的下标。
    ///
    /// - 升序时数字在前、日期其次、文字最后，降序整个倒过来；空格子升序降序都放最后；
    /// - 值相同的行保持原来的先后；
    /// - 文字怎么比由 `text_key` 决定（按返回的字节比较）。
    ///
    /// 顺序本来就对时不改文档，返回 `None`。
    pub fn table_sort_rows(
        &mut self,
        block_index: usize,
        col: usize,
        descending: bool,
        text_key: &dyn Fn(&str) -> Vec<u8>,
    ) -> Option<Vec<usize>> {
        let Some(RichBlock::Table { headers, rows, .. }) = self.blocks.get(block_index) else {
            return None;
        };
        if col >= headers.len() {
            return None;
        }
        let texts: Vec<String> =
            rows.iter().map(|row| row.get(col).map(|c| c.plain_text().trim().to_string()).unwrap_or_default()).collect();
        let day_first = texts.iter().any(|t| slash_date_is_day_first(t));
        let keys: Vec<Option<SortKey>> = texts.iter().map(|t| sort_key(t, day_first, text_key)).collect();
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by(|&a, &b| match (&keys[a], &keys[b]) {
            (Some(a), Some(b)) if descending => b.compare(a),
            (Some(a), Some(b)) => a.compare(b),
            (a, b) => a.is_none().cmp(&b.is_none()),
        });
        if order.is_sorted() {
            return None;
        }
        self.push_undo();
        if let Some(RichBlock::Table { rows, .. }) = self.blocks.get_mut(block_index) {
            let mut old = std::mem::take(rows);
            *rows = order.iter().map(|&i| std::mem::take(&mut old[i])).collect();
        }
        self.dirty = true;
        Some(order)
    }

    /// 从网格第 `row` 行（0 是表头）第 `col` 列起把 `grid` 按格填进表格，盖掉原来的内容；行列不够就补（单步撤销）。
    /// 返回填到的行区间和列区间；`grid` 是空的返回 `None`。内容本来就一样时不记撤销。
    pub fn table_paste_cells(
        &mut self,
        block_index: usize,
        row: usize,
        col: usize,
        grid: &[Vec<RichText>],
    ) -> Option<(Range<usize>, Range<usize>)> {
        let width = grid.iter().map(Vec::len).max().filter(|w| *w > 0)?;
        let Some(RichBlock::Table { headers, rows, .. }) = self.blocks.get(block_index) else {
            return None;
        };
        let (nrows, ncols) = (rows.len() + 1, headers.len());
        if row >= nrows || col >= ncols {
            return None;
        }
        let area = (row..row + grid.len(), col..col + width);
        let src = |r: usize, c: usize| {
            let line = if r == 0 { Some(headers) } else { rows.get(r - 1) };
            line.and_then(|line| line.get(c)).map_or("", RichText::src)
        };
        let same = area.0.end <= nrows
            && area.1.end <= ncols
            && grid.iter().enumerate().all(|(r, line)| {
                (0..width).all(|c| src(row + r, col + c) == line.get(c).map_or("", RichText::src))
            });
        if same {
            return Some(area);
        }
        self.push_undo();
        let defs = self.defs.clone();
        if let Some(RichBlock::Table { alignments, headers, rows, .. }) = self.blocks.get_mut(block_index) {
            let ncols = ncols.max(area.1.end);
            alignments.resize(ncols, TableAlign::None);
            // 多出来的列和「插入列」一样起名，粘到表头行的下面会盖掉
            while headers.len() < ncols {
                headers.push(RichText::plain(format!("Column {}", headers.len() + 1)));
            }
            if rows.len() + 1 < area.0.end {
                rows.resize_with(area.0.end - 1, Vec::new);
            }
            for row in rows.iter_mut() {
                row.resize_with(ncols, RichText::default);
            }
            for (r, line) in grid.iter().enumerate() {
                let target = if row + r == 0 { &mut *headers } else { &mut rows[row + r - 1] };
                for c in 0..width {
                    let mut cell = line.get(c).cloned().unwrap_or_default();
                    cell.set_defs(&defs);
                    target[col + c] = cell;
                }
            }
        }
        self.dirty = true;
        Some(area)
    }
}

// ---- 粘贴来的一片格子 ----

/// 整段 Markdown 恰好是一张表时，取出它的格子（第一行是表头那行）
pub fn grid_from_markdown(markdown: &str) -> Option<Vec<Vec<RichText>>> {
    if !markdown.contains('|') {
        return None;
    }
    let mut doc = RichDoc::from_markdown(markdown.trim(), None);
    match (doc.blocks.pop(), doc.blocks.is_empty()) {
        (Some(RichBlock::Table { headers, rows, .. }), true) => {
            Some(std::iter::once(headers).chain(rows).collect())
        }
        _ => None,
    }
}

/// 制表符分隔的纯文本（Excel、表格软件复制时附带的那份）拆成格子。`literal` 为真时 Markdown 符号按字面显示。
///
/// 只认每行格数都一样、至少两列、第一列不全空的文本：缩进的代码和偶尔带个制表符的句子不算。
pub fn grid_from_tsv(text: &str, literal: bool) -> Option<Vec<Vec<RichText>>> {
    if !text.contains('\t') {
        return None;
    }
    let lines = split_tsv(text);
    let width = lines.first()?.len();
    if width < 2 || lines.iter().any(|l| l.len() != width) || lines.iter().all(|l| l[0].trim().is_empty()) {
        return None;
    }
    Some(rich_cells(&lines, literal))
}

/// 已经知道 `text` 是表格软件写的、共 `rows` 行时用：一列、有空行也认，内容按字面显示。行数对不上返回 `None`
pub fn grid_from_sheet_text(text: &str, rows: usize) -> Option<Vec<Vec<RichText>>> {
    let lines = split_tsv(text);
    (lines.len() == rows).then(|| rich_cells(&lines, true))
}

/// 表格软件只复制了一个单元格时的内容：去掉末尾的换行和整格外面的引号。合并单元格后面跟着的空格子也去掉
pub fn single_cell_text(text: &str) -> String {
    let lines = split_tsv(text);
    let mut cells = lines.iter().flatten();
    let first = cells.next().cloned().unwrap_or_default();
    // 网页里只有一格的排版表格，文字可以有好多行
    if cells.all(|c| c.trim().is_empty()) { first } else { text.trim_end_matches(['\r', '\n']).to_string() }
}

fn rich_cells(lines: &[Vec<String>], literal: bool) -> Vec<Vec<RichText>> {
    let cell = |text: &String| {
        let parts: Vec<String> = text
            .trim()
            .split('\n')
            .map(|line| if literal { escape_inline_text(line.trim()) } else { line.trim().to_string() })
            .collect();
        RichText::from_markdown(&parts.join("<br>"))
    };
    lines.iter().map(|line| line.iter().map(cell).collect()).collect()
}

/// Excel 的写法：格子里有换行、制表符时整格套双引号，里面的双引号写成两个
fn split_tsv(text: &str) -> Vec<Vec<String>> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let mut lines = vec![Vec::new()];
    let mut rest = text;
    loop {
        let quoted = rest.strip_prefix('"').and_then(split_quoted);
        let (cell, after) = quoted.unwrap_or_else(|| {
            let end = rest.find(['\t', '\n']).unwrap_or(rest.len());
            (rest[..end].to_string(), &rest[end..])
        });
        if let Some(line) = lines.last_mut() {
            line.push(cell);
        }
        let Some(sep) = after.chars().next() else {
            return lines;
        };
        if sep == '\n' {
            lines.push(Vec::new());
        }
        rest = &after[1..];
    }
}

/// `rest` 是开头引号之后的文字。引号配得上、后面紧跟分隔符，而且里面真有换行或制表符才算整格加的引号
/// （否则就是内容自己带的引号），返回 `(格子内容, 剩下的文字)`。
fn split_quoted(rest: &str) -> Option<(String, &str)> {
    let mut from = 0;
    let end = loop {
        let at = from + rest[from..].find('"')?;
        if !rest[at + 1..].starts_with('"') {
            break at;
        }
        from = at + 2;
    };
    let (inner, after) = (&rest[..end], &rest[end + 1..]);
    let whole = (after.is_empty() || after.starts_with(['\t', '\n'])) && inner.contains(['\t', '\n']);
    whole.then(|| (inner.replace("\"\"", "\""), after))
}

// ---- 排序 ----

/// 年、月、日、当天第几秒
type DateKey = (i32, u32, u32, u32);

enum SortKey {
    Number(f64),
    Date(DateKey),
    Text(Vec<u8>),
}

impl SortKey {
    fn compare(&self, other: &Self) -> Ordering {
        let class = |k: &Self| match k {
            Self::Number(_) => 0,
            Self::Date(_) => 1,
            Self::Text(_) => 2,
        };
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.total_cmp(b),
            (Self::Date(a), Self::Date(b)) => a.cmp(b),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            _ => class(self).cmp(&class(other)),
        }
    }
}

/// 空格子返回 `None`
fn sort_key(text: &str, day_first: bool, text_key: &dyn Fn(&str) -> Vec<u8>) -> Option<SortKey> {
    if text.is_empty() {
        return None;
    }
    Some(if let Some(n) = parse_number(text) {
        SortKey::Number(n)
    } else if let Some(d) = parse_date(text, day_first) {
        SortKey::Date(d)
    } else {
        SortKey::Text(text_key(text))
    })
}

/// 认正负号、货币符号、千分位、百分号、科学计数和会计写法的负数 `(1,234.50)`
fn parse_number(text: &str) -> Option<f64> {
    let (body, bracketed) = match text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        Some(inner) => (inner.trim(), true),
        None => (text, false),
    };
    let sign = |s: &str| -> (String, bool) {
        match s.strip_prefix(['-', '−']) {
            Some(rest) => (rest.trim_start().to_string(), true),
            None => (s.strip_prefix('+').unwrap_or(s).to_string(), false),
        }
    };
    let (body, before) = sign(body);
    let currency = body.strip_prefix(['¥', '￥', '$', '€', '£', '₩', '₹']);
    let (body, after) = match currency {
        Some(rest) => sign(rest.trim_start()),
        None => (body, false),
    };
    if before && after {
        return None;
    }
    let (digits, scale) = match body.strip_suffix(['%', '％']) {
        Some(rest) => (rest.trim_end(), 0.01),
        None => (body.as_str(), 1.0),
    };
    // 这一步也挡掉 `inf`、`nan` 这些 f64 认得的单词
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let (whole, fraction) = digits.split_once('.').map_or((digits, None), |(w, f)| (w, Some(f)));
    let plain = if whole.contains(',') {
        let mut groups = whole.split(',');
        let first = groups.next().unwrap_or("");
        let digits_only = |g: &str| g.bytes().all(|b| b.is_ascii_digit());
        if first.is_empty() || first.len() > 3 || !digits_only(first) || groups.any(|g| g.len() != 3 || !digits_only(g)) {
            return None;
        }
        let whole = whole.replace(',', "");
        fraction.map_or(whole.clone(), |f| format!("{whole}.{f}"))
    } else {
        digits.to_string()
    };
    let value = plain.parse::<f64>().ok().filter(|n| n.is_finite())? * scale;
    let value = if before || after || bracketed { -value } else { value };
    // `-0` 和 `0` 算一样大
    Some(value + 0.0)
}

/// 日期按「非数字隔开的几段」来读
enum DatePart {
    Num(u32, usize),
    Month(u32),
}

fn month_from_name(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november",
        "december",
    ];
    let word = word.to_ascii_lowercase();
    (word.len() >= 3).then(|| MONTHS.iter().position(|m| m.starts_with(&word) || (word == "sept" && *m == "september")))?.map(|i| i as u32 + 1)
}

/// 认 `2024-05-06`、`2024/5/6`、`2024.5.6`、`2024年5月6日`、`2024-05`、`5/6/2024`、`May 6, 2024`、`6 May 2024`，后面可以带时间
fn parse_date(text: &str, day_first: bool) -> Option<DateKey> {
    // 时间：最后一段 `时:分[:秒]`，前面是空格或 `T`
    let (date, secs) = match text.find(':') {
        Some(colon) => {
            let at = text[..colon].rfind([' ', 'T'])?;
            (text[..at].trim_end(), parse_time(&text[at + 1..])?)
        }
        None => (text, 0),
    };
    let mut parts = Vec::new();
    let mut seps = String::new();
    let mut rest = date;
    while let Some(c) = rest.chars().next() {
        let len = |f: fn(&char) -> bool| rest.chars().take_while(f).map(char::len_utf8).sum::<usize>();
        if c.is_ascii_digit() {
            let n = len(char::is_ascii_digit);
            parts.push(DatePart::Num(rest[..n].parse().ok()?, n));
            rest = &rest[n..];
        } else if c.is_ascii_alphabetic() {
            let n = len(char::is_ascii_alphabetic);
            parts.push(DatePart::Month(month_from_name(&rest[..n])?));
            rest = &rest[n..];
        } else if matches!(c, '-' | '/' | '.' | ',' | ' ' | '年' | '月' | '日') {
            seps.push(c);
            rest = &rest[c.len_utf8()..];
        } else {
            return None;
        }
    }
    use DatePart::{Month, Num};
    let numeric = matches!(
        seps.as_str(),
        "-" | "--" | "/" | "//" | ".." | "年" | "年月" | "年月日"
    );
    let (y, m, d) = match parts[..] {
        [Num(y, 4), Num(m, 1 | 2)] if numeric => (y, m, 0),
        [Num(y, 4), Num(m, 1 | 2), Num(d, 1 | 2)] if numeric => (y, m, d),
        [Num(a, 1 | 2), Num(b, 1 | 2), Num(y, 4)] if numeric => {
            // 用点隔开的是日在前的写法；斜线和横线看这一列有没有哪格只能是日在前
            if day_first || seps == ".." { (y, b, a) } else { (y, a, b) }
        }
        [Month(m), Num(y, 4)] => (y, m, 0),
        [Month(m), Num(d, 1 | 2), Num(y, 4)] | [Num(d, 1 | 2), Month(m), Num(y, 4)] => (y, m, d),
        _ => return None,
    };
    let has_day = parts.len() == 3;
    ((1..=12).contains(&m) && d <= 31 && (d > 0) == has_day).then_some((y as i32, m, d, secs))
}

fn parse_time(text: &str) -> Option<u32> {
    let mut parts = text.split(':').map(|p| (p.len() <= 2).then(|| p.parse::<u32>().ok()).flatten());
    let (h, m) = (parts.next()??, parts.next()??);
    let s = match parts.next() {
        Some(s) => s?,
        None => 0,
    };
    (parts.next().is_none() && h < 24 && m < 60 && s < 60).then_some(h * 3600 + m * 60 + s)
}

/// `31/12/2024` 这样第一段大于 12 的，说明这一列是日在前
fn slash_date_is_day_first(text: &str) -> bool {
    let date = text.split(' ').next().unwrap_or("");
    let mut parts = date.split(['/', '-']);
    let first = parts.next().filter(|p| p.len() <= 2).and_then(|p| p.parse::<u32>().ok());
    first.is_some_and(|n| (13..=31).contains(&n)) && parts.count() == 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower(text: &str) -> Vec<u8> {
        text.to_lowercase().into_bytes()
    }

    fn column(values: &[&str]) -> RichDoc {
        let body: String = values.iter().enumerate().map(|(i, v)| format!("| {v} | r{i} |\n")).collect();
        RichDoc::from_markdown(&format!("| h | k |\n|---|---|\n{body}"), None)
    }

    fn cells(doc: &RichDoc, col: usize) -> Vec<String> {
        let RichBlock::Table { rows, .. } = &doc.blocks[0] else { panic!("table") };
        rows.iter().map(|r| r[col].plain_text()).collect()
    }

    fn grid_text(grid: &[Vec<RichText>]) -> Vec<Vec<&str>> {
        grid.iter().map(|l| l.iter().map(RichText::src).collect()).collect()
    }

    #[track_caller]
    fn assert_one_undo(doc: &mut RichDoc, before: &str) {
        assert_ne!(doc.to_markdown(), before);
        assert!(doc.undo().is_some());
        assert_eq!(doc.to_markdown(), before);
        assert!(!doc.can_undo());
    }

    #[test]
    fn duplicating_rows_puts_the_copy_below() {
        let mut doc = column(&["a", "**b**", "c"]);
        let before = doc.to_markdown();
        assert_eq!(doc.table_duplicate_rows(0, 0..2), Some(2));
        assert_eq!(cells(&doc, 0), ["a", "b", "a", "b", "c"]);
        assert_eq!(cells(&doc, 1), ["r0", "r1", "r0", "r1", "r2"]);
        assert!(doc.to_markdown().matches("**b**").count() == 2);
        assert_one_undo(&mut doc, &before);
        assert_eq!(doc.table_duplicate_rows(0, 2..4), None);
        assert_eq!(doc.table_duplicate_rows(0, 1..1), None);
    }

    #[test]
    fn duplicating_columns_copies_header_and_alignment_even_with_short_rows() {
        let src = "| a | b | c |\n|:--|:-:|--:|\n| 1 | 2 | 3 |\n| 4 |\n";
        let mut doc = RichDoc::from_markdown(src, None);
        assert_eq!(doc.table_duplicate_cols(0, 1..3), Some(3));
        let RichBlock::Table { alignments, headers, rows, .. } = &doc.blocks[0] else { panic!("table") };
        use TableAlign::{Center, Left, Right};
        assert_eq!(alignments[..], [Left, Center, Right, Center, Right]);
        let line = |l: &[RichText]| l.iter().map(RichText::plain_text).collect::<Vec<_>>();
        assert_eq!(line(headers), ["a", "b", "c", "b", "c"]);
        assert_eq!(line(&rows[0]), ["1", "2", "3", "2", "3"]);
        assert_eq!(line(&rows[1]), ["4", "", "", "", ""]);
        assert_one_undo(&mut doc, src);
        assert_eq!(doc.table_duplicate_cols(0, 2..4), None);
    }

    #[test]
    fn sorting_orders_numbers_by_value_and_keeps_blanks_last() {
        let mut doc = column(&["10", "", "9", "1,200", "-3", "50%", "$7.5", "(20)"]);
        let before = doc.to_markdown();
        let order = doc.table_sort_rows(0, 0, false, &lower).unwrap();
        assert_eq!(cells(&doc, 0), ["(20)", "-3", "50%", "$7.5", "9", "10", "1,200", ""]);
        assert_eq!(order, [7, 4, 5, 6, 2, 0, 3, 1]);
        assert_eq!(cells(&doc, 1)[0], "r7", "整行一起走");
        assert_one_undo(&mut doc, &before);

        doc.table_sort_rows(0, 0, true, &lower).unwrap();
        assert_eq!(cells(&doc, 0), ["1,200", "10", "9", "$7.5", "50%", "-3", "(20)", ""]);
    }

    #[test]
    fn sorting_is_stable_both_ways_and_skips_undo_when_nothing_moves() {
        let mut doc = column(&["b", "a", "B", "A"]);
        doc.table_sort_rows(0, 0, false, &lower).unwrap();
        assert_eq!(cells(&doc, 1), ["r1", "r3", "r0", "r2"]);
        let depth = doc.undo_depth();
        assert_eq!(doc.table_sort_rows(0, 0, false, &lower), None);
        assert_eq!(doc.undo_depth(), depth);
        doc.table_sort_rows(0, 0, true, &lower).unwrap();
        assert_eq!(cells(&doc, 1), ["r0", "r2", "r1", "r3"]);
        assert_eq!(doc.table_sort_rows(0, 5, false, &lower), None);
    }

    #[test]
    fn mixed_columns_put_numbers_then_dates_then_text() {
        let mut doc = column(&["n/a", "2024-05-01", "3", "nan", "inf", "2023年12月31日"]);
        doc.table_sort_rows(0, 0, false, &lower).unwrap();
        assert_eq!(cells(&doc, 0), ["3", "2023年12月31日", "2024-05-01", "inf", "n/a", "nan"]);
    }

    #[test]
    fn dates_are_read_in_common_formats() {
        let date = |t| parse_date(t, false);
        for t in ["2024-05-06", "2024/5/6", "2024.5.6", "2024年5月6日", "5/6/2024", "6.5.2024", "May 6, 2024", "6 May 2024"] {
            assert_eq!(date(t), Some((2024, 5, 6, 0)), "{t}");
        }
        assert_eq!(parse_date("5/6/2024", true), Some((2024, 6, 5, 0)));
        assert_eq!(date("2024-05-06 07:08"), Some((2024, 5, 6, 7 * 3600 + 8 * 60)));
        assert_eq!(date("2024-05-06T07:08:09"), Some((2024, 5, 6, 7 * 3600 + 8 * 60 + 9)));
        assert_eq!(date("2024年5月"), Some((2024, 5, 0, 0)));
        assert_eq!(date("Sept 2024"), Some((2024, 9, 0, 0)));
        for t in ["2024-13-01", "2024-00-01", "2024-01-00", "1.2.3", "12:30", "v2024-01-01", "2024-1-2-3", "a 5 2024", "2024 5"] {
            assert_eq!(date(t), None, "{t}");
        }
        assert!(slash_date_is_day_first("31/12/2024") && !slash_date_is_day_first("12/31/2024"));
        assert!(!slash_date_is_day_first("2024-12-31") && !slash_date_is_day_first("15"));
    }

    #[test]
    fn numbers_are_read_with_signs_currency_and_separators() {
        for (t, n) in [("1", 1.0_f64), ("-1.5", -1.5), ("−2", -2.0), ("+3", 3.0), ("1,234,567.5", 1_234_567.5), ("￥ 9", 9.0), ("-$5", -5.0), ("$-5", -5.0), ("1e3", 1000.0), (".5", 0.5), ("-0", 0.0)] {
            assert_eq!(parse_number(t).map(f64::to_bits), Some(n.to_bits()), "{t}");
        }
        for t in ["nan", "inf", "infinity", "1,23", "1,2345", "--1", "-$-1", "12 kg", "v1", "1.2.3", "", "$", "1e999"] {
            assert_eq!(parse_number(t), None, "{t}");
        }
    }

    #[test]
    fn tsv_splits_like_excel_writes_it() {
        let grid = grid_from_tsv("a\tb\r\n\"x\ny\"\t\"say \"\"hi\"\"\tnow\"\r\n\"q\" z\t\r\n", false).unwrap();
        assert_eq!(grid_text(&grid), [["a", "b"], ["x<br>y", "say \"hi\"\tnow"], ["\"q\" z", ""]]);
        // 单元格自己的内容带引号时 Excel 不另加引号，原样留着
        assert_eq!(grid_text(&grid_from_tsv("\"q\"\tb", false).unwrap()), [["\"q\"", "b"]]);
        // 引号没有配对，也不能把后面整片吞掉
        assert_eq!(grid_text(&grid_from_tsv("\"a\tb\nc\td", false).unwrap()), [["\"a", "b"], ["c", "d"]]);
        for text in ["plain", "a\nb", "\tif x:\n\t\ty()", "\tx\n\ty", "a\tb\nc", ""] {
            assert!(grid_from_tsv(text, false).is_none(), "{text:?}");
        }
    }

    #[test]
    fn literal_tsv_keeps_markdown_marks_visible() {
        let grid = grid_from_tsv("*a*\t- b|c", true).unwrap();
        assert_eq!(grid[0][0].plain_text(), "*a*");
        assert_eq!(grid[0][1].plain_text(), "- b|c");
        assert_eq!(grid_from_tsv("*a*\tb", false).unwrap()[0][0].plain_text(), "a");
    }

    #[test]
    fn only_a_lone_markdown_table_counts_as_cells() {
        let grid = grid_from_markdown("| a | b\\|c |\n|---|---|\n| **1** | 2 |\n").unwrap();
        assert_eq!(grid_text(&grid), [["a", "b\\|c"], ["**1**", "2"]]);
        assert_eq!(grid[0][1].plain_text(), "b|c");
        for text in ["a | b", "x\n\n| a | b |\n|---|---|\n", "| a | b |\n|---|---|\n\ny"] {
            assert!(grid_from_markdown(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn an_excel_fragment_fills_cell_by_cell() {
        let html = "<tr><td>名称</td><td align=right>1,200</td></tr><tr><td><b>x</b></td><td>a|b</td></tr>";
        let md = crate::markdown::html_to_md::html_to_markdown(html, None, &mut |_| None).unwrap();
        let mut doc = column(&["a", "b"]);
        let area = doc.table_paste_cells(0, 1, 0, &grid_from_markdown(&md).unwrap());
        assert_eq!(area, Some((1..3, 0..2)));
        assert_eq!(cells(&doc, 0), ["名称", "x"]);
        assert_eq!(cells(&doc, 1), ["1,200", "a|b"]);
        let reopened = RichDoc::from_markdown(&doc.to_markdown(), None);
        assert_eq!(cells(&reopened, 1), ["1,200", "a|b"]);
    }

    #[test]
    fn sheet_text_keeps_single_columns_and_blank_cells() {
        // 一列，最后两格是空的
        let grid = grid_from_sheet_text("a*b\r\n1.5\r\n\r\n\r\n", 4).unwrap();
        assert_eq!(grid.iter().map(|l| l[0].plain_text()).collect::<Vec<_>>(), ["a*b", "1.5", "", ""]);
        // 一行，第一格是空的
        let grid = grid_from_sheet_text("\tx\t\r\n", 1).unwrap();
        assert_eq!(grid_text(&grid), [["", "x", ""]]);
        // 格子里有换行：文字的行数多，格子的行数不变
        assert_eq!(grid_from_sheet_text("\"x\ny\"\r\nz\r\n", 2).unwrap().len(), 2);
        assert!(grid_from_sheet_text("a\nb\n", 3).is_none());
    }

    #[test]
    fn a_single_cell_loses_its_line_end_and_quotes() {
        for (text, want) in [
            ("名称\r\n", "名称"),
            ("名称\n", "名称"),
            ("\r\n", ""),
            ("", ""),
            // 合并的三格
            ("标题\t\t\r\n", "标题"),
            ("\"第一行\n第二行 \"\"x\"\"\"\r\n", "第一行\n第二行 \"x\""),
            // 内容自己带的引号不动
            ("\"a\" b\r\n", "\"a\" b"),
            ("\"a\"\r\n", "\"a\""),
            // 网页的排版表格
            ("p1\np2\n", "p1\np2"),
        ] {
            assert_eq!(single_cell_text(text), want, "{text:?}");
        }
    }

    #[test]
    fn merged_excel_cells_keep_the_rest_in_their_columns() {
        let html = "<tr><td rowspan=2>m</td><td>1</td></tr><tr><td>2</td></tr><tr><td colspan=2>w</td></tr>";
        let md = crate::markdown::html_to_md::html_to_markdown(html, None, &mut |_| None).unwrap();
        assert_eq!(grid_text(&grid_from_markdown(&md).unwrap()), [["m", "1"], ["", "2"], ["w", ""]]);
    }

    #[test]
    fn pasting_cells_grows_the_table_in_one_undo_step() {
        let src = "| h | k |\n|---|:-:|\n| a | b |\n";
        let mut doc = RichDoc::from_markdown(src, None);
        let grid = grid_from_tsv("1\t2\t3\n4\t5\t6", false).unwrap();
        assert_eq!(doc.table_paste_cells(0, 1, 1, &grid), Some((1..3, 1..4)));
        let RichBlock::Table { alignments, headers, rows, .. } = &doc.blocks[0] else { panic!("table") };
        assert_eq!(alignments.len(), 4);
        assert_eq!(grid_text(std::slice::from_ref(headers)), [["h", "k", "Column 3", "Column 4"]]);
        assert_eq!(grid_text(rows), [["a", "1", "2", "3"], ["", "4", "5", "6"]]);
        assert_one_undo(&mut doc, src);
    }

    #[test]
    fn cells_copied_in_the_app_paste_back_cell_by_cell() {
        let doc = RichDoc::from_markdown("| h | k |\n|---|---|\n| **a** | x\\|y |\n| c |  |\n", None);
        for rows in [0..3, 1..3, 2..3] {
            for cols in [0..2, 0..1, 1..2] {
                let copied = doc.table_cells_markdown(0, rows.clone(), cols.clone()).unwrap();
                let grid = grid_from_markdown(&copied).unwrap();
                let mut other = doc.clone();
                other.table_paste_cells(0, rows.start, cols.start, &grid).unwrap();
                assert_eq!((grid.len(), grid[0].len()), (rows.len(), cols.len()));
                assert_eq!(other.to_markdown(), doc.to_markdown());
            }
        }
    }

    #[test]
    fn pasting_onto_the_header_and_pasting_the_same_again() {
        let mut doc = RichDoc::from_markdown("| h | k |\n|---|---|\n| a | b |\n", None);
        let grid = grid_from_tsv("x\ty\n1\t2", false).unwrap();
        doc.table_paste_cells(0, 0, 0, &grid).unwrap();
        assert_eq!(doc.to_markdown(), "| x | y |\n| --- | --- |\n| 1 | 2 |\n");
        let depth = doc.undo_depth();
        assert_eq!(doc.table_paste_cells(0, 0, 0, &grid), Some((0..2, 0..2)));
        assert_eq!(doc.undo_depth(), depth);
        assert_eq!(doc.table_paste_cells(0, 5, 0, &grid), None);
        assert_eq!(doc.table_paste_cells(0, 0, 0, &[]), None);
    }
}
