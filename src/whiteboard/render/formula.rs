//! 画布上的公式：一张矢量图，LaTeX 源码和字号记在 customData 里，双击能再改。
//! 别的程序打开时就是一张图片。颜色就是元素的描边色，写在 SVG 里；拖大拖小后的字号按高度换算。

use std::sync::Arc;

use serde_json::{Value, json};

use super::picture::SVG_MIME;
use crate::media::mermaid_engine::math_svg_for_board;
use crate::whiteboard::core::model::{Color, Element, Kind, Picture, Style, Vec2, vec2};
use crate::whiteboard::core::tex::bare;

/// customData 里的键
const MARK: &str = "plumeFormula";
/// 源码最长多少字节
const MAX_TEX: usize = 4096;
/// 公式和外面的形状之间至少留多宽（左右、上下）
pub const MARGIN: (f32, f32) = (22., 14.);

/// 公式的 LaTeX 源码；不是公式时是 None。
pub fn source(element: &Element) -> Option<&str> {
    if element.kind != Kind::Image {
        return None;
    }
    element.custom(MARK)?.get("tex")?.as_str()
}

/// 公式现在相当于多大的字。
pub fn font_size(element: &Element) -> Option<f32> {
    let mark = element.custom(MARK).filter(|_| element.kind == Kind::Image)?;
    let number = |key: &str| mark.get(key).and_then(Value::as_f64).map(|value| value as f32).filter(|value| *value > 0.);
    Some(number("size")? * element.height / number("height")?)
}

/// 元素的样式。公式的字号按它现在的大小算。
pub fn style(element: &Element) -> Style {
    Style { font_size: font_size(element).unwrap_or(element.style.font_size), ..element.style }
}

fn typeset(tex: &str, size: f32, color: Color) -> Result<(Picture, Vec2), String> {
    let tex = bare(tex);
    if tex.is_empty() {
        return Err("the formula is empty".into());
    }
    if tex.len() > MAX_TEX {
        return Err(format!("the formula is longer than {MAX_TEX} bytes"));
    }
    let (svg, width, height) = math_svg_for_board(tex, size, &color.hex())?;
    let digest = crate::platform::updater::sha256_hex(svg.as_bytes());
    let picture = Picture { id: digest[..32].to_string(), mime: SVG_MIME.into(), data: Arc::new(svg.into_bytes()) };
    Ok((picture, vec2(width, height)))
}

/// 换成另一条公式、另一种字号或颜色（描边色），中心不动。写错了时返回出错说明，元素不变。
pub fn set(element: &mut Element, tex: &str, size: f32) -> Result<(), String> {
    let (picture, extent) = typeset(tex, size, element.style.stroke)?;
    let center = element.center();
    element.picture = Some(picture);
    (element.width, element.height) = (extent.x, extent.y);
    (element.x, element.y) = (center.x - extent.x / 2., center.y - extent.y / 2.);
    element.set_custom(MARK, Some(json!({ "tex": bare(tex), "size": size, "height": extent.y })));
    Ok(())
}

/// 一条新公式，左上角在原点。颜色是 `style.stroke`，字号是 `style.font_size`。
pub fn element(id: String, seed: u32, tex: &str, style: Style) -> Result<Element, String> {
    let mut element = Element::new(Kind::Image, id, seed, Style { background: None, ..style }, Vec2::default());
    set(&mut element, tex, style.font_size)?;
    (element.x, element.y) = (0., 0.);
    Ok(element)
}

/// 和公式编在一组、围着它的空形状：Mermaid 里整段写成公式的节点就是这样两块。
pub fn host<'a>(formula: &Element, elements: &'a [Element]) -> Option<&'a Element> {
    let center = formula.center();
    elements.iter().find(|shape| shape.kind.is_shape() && shape.text.trim().is_empty() && grouped(shape, formula) && shape.encloses(center))
}

/// 形状里放着的公式，见 [`host`]。
pub fn inside<'a>(shape: &Element, elements: impl IntoIterator<Item = &'a Element>) -> Option<&'a Element> {
    if !shape.kind.is_shape() || !shape.text.trim().is_empty() || shape.groups.is_empty() {
        return None;
    }
    elements.into_iter().find(|formula| source(formula).is_some() && grouped(shape, formula) && shape.encloses(formula.center()))
}

fn grouped(a: &Element, b: &Element) -> bool {
    a.groups.iter().any(|group| b.groups.contains(group))
}

/// 放得下这条公式的形状要多大：菱形、椭圆四角是空的，要大一些。
pub fn room(kind: Kind, formula: Vec2) -> Vec2 {
    let full = vec2(formula.x + MARGIN.0 * 2., formula.y + MARGIN.1 * 2.);
    match kind {
        Kind::Diamond => vec2(formula.x * 1.6 + MARGIN.0 * 2., formula.y * 2. + MARGIN.1 * 2.),
        Kind::Ellipse => vec2(formula.x * 1.25 + MARGIN.0 * 2., formula.y * 1.4 + MARGIN.1 * 2.),
        _ => full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::codec::{file, svg};
    use crate::whiteboard::render;

    const HILL: &str = "\\frac{[D]^n}{EC_{50}^n + [D]^n}";

    fn hill() -> Element {
        element("hill".into(), 1, HILL, Style { stroke: Color(0x12, 0x34, 0x56), font_size: 20., ..Style::default() }).unwrap()
    }

    #[test]
    fn a_formula_is_a_vector_picture_that_keeps_its_source() {
        let formula = hill();
        assert!(formula.width > 60. && formula.height > 25., "{} {}", formula.width, formula.height);
        assert_eq!(source(&formula), Some(HILL));
        assert_eq!(font_size(&formula), Some(20.));
        // 存盘再读回来还是公式
        let saved = file::save(std::slice::from_ref(&formula), render::measure);
        let loaded = file::load(&saved).unwrap().elements;
        assert_eq!(loaded, std::slice::from_ref(&formula));
        assert_eq!(source(&loaded[0]), Some(HILL));
        // 画得出来，颜色是描边色；导出的 SVG 里也是矢量
        let mut renderer = render::Renderer::default();
        let pixmap = render::export(&mut renderer, &[&formula], 2., true).unwrap();
        let ink = pixmap.pixels().iter().filter(|pixel| (pixel.red(), pixel.green(), pixel.blue()) == (0x12, 0x34, 0x56)).count();
        assert!(ink > 100, "{ink}");
        assert!(svg::export(&[&formula], render::measure, true).unwrap().contains("data:image/svg+xml"));
    }

    #[test]
    fn stretching_changes_the_font_size_and_editing_keeps_it() {
        let mut formula = hill();
        (formula.width, formula.height) = (formula.width * 2., formula.height * 2.);
        assert_eq!(font_size(&formula), Some(40.));
        let center = formula.center();
        set(&mut formula, "$$x$$", 40.).unwrap();
        assert_eq!(source(&formula), Some("x"));
        assert!((formula.center() - center).length() < 0.01);
        assert!((font_size(&formula).unwrap() - 40.).abs() < 0.01);
    }

    #[test]
    fn mistakes_are_reported_and_change_nothing() {
        let mut formula = hill();
        let before = formula.clone();
        for tex in ["\\frac{1}{", "", "  ", "{x", &"x".repeat(MAX_TEX + 1)] {
            assert!(set(&mut formula, tex, 20.).is_err(), "{tex}");
        }
        assert_eq!(formula, before);
    }
}
