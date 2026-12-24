//! 旧版本删硬换行时残留的符号：扫描和一次性清理。
//!
//! 旧版本在硬换行后面按退格，只删掉一半：块末尾留下 `\`，标题和单元格末尾留下 `<br`。
//! 只认末尾这两种；行中间的 `\` 分不清是残留还是自己写的，不碰。

use std::ops::Range;

use crate::markdown::inline::ends_with_lone_backslash;
use crate::markdown::richtext::RichDoc;
use crate::markdown::richtext::block::RichBlock;
use crate::markdown::richtext::rich_text::RichText;

/// 末尾那个 `\` 前面的文字像不像路径：最后一个词里还有反斜杠、是盘符，或是 `..`、`~`、`%TEMP%` 这类开头
fn looks_like_path(text: &str) -> bool {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or("");
    let drive = word.strip_suffix(':').is_some_and(|head| {
        let mut before = head.chars().rev();
        before.next().is_some_and(|c| c.is_ascii_alphabetic()) && !before.next().is_some_and(|c| c.is_ascii_alphanumeric())
    });
    drive
        || word.contains('\\')
        || matches!(word, "." | ".." | "~")
        || word.ends_with('%') && word.matches('%').count() > 1
}

/// 源码末尾残留的符号的范围，没有就是 `None`。`single_line`：标题和单元格，硬换行写成 `<br>`
fn stray_tail(src: &str, single_line: bool) -> Option<Range<usize>> {
    let body = src.trim_end_matches([' ', '\t']);
    if single_line
        && let Some(text) = body.strip_suffix("<br")
        && !ends_with_lone_backslash(text)
    {
        return Some(text.len()..body.len());
    }
    let text = body.strip_suffix('\\')?;
    // 单独一个 `\` 或前面有空格的，多半是在说这个字符本身
    (!text.is_empty() && !text.ends_with(char::is_whitespace) && !looks_like_path(text)).then_some(text.len()..body.len())
}

impl RichBlock {
    /// 块里每段行内内容，和它是不是只能写一行。代码、公式、HTML、frontmatter 没有行内内容
    fn inline_texts_mut(&mut self) -> Vec<(&mut RichText, bool)> {
        match self {
            RichBlock::Table { headers, rows, .. } => {
                headers.iter_mut().chain(rows.iter_mut().flatten()).map(|rt| (rt, true)).collect()
            }
            block => {
                let single_line = matches!(block, RichBlock::Heading { .. });
                block.rich_text_mut().map(|rt| (rt, single_line)).into_iter().collect()
            }
        }
    }

    fn stray_breaks(&self) -> usize {
        let stray = |rt: &RichText, single_line| usize::from(stray_tail(rt.src(), single_line).is_some());
        match self {
            RichBlock::Table { headers, rows, .. } => headers.iter().chain(rows.iter().flatten()).map(|rt| stray(rt, true)).sum(),
            block => block.rich_text().map_or(0, |rt| stray(rt, matches!(block, RichBlock::Heading { .. }))),
        }
    }
}

impl RichDoc {
    /// 文档里有几处疑似残留。只看每段的末尾，不解析，大文档也很快
    pub fn stray_break_count(&self) -> usize {
        self.blocks.iter().map(RichBlock::stray_breaks).sum()
    }

    /// 一次删掉全部疑似残留（一步撤销），返回删了几处
    pub fn remove_stray_breaks(&mut self) -> usize {
        if self.stray_break_count() == 0 {
            return 0;
        }
        self.push_undo();
        let mut removed = 0;
        for block in self.blocks.iter_mut().filter(|b| b.stray_breaks() > 0) {
            for (rt, single_line) in block.inline_texts_mut() {
                if let Some(range) = stray_tail(rt.src(), single_line) {
                    let mut src = rt.src().to_string();
                    let caret = rt.reveal_offset().map_or(range.start, |at| at.min(range.start));
                    src.replace_range(range, "");
                    rt.replace_source(src, caret);
                    removed += 1;
                }
            }
        }
        self.dirty = true;
        self.refresh_defs();
        self.bump_revision();
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftovers_at_the_end_of_blocks_and_cells_are_removed() {
        let src = "---\ntitle: a\\\n---\n\n> [!TIP]\n> 提示\\\n\n> 引用\\\n\n- 列表\\\n- **粗**\\\n\n段落\\\n\n# 标题<br\n\n| 表头<br | b |\n| --- | --- |\n| 单元格<br | 格\\ |\n\n脚注[^1]\n\n[^1]: 说明\\\n";
        let mut doc = RichDoc::from_markdown(src, None);
        assert_eq!(doc.stray_break_count(), 10);
        assert_eq!(doc.remove_stray_breaks(), 10);
        let cleaned = "---\ntitle: a\\\n---\n\n> [!TIP]\n> 提示\n\n> 引用\n\n- 列表\n- **粗**\n\n段落\n\n# 标题\n\n| 表头 | b |\n| --- | --- |\n| 单元格 | 格 |\n\n脚注[^1]\n\n[^1]: 说明\n";
        assert_eq!(doc.to_markdown(), cleaned);
        assert!(doc.dirty);
        assert_eq!(doc.stray_break_count(), 0);
        doc.undo();
        assert_eq!(doc.to_markdown(), src);
        assert!(!doc.can_undo());
        doc.redo();
        assert_eq!(doc.to_markdown(), cleaned);
    }

    #[test]
    fn text_that_may_be_the_users_own_is_left_alone() {
        for src in [
            "目录 C:\\",
            "在C:\\",
            "D:\\docs\\",
            "\\\\server\\share\\",
            "..\\",
            "%TEMP%\\",
            // 成对的是转义出来的反斜杠
            "提示\\\\",
            "续行符是 \\",
            "\\",
            // 行中间的、换行前面的
            "甲\\乙",
            "甲\\\n乙",
            "正文 `a\\`",
            "$a\\$",
            "```\na\\\n```",
            "$$\na\\\n$$",
            "<div>\na\\\n</div>",
            // 写完整的、转义过的、正文里的
            "# 标题<br>",
            "# 标签 \\<br",
            "段落<br",
            "| a |\n| --- |\n| C:\\ |",
            "| a |\n| --- |\n| `<br` |",
        ] {
            let mut doc = RichDoc::from_markdown(src, None);
            let before = doc.to_markdown();
            assert_eq!(doc.stray_break_count(), 0, "{src:?}");
            assert_eq!(doc.remove_stray_breaks(), 0);
            assert_eq!(doc.to_markdown(), before);
            assert!(!doc.dirty && !doc.can_undo(), "{src:?}");
        }
        // 不是盘符的冒号照样清理
        let mut doc = RichDoc::from_markdown("Note:\\", None);
        assert_eq!(doc.remove_stray_breaks(), 1);
    }

    #[test]
    fn a_break_being_typed_is_not_a_leftover() {
        let mut doc = RichDoc::from_markdown("甲", None);
        let leaf = crate::markdown::richtext::LeafAddr::Block(0);
        doc.type_in_leaf(leaf, 3..3, "\r", false, false);
        assert_eq!(doc.stray_break_count(), 0);
    }

    #[test]
    fn untouched_blocks_keep_their_bytes() {
        let odd = "Title\n=====\n\n*  item   one\n*  item two\n\n|a|b|\n|-|-|\n|1|2|\n\n";
        let mut doc = RichDoc::from_markdown(&format!("{odd}tail\\\n"), None);
        assert_eq!(doc.remove_stray_breaks(), 1);
        assert_eq!(doc.to_markdown(), format!("{odd}tail\n"));
        // 末尾没有换行、空行多少不一，也照原样
        for (src, cleaned) in [("*  a   b\n\ntail\\", "*  a   b\n\ntail"), ("a\\\n\n\n\nb\\\n\n\n", "a\n\n\n\nb\n\n\n")] {
            let mut doc = RichDoc::from_markdown(src, None);
            doc.remove_stray_breaks();
            assert_eq!(doc.to_markdown(), cleaned);
        }
    }

    #[test]
    fn scanning_a_large_document_is_instant() {
        let src = "正文一段，没有残留。\n\n".repeat(40_000) + "末尾\\\n";
        let doc = RichDoc::from_markdown(&src, None);
        let started = std::time::Instant::now();
        assert_eq!(doc.stray_break_count(), 1);
        let took = started.elapsed();
        println!("scan of {} blocks: {took:?}", doc.blocks.len());
        assert!(took < std::time::Duration::from_millis(200), "{took:?}");
    }
}
