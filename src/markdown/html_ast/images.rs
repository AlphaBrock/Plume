//! HTML 源码里图片地址的位置：列出来、换成新地址。只动地址本身，其余字节不变。

use std::ops::Range;

use super::dom::{decode_entities, find_ascii_ci, parse_open_tag};
use super::lower::first_srcset_url;

/// 一处图片地址
pub struct ImageSrc {
    /// 要换掉的范围；没加引号的属性值换的时候要补上引号
    pub range: Range<usize>,
    /// 解码后的地址
    pub url: String,
    quoted: bool,
}

impl ImageSrc {
    /// 换成 `url` 时写进源码的文字
    pub fn written(&self, url: &str) -> String {
        let escaped = url.replace('&', "&amp;").replace('"', "&quot;").replace('\'', "&#39;");
        if self.quoted { escaped } else { format!("\"{escaped}\"") }
    }
}

/// 标签里最后一个 `name` 属性的值在标签里的范围，和有没有引号
fn attr_range(tag: &str, name: &str) -> Option<(Range<usize>, bool)> {
    let bytes = tag.as_bytes();
    let space = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let mut i = tag.find(|c: char| c.is_ascii_whitespace())?;
    let mut found = None;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() || matches!(bytes[i], b'/' | b'>' | b'=') {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'>' | b'/') {
            i += 1;
        }
        let matched = tag[start..i].eq_ignore_ascii_case(name);
        let eq = space(i);
        if bytes.get(eq) != Some(&b'=') {
            continue;
        }
        let at = space(eq + 1);
        let (value, quoted) = match bytes.get(at) {
            Some(&q @ (b'"' | b'\'')) => {
                let end = tag[at + 1..].find(q as char).map_or(tag.len(), |e| at + 1 + e);
                (at + 1..end, true)
            }
            _ => {
                let rest = &tag[at..];
                let end = rest.find(|c: char| c.is_ascii_whitespace() || c == '>').unwrap_or(rest.len());
                let end = if rest[end..].starts_with('>') && rest[..end].ends_with('/') { end - 1 } else { end };
                (at..at + end, false)
            }
        };
        i = value.end + usize::from(quoted);
        if matched {
            found = Some((value, quoted));
        }
    }
    found
}

/// `html` 里图片的地址，按出现顺序：`<img src>`，和 `<picture>` 里 `<source srcset>` 的第一个。
/// 注释、代码、脚本里写的不算
pub fn image_srcs(html: &str) -> Vec<ImageSrc> {
    find_srcs(html, false)
}

/// 同 [`image_srcs`]，另外也找视频和音频：`<video>`、`<audio>` 和里面 `<source>` 的 `src`
pub fn media_srcs(html: &str) -> Vec<ImageSrc> {
    find_srcs(html, true)
}

fn find_srcs(html: &str, av: bool) -> Vec<ImageSrc> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut in_picture = false;
    while let Some(at) = html[from..].find('<').map(|rel| from + rel) {
        if html[at..].starts_with("<!--") {
            let Some(end) = html[at + 4..].find("-->") else {
                break;
            };
            from = at + 4 + end + 3;
            continue;
        }
        let closing = "</picture";
        if html.as_bytes()[at..].get(..closing.len()).is_some_and(|t| t.eq_ignore_ascii_case(closing.as_bytes())) {
            in_picture = false;
        }
        let Some((name, _, self_closing, end)) = parse_open_tag(html, at) else {
            from = at + 1;
            continue;
        };
        from = end;
        let tag = &html[at..end];
        match name.as_str() {
            "script" | "style" | "pre" | "textarea" | "svg" if !self_closing => {
                let Some(close) = find_ascii_ci(&html[end..], &format!("</{name}")) else {
                    break;
                };
                from = end + close;
            }
            "picture" => in_picture = true,
            "img" | "video" | "audio" | "source" if name == "img" || (av && !(name == "source" && in_picture)) => {
                if let Some((range, quoted)) = attr_range(tag, "src") {
                    let url = decode_entities(&tag[range.clone()]);
                    if !url.is_empty() {
                        out.push(ImageSrc { range: at + range.start..at + range.end, url, quoted });
                    }
                }
            }
            "source" if in_picture => {
                if let Some((range, quoted)) = attr_range(tag, "srcset")
                    && let Some(first) = first_srcset_url(&tag[range.clone()])
                    // 后面还有别的尺寸又没加引号时没法只换这一个
                    && (quoted || first.len() == range.len())
                {
                    let start = at + range.start + tag[range].find(first).unwrap_or(0);
                    out.push(ImageSrc { range: start..start + first.len(), url: decode_entities(first), quoted });
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(html: &str) -> Vec<String> {
        image_srcs(html).into_iter().map(|s| s.url).collect()
    }

    #[test]
    fn videos_and_audio_are_found_only_when_asked() {
        let html = "<video src=\"a.mp4\" controls></video><video><source src='b.webm'></video><audio src=c.mp3></audio>\
            <picture><source src=\"no.png\" srcset=\"d.png\"></picture>";
        let all: Vec<String> = media_srcs(html).into_iter().map(|s| s.url).collect();
        assert_eq!(all, ["a.mp4", "b.webm", "c.mp3", "d.png"]);
        assert_eq!(urls(html), ["d.png"]);
    }

    /// 把 `old` 都换成 `new`
    fn replaced(html: &str, old: &str, new: &str) -> String {
        let mut out = html.to_string();
        for spot in image_srcs(html).into_iter().rev().filter(|s| s.url == old) {
            out.replace_range(spot.range.clone(), &spot.written(new));
        }
        out
    }

    #[test]
    fn finds_only_pictures_that_are_shown() {
        let html = "<!-- <img src=\"no.png\"> --><p title='<img src=x.png>'><IMG alt=\"src=y.png\" SRC = 'a b.png'/>\
            <pre><img src=\"code.png\"></pre><script>'<img src=\"js.png\">'</script>\
            <video><source src=\"v.mp4\" srcset=\"v.png\"></video><img data-src=\"lazy.png\" src=c&amp;d.png>1 < 2</p>";
        assert_eq!(urls(html), ["a b.png", "c&d.png"]);
        assert!(urls("<img><img src><img src=\"\"><img src=\"").is_empty());
        assert_eq!(urls("<!-- <img src=\"no.png\">"), [""; 0]);
    }

    #[test]
    fn swaps_the_address_and_nothing_else() {
        let html = "<p align=center>\n  <img  width=80% src='a.png' alt=\"a.png\">a.png<img src=a.png><img src=a.png/>\n</p>";
        assert_eq!(
            replaced(html, "a.png", "https://i.example/x?a=1&b='2'"),
            "<p align=center>\n  <img  width=80% src='https://i.example/x?a=1&amp;b=&#39;2&#39;' alt=\"a.png\">a.png\
             <img src=\"https://i.example/x?a=1&amp;b=&#39;2&#39;\"><img src=\"https://i.example/x?a=1&amp;b=&#39;2&#39;\"/>\n</p>"
        );
        assert_eq!(replaced(html, "b.png", "x"), html);
    }

    #[test]
    fn both_themes_of_a_picture_can_be_swapped() {
        let html = "<picture><source media=\"(prefers-color-scheme: dark)\" srcset=\"d.png 1x, d2.png 2x\"><img src=\"l.png\"></picture>";
        assert_eq!(urls(html), ["d.png", "l.png"]);
        assert_eq!(replaced(html, "d.png", "https://i/d.png"), html.replace("d.png 1x", "https://i/d.png 1x"));
    }
}
