use super::*;
use crate::ui::i18n::Locale;

fn article(md: &str) -> Article {
    article_in(md, None)
}

fn article_in(md: &str, base_dir: Option<&std::path::Path>) -> Article {
    let scope = ExportScope { base_dir, extra_roots: &[], locale: Locale::Chinese, skipped: None };
    render(md, &scope)
}

fn body(md: &str) -> String {
    article(md).html
}

/// 逐个标签检查：没有 class、id、样式表、变量、引用，属性都在允许的范围里
fn assert_safe(html: &str) {
    fn walk(nodes: &[DomNode]) {
        for node in nodes {
            let DomNode::Element(el) = node else { continue };
            assert!(!matches!(el.tag.as_str(), "style" | "script" | "blockquote" | "input" | "iframe" | "div" | "link"), "<{}>", el.tag);
            for (name, value) in &el.attrs {
                assert!(
                    ["style", "src", "alt", "href", "colspan", "rowspan", "data-ignore-width", "__raw_svg"].contains(&name.as_str())
                        || el.tag == "svg",
                    "<{} {name}=\"{value}\">",
                    el.tag
                );
            }
            walk(&el.children);
        }
    }
    for banned in ["var(--", "class=", " id=", "<defs", "<use", "<marker", "url(", "<style", "color-mix", "foreignObject", "href=\"#"] {
        assert!(!html.contains(banned), "{banned} left in {html}");
    }
    walk(&parse_dom(html));
}

const SAMPLE: &str = include_str!("sample.md");

#[test]
fn every_element_ends_up_inline_and_safe() {
    assert_safe(&body(SAMPLE));
}

#[test]
fn text_elements_carry_their_own_style() {
    let html = body("## 标题 **重点**\n\n**粗** *斜* ~~删~~ ==亮== `code`");
    for tag in ["<h2 style=\"", "<p style=\"", "<strong style=\"", "<em style=\"", "<code style=\""] {
        assert!(html.contains(tag), "{tag} missing in {html}");
    }
    assert!(html.contains("line-through"));
    assert!(html.contains("background:#fff1a8"));
}

#[test]
fn heading_space_depends_on_what_comes_before() {
    let html = body("# 一\n\n## 二\n\n字\n\n## 三");
    let tops: Vec<&str> = html.split("margin:").filter(|s| s.contains("font-weight:600;color:#1d1d1f;word")).map(|s| s.split(' ').next().unwrap()).collect();
    assert_eq!(tops, ["0px", "24px", "48px"]);
}

#[test]
fn code_keeps_indentation_and_line_breaks() {
    let html = body("```rust\nfn main() {\n    let 名字 = 1;\n\n\tcall();\n}\n```");
    let code = &html[html.find("<pre").unwrap()..html.find("</pre>").unwrap()];
    assert!(!code.contains('\n'));
    assert_eq!(code.matches("<br/>").count(), 4);
    assert!(code.contains("<br/>&nbsp;&nbsp;&nbsp;&nbsp;"));
    assert!(code.contains("style=\"color:"));
    // 粘到不认 HTML 的地方，代码还是原样
    assert!(article("```\na\n  b\n```").text.contains("a\n  b"));
}

#[test]
fn nested_lists_follow_their_item() {
    let html = body("- 一\n  - 二\n    1. 三\n- 四\n\n1. a\n2. b");
    fn no_list_in_item(nodes: &[DomNode], inside: bool) {
        for node in nodes {
            if let DomNode::Element(el) = node {
                assert!(!(inside && matches!(el.tag.as_str(), "ul" | "ol")));
                no_list_in_item(&el.children, inside || el.tag == "li");
            }
        }
    }
    no_list_in_item(&parse_dom(&html), false);
    let text = article("- 一\n  - 二\n- 四\n\n3. a\n4. b").text;
    assert!(text.contains("• 一\n◦ 二\n• 四\n3. a\n4. b"), "{text}");
}

#[test]
fn task_items_show_their_state() {
    let text = article("- [x] 做完\n- [ ] 没做").text;
    assert!(text.contains("☑\u{fe0e} 做完\n☐ 没做"), "{text}");
}

#[test]
fn links_become_numbered_references() {
    let a = article("[甲](https://a.com/x) [乙](https://b.com) [又是甲](https://a.com/x) <https://c.com> [节](#sec) [文](https://mp.weixin.qq.com/s/1)[^n]\n\n[^n]: 脚注见 [丁](https://d.com)。");
    assert_eq!(a.html.matches("<a ").count(), 1);
    assert!(a.html.contains("href=\"https://mp.weixin.qq.com/s/1\""));
    assert!(a.text.contains("甲[1] 乙[2] 又是甲[1] https://c.com 节 文[3]"), "{}", a.text);
    assert!(a.text.ends_with("参考资料\n[1] 甲: https://a.com/x\n[2] 乙: https://b.com\n[3] 脚注见 丁 (https://d.com)。"), "{}", a.text);
}

#[test]
fn alerts_get_a_title_and_quotes_do_not_use_blockquote() {
    let a = article("> [!WARNING]\n> 小心\n\n> 普通引用");
    assert!(a.text.starts_with("注意\n小心\n普通引用"), "{}", a.text);
    assert!(!a.html.contains("[!"));
    assert_safe(&a.html);
}

#[test]
fn wide_tables_scroll_and_keep_alignment() {
    let html = body("| 名称 | 数量 |\n|:-:|--:|\n| 很长很长的一段说明文字 | 1 |");
    assert!(html.contains("<section data-ignore-width=\"\" style=\"margin:28px 0;max-width:100%;overflow-x:auto;"));
    assert!(html.contains("text-align:center"));
    assert!(html.contains("text-align:right"));
}

#[test]
fn formulas_and_diagrams_are_plain_paths() {
    let html = body("行内 $a^2$\n\n$$\n\\frac{1}{x}\n$$\n\n```mermaid\ngraph LR\nA[开始] --> B[结束]\n```");
    assert_eq!(html.matches("<svg").count(), 3, "{html}");
    assert!(html.contains("<path"));
    assert!(html.contains("开始"));
    assert!(html.contains("max-width:300% !important"));
    assert_safe(&html);
    assert!(article("行内 $a^2$ 后").text.contains("行内 a^2 后"));
    // 上标要落在画布里，说明 `<use>` 的位移算进去了
    let square = &html[html.find("<svg").unwrap()..html.find("</svg>").unwrap()];
    let last = &square[square.rfind("d=\"M").unwrap() + 4..];
    let y: f32 = last.split([' ', 'L', 'C', 'Q']).nth(1).unwrap().parse().unwrap();
    assert!((0.0..60.0).contains(&y), "{square}");
    // 画不出来的图和公式退回源码
    assert!(body("```mermaid\nnot a diagram\n```").contains("<pre"));
}

#[test]
fn local_images_are_embedded_and_missing_ones_are_marked() {
    let dir = std::env::temp_dir().join(format!("plume-wechat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 30, 30, 255])).save(dir.join("图 1.png")).unwrap();
    let a = article_in("![一张红图](<图 1.png>)\n\n![没有](nope.png)\n\n<video src=\"a.mp4\"></video>", Some(&dir));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(a.html.contains("src=\"data:image/png;base64,"));
    assert!(a.text.contains("一张红图"));
    assert!(a.text.contains("需要手动插入图片: nope.png"), "{}", a.text);
    assert!(a.text.contains("需要手动插入视频: a.mp4"), "{}", a.text);
    assert_eq!(a.missing, 2);
}

#[test]
fn remote_images_stay_remote_only_when_wechat_can_fetch_them() {
    assert!(is_public_url("https://img.example.com/a.png"));
    for url in ["http://localhost:8080/a.png", "http://192.168.1.2/a.png", "http://nas/a.png", "http://nas.local/a.png", "http://[::1]/a.png"] {
        assert!(!is_public_url(url), "{url}");
    }
    assert!(needs_conversion_by_name("https://x.com/a.WEBP?w=1"));
    assert!(!needs_conversion_by_name("https://x.com/a.png"));
    assert!(body("![](https://img.example.invalid/a.png)").contains("src=\"https://img.example.invalid/a.png\""));
}

#[test]
fn html_blocks_keep_only_layout() {
    let html = body("<div align=\"center\" onclick=\"x()\"><font color=\"red\">红</font> <span style=\"color:var(--x);font-weight:bold\">粗</span></div>\n\n<details><summary>更多</summary>\n\n里面\n\n</details>\n\n[TOC]");
    assert!(html.contains("text-align:center;"));
    assert!(html.contains("color:#ff0000;") || html.contains("color:#FF0000;"), "{html}");
    assert!(!html.contains("onclick") && !html.contains("TOC"));
    assert!(html.contains("更多") && html.contains("里面"));
    assert_safe(&html);
}

#[test]
fn front_matter_is_left_out() {
    let text = article("---\ntitle: 秘密\n---\n\n正文").text;
    assert_eq!(text, "正文");
}
