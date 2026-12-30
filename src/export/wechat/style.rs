//! 公众号文章的样式。公众号会丢掉 `<style>` 和 class，每个元素的样式都要直接写在标签上，
//! 所以这里给出的是现成的声明串，没有选择器，也没有变量。
//!
//! 样式依 `docs/DESIGN.md`，底子和导出网页的 `page.css` 一样：靠字号和留白分层，只有一种强调色，
//! 没有阴影和渐变。公众号主要在手机上看，大标题和留白按窄屏收小了一档。
//! 文章没有网页那样的版面撑着，另加了几处点缀：二级标题的短蓝线、引号、提示块的淡底色、表头的蓝线。
//! 点缀到此为止，不再往别的元素上加。

const INK: &str = "#1d1d1f";
pub const MUTED: &str = "#6e6e73";
pub const QUOTE_INK: &str = "#4a4a4f";
const ACCENT: &str = "#0066cc";
const SURFACE: &str = "#f5f5f7";
const HAIRLINE: &str = "#e0e0e0";
const SANS: &str = "system-ui,-apple-system,BlinkMacSystemFont,'Helvetica Neue','PingFang SC','Microsoft YaHei UI','Microsoft YaHei',sans-serif";
/// 中文字体排在 `monospace` 前面，不然代码里的中文会落到宋体
const MONO: &str = "'SF Mono',Menlo,Consolas,'PingFang SC','Microsoft YaHei UI','Microsoft YaHei',monospace";

/// 图片、表格、代码块这些独立的块上下的留白；`tight` 是在引用、提示块、列表项里
pub fn block_margin(tight: bool, last: bool) -> &'static str {
    match (tight, last) {
        (false, _) => "28px 0",
        (true, false) => "10px 0",
        (true, true) => "10px 0 0",
    }
}

pub const PARAGRAPH: &str = "0 0 20px";

/// 列表项里的续行、提示块里的列表这些也各自写全字号和行高：公众号里嵌套元素不一定继承得到
fn text(ink: &str) -> String {
    format!("font-size:17px;line-height:1.7;color:{ink};")
}

pub fn article() -> String {
    format!("font-family:{SANS};{}text-align:left;word-wrap:break-word;", text(INK))
}

/// `top` 是标题上面的留白，见 [`heading_top`]
pub fn heading(depth: u8, top: u32) -> String {
    let look = match depth {
        1 => "24px;font-size:28px;line-height:1.3;letter-spacing:-0.01em",
        2 => "20px;font-size:22px;line-height:1.35",
        3 => "12px;font-size:19px;line-height:1.4",
        4 => "8px;font-size:17px;line-height:1.45",
        _ => "8px;font-size:14px;line-height:1.45",
    };
    let ink = if depth == 6 { MUTED } else { INK };
    let line = if depth == 2 { format!("border-bottom:1px solid {HAIRLINE};") } else { String::new() };
    format!("margin:{top}px 0 {look};font-weight:600;color:{ink};word-break:break-word;{line}")
}

/// 二级标题的文字下面压一段蓝线，盖住通栏的那条细线
pub fn section_title() -> String {
    format!("display:inline-block;max-width:100%;margin:0 0 -1px;padding:0 0 8px;border-bottom:3px solid {ACCENT};")
}

/// 开头的标题上面不留白，紧跟在上级标题后面的少留一些；`above` 是紧挨着的上一个标题的级别
pub fn heading_top(depth: u8, first: bool, above: Option<u8>) -> u32 {
    match depth {
        _ if first => 0,
        _ if above.is_some_and(|above| above < depth) => 24,
        1 | 2 => 48,
        3 => 32,
        _ => 24,
    }
}

pub fn paragraph(margin: &str, ink: Option<&str>) -> String {
    format!("margin:{margin};{}", text(ink.unwrap_or(INK)))
}

/// 嵌在别的块里的引用只用一条竖线，不再套底色和引号
pub fn quote(margin: &str, nested: bool) -> String {
    let look = if nested {
        format!("padding:0 0 0 16px;border-left:2px solid {HAIRLINE};")
    } else {
        format!("padding:16px 20px;border-radius:11px;background:{SURFACE};")
    };
    format!("margin:{margin};{look}{}", text(QUOTE_INK))
}

/// 引号字形只占一行的上半截，下边距收回去
pub fn quote_mark() -> String {
    format!("margin:0 0 -12px;font-family:Georgia,'Times New Roman',serif;font-size:40px;line-height:1;color:{ACCENT};")
}

pub fn alert(margin: &str, tint: &str) -> String {
    format!("margin:{margin};padding:16px 20px;border-radius:11px;background:{tint};{}", text(INK))
}

pub fn alert_title(color: &str) -> String {
    format!("margin:0 0 4px;font-size:15px;line-height:1.5;font-weight:600;color:{color};")
}

/// 列表的缩进由每一项自己留，见 [`list_item`]
pub fn list(nested: bool, tight: bool, last: bool) -> String {
    let margin = match (nested, tight) {
        (true, _) => "0;padding:0 0 0 1.4em",
        (false, true) if last => "0;padding:0",
        (false, true) => "0 0 10px;padding:0",
        (false, false) => "0 0 20px;padding:0",
    };
    format!("list-style:none;margin:{margin};")
}

/// `marker` 是记号占的宽度，折行后的文字和第一行对齐
pub fn list_item(marker: f32, ink: Option<&str>) -> String {
    format!("display:block;list-style:none;margin:6px 0;padding-left:{marker}em;text-indent:-{marker}em;{}", text(ink.unwrap_or(INK)))
}

pub fn list_marker(marker: f32) -> String {
    format!("display:inline-block;width:{marker}em;text-indent:0;color:{ACCENT};")
}

/// `on_surface`：在灰底的提示块里，换成白底才分得出来
pub fn code_block(margin: &str, on_surface: bool) -> String {
    format!(
        "margin:{margin};padding:0;border-radius:11px;overflow-x:auto;text-align:left;text-indent:0;font-size:14px;line-height:1.6;color:#{:06x};background:{};",
        crate::markdown::highlight::palette(false).text,
        if on_surface { "#ffffff" } else { SURFACE }
    )
}

pub fn code_lang() -> String {
    format!("display:block;padding:12px 20px 0;font-family:{SANS};font-size:12px;line-height:1.4;color:{MUTED};")
}

/// 横向滚动靠 `-webkit-box`，里面要再套一层块，否则有的 Chromium 会把各行排到一行里
pub fn code_block_inner(labelled: bool) -> String {
    let top = if labelled { 8 } else { 16 };
    format!("display:-webkit-box;margin:0;padding:{top}px 20px 16px;overflow-x:auto;text-indent:0;white-space:nowrap;font-family:{MONO};font-size:14px;line-height:1.6;color:inherit;background:none;")
}

pub fn code() -> String {
    format!("font-family:{MONO};font-size:0.86em;padding:0.18em 0.42em;border-radius:5px;color:inherit;background:rgba(0,0,0,0.05);word-break:break-word;")
}

pub fn kbd() -> String {
    format!("font-family:{MONO};font-size:0.86em;padding:0.18em 0.5em;border:1px solid {HAIRLINE};border-radius:5px;color:inherit;background:none;")
}

pub const STRONG: &str = "font-weight:600;color:inherit;";
pub const MARK: &str = "padding:0 0.2em;border-radius:4px;background:#fff1a8;color:#1d1d1f;";
pub const DONE: &str = "text-decoration:line-through;";

pub fn link() -> String {
    format!("color:{ACCENT};text-decoration:none;word-break:break-word;")
}

pub fn reference_mark() -> String {
    format!("font-size:0.75em;line-height:1;vertical-align:super;color:{ACCENT};")
}

pub fn caption() -> String {
    format!("margin:8px 0 0;font-size:14px;line-height:1.45;color:{MUTED};text-align:center;")
}

pub fn missing() -> String {
    format!("padding:4px 12px;border-radius:8px;font-size:14px;color:{MUTED};background:{SURFACE};")
}

/// 分隔线写成居中的三个点
pub fn rule() -> String {
    format!("margin:40px 0;font-size:17px;line-height:1.7;letter-spacing:0.6em;text-indent:0.6em;text-align:center;color:{MUTED};")
}

pub const TABLE: &str = "border-collapse:collapse;min-width:100%;margin:0;border:none;";

/// 只留横线，首尾两列贴着正文两边；公众号给单元格自带边框，四边都要写明
pub fn cell(header: bool, align: &str, min_width: f32, first: bool, last: bool) -> String {
    let (left, right) = (if first { "0" } else { "16px" }, if last { "0" } else { "16px" });
    let look = if header {
        format!("border-bottom:2px solid {ACCENT};padding:0 {right} 8px {left};color:{INK};font-size:15px;font-weight:600;")
    } else {
        format!("border-bottom:1px solid {HAIRLINE};padding:12px {right} 12px {left};color:{INK};font-size:15px;font-weight:400;")
    };
    format!("border:none;background:none;vertical-align:top;line-height:1.55;min-width:{min_width:.1}em;text-align:{align};{look}")
}

pub fn references_title() -> String {
    format!("margin:48px 0 8px;padding:24px 0 0;border-top:1px solid {HAIRLINE};font-size:14px;line-height:1.45;font-weight:600;color:{INK};")
}

pub fn reference() -> String {
    format!("margin:6px 0;font-size:14px;line-height:1.55;color:{MUTED};word-break:break-all;")
}
