//! SVG 里嵌着的图片怎么读。usvg 读嵌在里面的 SVG 时会丢掉其中的所有图片，
//! 而热图、显微图这类图表就是 SVG 里放一张位图，白板导出时又会把它再嵌进一层 SVG，不处理就只剩坐标轴。
//! 这里按浏览器的规则来：嵌着的 SVG 可以带直接写在里面的图片（`data:`），不能再去读别的文件。

use std::sync::Arc;

use resvg::usvg;

/// 最多往里读几层：白板 → 贴进来的白板图 → 图表 → 位图，再多就不是正常的图了
const MAX_DEPTH: usize = 4;

/// 按 SVG 的内容给出解析选项（要不要字体）。
type OptionsFor = fn(&[u8]) -> usvg::Options<'static>;

/// 最外层 SVG 用的图片读取方式。嵌在里面的 SVG 按 `options` 各自准备字体：
/// 外层没有文字、里面有的，也要读得出来。
pub(crate) fn image_resolver(options: OptionsFor) -> usvg::ImageHrefResolver<'static> {
    usvg::ImageHrefResolver {
        resolve_data: data_resolver(options, MAX_DEPTH),
        ..Default::default()
    }
}

fn data_resolver(options: OptionsFor, depth: usize) -> usvg::ImageHrefDataResolverFn<'static> {
    let usual = usvg::ImageHrefResolver::default_data_resolver();
    Box::new(move |mime: &str, data: Arc<Vec<u8>>, outer: &usvg::Options| {
        if mime != "image/svg+xml" {
            return usual(mime, data, outer);
        }
        let depth = depth.checked_sub(1)?;
        let data = super::resolve_css_vars(&data);
        let inner = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: data_resolver(options, depth),
                resolve_string: Box::new(|_, _| None),
            },
            ..options(&data)
        };
        usvg::Tree::from_data(&data, &inner).ok().map(usvg::ImageKind::SVG)
    })
}

#[cfg(test)]
mod tests {
    use super::super::{encode_base64, encode_rgba_to_png, parse_svg};
    use resvg::tiny_skia::{Pixmap, Transform};

    fn svg(content: &str) -> String {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="20" height="20">{content}</svg>"#
        )
    }

    fn image(mime: &str, data: &[u8]) -> String {
        format!(r#"<image width="20" height="20" xlink:href="data:{mime};base64,{}"/>"#, encode_base64(data))
    }

    fn red_png() -> Vec<u8> {
        encode_rgba_to_png(&[250, 0, 0, 255].repeat(16), 4, 4).unwrap()
    }

    fn shows_red(svg: &str) -> bool {
        let tree = parse_svg(svg.as_bytes()).unwrap();
        let mut pixmap = Pixmap::new(20, 20).unwrap();
        resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
        pixmap.pixel(10, 10).is_some_and(|pixel| pixel.red() > 200 && pixel.alpha() == 255)
    }

    /// 在 `content` 外面再套 `layers` 层 SVG
    fn wrapped(content: String, layers: usize) -> String {
        (0..layers).fold(svg(&content), |inner, _| svg(&image("image/svg+xml", inner.as_bytes())))
    }

    #[test]
    fn bitmaps_inside_embedded_svgs_are_kept() {
        for layers in 0..=super::MAX_DEPTH {
            assert!(shows_red(&wrapped(image("image/png", &red_png()), layers)), "{layers}");
        }
        assert!(!shows_red(&wrapped(image("image/png", &red_png()), super::MAX_DEPTH + 1)));
    }

    #[test]
    fn css_variables_work_inside_embedded_svgs() {
        let chart = r#"<style>:root { --hot: #fa0000 }</style><rect width="20" height="20" fill="var(--hot)"/>"#;
        assert!(shows_red(&wrapped(chart.to_string(), 1)));
    }

    #[test]
    fn embedded_svgs_cannot_read_other_files() {
        let path = std::env::temp_dir().join(format!("plume-nested-{}.png", std::process::id()));
        std::fs::write(&path, red_png()).unwrap();
        let linked = format!(r#"<image width="20" height="20" xlink:href="{}"/>"#, path.display());
        let shown = shows_red(&wrapped(linked, 1));
        let _ = std::fs::remove_file(&path);
        assert!(!shown);
    }
}
