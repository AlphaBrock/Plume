//! 导出矢量 PDF：先写成和 SVG 一样的内容，再转成一页。文字还是能选中、能搜索的文字，用到的字嵌在文件里；
//! 公式、形状是路径，页面正好是图的大小。

use svg2pdf::{ConversionOptions, PageOptions};

use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::figure::paper::Page;
use crate::whiteboard::render::picture;

use super::svg;

/// 出错时返回说明。`background` 为 false 时没有底色。
pub fn export(page: &Page, measure: Measure, background: bool) -> Result<Vec<u8>, String> {
    let markup = svg::draw(&page.elements, page.area, measure, background);
    let tree = picture::parse_svg(markup.as_bytes()).ok_or("the drawing is not a valid SVG")?;
    let size = PageOptions { dpi: page.units_per_inch() };
    let convert = |embed_text| svg2pdf::to_pdf(&tree, ConversionOptions { embed_text, ..ConversionOptions::default() }, size);
    // 个别字体嵌不进去：把字描成轮廓，样子一样，只是不能选中
    convert(true).or_else(|_| convert(false)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::tests::element;
    use crate::whiteboard::core::model::{Element, Kind, Style};
    use crate::whiteboard::figure::paper;
    use crate::whiteboard::render::{self, formula};

    fn media_box(pdf: &[u8]) -> Vec<f32> {
        let text = String::from_utf8_lossy(pdf);
        let start = text.find("/MediaBox [").unwrap() + "/MediaBox [".len();
        text[start..start + text[start..].find(']').unwrap()].split_whitespace().map(|number| number.parse().unwrap()).collect()
    }

    #[test]
    fn the_page_is_as_wide_as_the_frame_says() {
        let mut frame = element(Kind::Frame, 0., 0., 890., 445.);
        frame.id = "page".into();
        paper::set_width(&mut frame, Some(89.));
        let mut node = element(Kind::Rectangle, 50., 50., 200., 80.);
        node.text = "编码器 Encoder".into();
        let mut math = formula::element("f".into(), 1, "\\frac{a}{b}", Style::default()).unwrap();
        (math.x, math.y) = (400., 100.);
        let mut elements = vec![frame, node, math];
        for element in &mut elements[1..] {
            element.frame = Some("page".into());
        }
        let refs: Vec<&Element> = elements.iter().collect();
        let page = Page::of(&refs, &elements).unwrap();
        let pdf = export(&page, render::measure, true).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        let size = media_box(&pdf);
        assert!((size[2] - 89. * paper::POINTS_PER_MM).abs() < 0.1 && (size[3] - 44.5 * paper::POINTS_PER_MM).abs() < 0.1, "{size:?}");
        // 公式、形状都是矢量，没有贴图
        assert!(!String::from_utf8_lossy(&pdf).contains("/Subtype /Image"));
    }
}
