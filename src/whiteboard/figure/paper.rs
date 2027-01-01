//! 印到纸上多大：画框可以定一个毫米宽度，里面的字按比例换算成磅，导出时正好裁到画框、按这个宽度出图。
//! 宽度记在画框的 customData 里，别的 Excalidraw 软件会原样保留。

use serde_json::json;

use crate::whiteboard::core::model::{Element, Kind, Rect};
use crate::whiteboard::render::{self, formula};

const PRINT_WIDTH: &str = "plumePrintMm";
/// 能填的毫米宽度
const MIN_WIDTH: f32 = 10.;
const MAX_WIDTH: f32 = 1000.;
const MM_PER_INCH: f32 = 25.4;
pub const POINTS_PER_MM: f32 = 72. / MM_PER_INCH;
/// 没定宽度时，画布上的一个单位当作屏幕上的一个像素
const SCREEN_DPI: f32 = 96.;

/// 画框印出来多宽（毫米）；没定是 None
pub fn width(frame: &Element) -> Option<f32> {
    if frame.kind != Kind::Frame {
        return None;
    }
    let mm = frame.custom(PRINT_WIDTH)?.as_f64()? as f32;
    (MIN_WIDTH..=MAX_WIDTH).contains(&mm).then_some(mm)
}

pub fn set_width(frame: &mut Element, mm: Option<f32>) {
    // 存一位小数：88.9 这样的宽度原样读回来
    let mm = mm.map(|mm| json!((f64::from(mm.clamp(MIN_WIDTH, MAX_WIDTH)) * 10.).round() / 10.));
    frame.set_custom(PRINT_WIDTH, mm);
}

/// 用户填的宽度：只认数字，单位写不写都行
pub fn parse_width(text: &str) -> Option<f32> {
    let mm: f32 = text.trim().trim_end_matches("mm").trim_end_matches("毫米").trim().parse().ok()?;
    (MIN_WIDTH..=MAX_WIDTH).contains(&mm).then_some(mm)
}

/// 画布上一个单位印出来多少磅
pub fn points_per_unit(frame: &Element) -> Option<f32> {
    Some(width(frame)? / frame.width.max(1.) * POINTS_PER_MM)
}

/// `element` 在哪个定了宽度的画框里
pub fn home<'a>(element: &Element, elements: impl IntoIterator<Item = &'a Element>) -> Option<&'a Element> {
    let frame = element.frame.as_deref()?;
    elements.into_iter().find(|other| other.id == frame && width(other).is_some())
}

/// 一批元素里最小的字多大（画布单位），没有字是 None。评论、画框的名称不印出来，不算
pub fn smallest_text<'a>(elements: impl IntoIterator<Item = &'a Element>) -> Option<f32> {
    elements
        .into_iter()
        .filter(|element| !matches!(element.kind, Kind::Comment | Kind::Frame))
        .filter_map(|element| formula::font_size(element).or((!element.text.trim().is_empty()).then_some(element.style.font_size)))
        .reduce(f32::min)
}

/// 要导出的一页：画哪些元素、画布上的哪一块、印出来多宽
#[derive(Clone, Debug)]
pub struct Page<'a> {
    pub elements: Vec<&'a Element>,
    pub area: Rect,
    /// 印出来多宽；没定时按屏幕大小
    pub width_mm: Option<f32>,
}

impl<'a> Page<'a> {
    /// `chosen` 是要导出的元素，`all` 是整块画布。定了宽度的画框连同里面的东西单独导出时，
    /// 正好裁到画框的边，画框和名称不画；只导出画框里的几个元素时，大小也和在画框里一样。
    pub fn of(chosen: &[&'a Element], all: &[Element]) -> Option<Self> {
        let frames: Vec<&Element> = chosen.iter().copied().filter(|element| width(element).is_some()).collect();
        if let [frame] = frames[..] {
            let inner: Vec<&Element> = chosen.iter().copied().filter(|element| element.id != frame.id).collect();
            if frame.angle == 0. && !inner.is_empty() && inner.iter().all(|element| element.frame.as_ref() == Some(&frame.id)) {
                return Some(Self { elements: inner, area: frame.bounds(), width_mm: width(frame) });
            }
        }
        let area = render::export_area(chosen)?;
        let home = chosen.first().and_then(|element| home(element, all));
        let width_mm = home
            .filter(|home| chosen.iter().all(|element| element.frame.as_ref() == Some(&home.id)))
            .and_then(|home| Some(area.w * points_per_unit(home)? / POINTS_PER_MM));
        Some(Self { elements: chosen.to_vec(), area, width_mm })
    }

    /// 换成印出来 `mm` 宽
    pub fn with_width(mut self, mm: Option<f32>) -> Self {
        self.width_mm = mm;
        self
    }

    /// 画布上的一个单位当作几分之一英寸
    pub fn units_per_inch(&self) -> f32 {
        self.width_mm.map_or(SCREEN_DPI, |mm| self.area.w / (mm / MM_PER_INCH))
    }

    /// 要在纸上达到 `dpi`，画布上一个单位画几个像素
    pub fn scale(&self, dpi: f32) -> f32 {
        dpi / self.units_per_inch()
    }

    /// 印出来的宽高（毫米）
    pub fn size_mm(&self) -> (f32, f32) {
        let mm = MM_PER_INCH / self.units_per_inch();
        (self.area.w * mm, self.area.h * mm)
    }

    /// 印出来最小的字多少磅
    pub fn smallest_points(&self) -> Option<f32> {
        Some(smallest_text(self.elements.iter().copied())? * 72. / self.units_per_inch())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::model::tests::element;

    fn board() -> Vec<Element> {
        let mut frame = element(Kind::Frame, 100., 100., 890., 300.);
        frame.id = "page".into();
        set_width(&mut frame, Some(89.));
        let mut node = element(Kind::Rectangle, 150., 150., 200., 80.);
        (node.id, node.text, node.style.font_size) = ("node".into(), "编码器".into(), 20.);
        node.frame = Some("page".into());
        let mut other = element(Kind::Text, 2000., 0., 50., 20.);
        (other.id, other.text) = ("other".into(), "外面".into());
        vec![frame, node, other]
    }

    #[test]
    fn a_frame_keeps_its_width_and_scales_the_text_in_it() {
        let mut elements = board();
        assert_eq!(width(&elements[0]), Some(89.));
        // 10 个单位一毫米：20 的字是 2 毫米，约 5.67 磅
        assert!((20. * points_per_unit(&elements[0]).unwrap() - 5.669).abs() < 0.01);
        elements[0].width = 445.;
        assert!((20. * points_per_unit(&elements[0]).unwrap() - 11.339).abs() < 0.01);
        set_width(&mut elements[0], Some(88.9));
        assert_eq!(width(&elements[0]), Some(88.9));
        set_width(&mut elements[0], None);
        assert!(width(&elements[0]).is_none() && elements[0].kept.is_none());
        assert_eq!((parse_width(" 88.9 mm"), parse_width("120毫米"), parse_width("5"), parse_width("宽")), (Some(88.9), Some(120.), None, None));
    }

    #[test]
    fn a_page_is_cropped_to_its_frame_and_parts_keep_their_printed_size() {
        let elements = board();
        let refs: Vec<&Element> = elements.iter().collect();
        let page = Page::of(&refs[..2], &elements).unwrap();
        assert_eq!((page.elements.len(), page.area, page.width_mm), (1, elements[0].bounds(), Some(89.)));
        assert!((page.size_mm().1 - 30.).abs() < 0.01 && (page.smallest_points().unwrap() - 5.669).abs() < 0.01);
        assert!((page.scale(254.) - 1.).abs() < 1e-4);
        // 只选画框里的一个：大小和在画框里一样
        let part = Page::of(&refs[1..2], &elements).unwrap();
        assert!((part.width_mm.unwrap() - part.area.w / 10.).abs() < 0.01);
        // 还带着画框外面的：整块按屏幕大小
        let whole = Page::of(&refs, &elements).unwrap();
        assert!(whole.width_mm.is_none() && whole.elements.len() == 3);
        assert!((whole.with_width(Some(183.)).size_mm().0 - 183.).abs() < 0.01);
    }
}
