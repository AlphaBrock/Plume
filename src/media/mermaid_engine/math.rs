//! 纯 Rust 数学公式渲染：`mathra`（内嵌 STIX Two Math 子集字体）把 LaTeX 排成 SVG 路径与 MathML，
//! `resvg` 按字号、颜色、缩放光栅化。一条公式排版约 0.1–1ms，不需要 WebView2，也不写磁盘缓存。
//! `\text{中文}` 这类数学字体没有的字符第一次出现时，才在后台线程装入一份系统中文字体做回退。

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, OnceLock};

use gpui_kit::{App, Hsla, Rgba};

use crate::media::image_cache::{self, fnv1a_64, rasterize_path_svg_bytes};
use crate::media::mermaid_engine::{
    ENGINE, EngineState, MATH_ENGINE_VERSION, MATH_SCALE, MAX_MATH_RASTERS, MAX_MATH_RASTER_BYTES,
    MathImage, MathStatus, MathSvg, RasterKey,
};

pub fn math_cache_key(tex: &str, display: bool) -> u64 {
    fnv1a_64(&[
        b"math",
        MATH_ENGINE_VERSION.as_bytes(),
        &[u8::from(display)],
        tex.as_bytes(),
    ])
}

/// 数学字体缺字时的回退字体：按顺序取第一个存在的系统字体，整个进程只装一次。
/// mathra 会把字体文件整份留在内存里，所以优先体积小的黑体（约 10MB），没有再用微软雅黑等。
fn cjk_fallback_font() -> Option<mathra::font::FallbackFont> {
    static FONT: OnceLock<Option<mathra::font::FallbackFont>> = OnceLock::new();
    *FONT.get_or_init(|| {
        let dir = std::env::var_os("WINDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        [
            "simhei.ttf",
            "msyh.ttc",
            "Deng.ttf",
            "msjh.ttc",
            "YuGothR.ttc",
            "malgun.ttf",
        ]
        .iter()
        .find_map(|name| {
            let bytes = std::fs::read(dir.join(name)).ok()?;
            mathra::font::FallbackFont::load(bytes).ok()
        })
    })
}

/// 回退字体已经装过就返回它（不触发装载）。
fn loaded_fallback_font() -> Vec<mathra::font::FallbackFont> {
    mathra::font::FallbackFont::loaded().into_iter().take(1).collect()
}

/// 排版一条公式。先按严格模式：括号不配对、缺参数等写错的 TeX 报错（与原先 MathJax 一致，显示源码）；
/// 只是用了不支持的命令时，和 MathJax 一样照排、把该命令画成红字。缺字时装入回退字体再排，
/// 回退字体也没有的字符用宽松模式画成方框。嵌套深度由 mathra 限制在 64 层，不会爆栈。
pub(super) fn convert(tex: &str, display: bool) -> Result<mathra::Output, String> {
    let run = |strict: bool, fallback_fonts: &[mathra::font::FallbackFont]| {
        let options = mathra::Options {
            display,
            strict,
            fallback_fonts: fallback_fonts.to_vec(),
            ..Default::default()
        };
        std::panic::catch_unwind(AssertUnwindSafe(|| mathra::convert(tex, &options)))
            .map_err(|_| "formula renderer crashed".to_string())
    };
    let mut fallback = loaded_fallback_font();
    let mut strict = run(true, &fallback)?;
    if matches!(strict, Err(mathra::Error::MissingGlyph { .. })) {
        fallback = cjk_fallback_font().into_iter().collect();
        strict = run(true, &fallback)?;
    }
    match strict {
        Ok(out) => Ok(out),
        Err(mathra::Error::MissingGlyph { .. }) => run(false, &fallback)?.map_err(|e| e.to_string()),
        Err(err) => match run(false, &fallback)? {
            Ok(out) if !out.warnings.is_empty() && out.warnings.iter().all(|w| w.rule == "E-REC-1") => Ok(out),
            _ => Err(err.to_string()),
        },
    }
}

/// 根元素属性值（双引号）。
fn root_attr<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let at = head.find(&needle)? + needle.len();
    let rest = &head[at..];
    Some(&rest[..rest.find('"')?])
}

/// 把 mathra 的 SVG 规整成 `MathSvg`：尺寸从 viewBox 取（每 em 1000 单位，含字形左右出墨），
/// 根元素宽高改成按 16px 字号的像素值；去掉 `<title>`/`<metadata>`/`<style>`（语音、结构树、盲文），
/// 只留路径，缓存与导出都更小。颜色保持 `currentColor`。
pub(super) fn math_svg_from(svg: &str) -> Option<MathSvg> {
    let head_end = svg.find('>')?;
    let head = &svg[..head_end];
    let vb: Vec<f32> = root_attr(head, "viewBox")?
        .split([' ', ','])
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    let [vx, vy, vw, vh] = vb[..] else {
        return None;
    };
    if !(vw > 0.0 && vh > 0.0) {
        return None;
    }
    let (w, h, d) = (vw / 1000.0, vh / 1000.0, ((vh + vy) / 1000.0).max(0.0));
    let mut body = svg[head_end + 1..].to_string();
    for (open, close) in [("<title", "</title>"), ("<metadata", "</metadata>"), ("<style", "</style>")] {
        if let Some(start) = body.find(open)
            && let Some(len) = body[start..].find(close)
        {
            body.replace_range(start..start + len + close.len(), "");
        }
    }
    Some(MathSvg {
        svg: format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{vx} {vy} {vw} {vh}\" width=\"{}\" height=\"{}\">{body}",
            w * 16.0,
            h * 16.0
        ),
        width_em: w,
        height_em: h,
        depth_em: d,
    })
}

/// 排版并规整成 `MathSvg`（后台线程或导出时调用）。
pub(super) fn render_math_svg(tex: &str, display: bool) -> Result<MathSvg, String> {
    let out = convert(tex, display)?;
    math_svg_from(&out.svg).ok_or_else(|| "formula has no size".to_string())
}

fn hex_color(color: Hsla) -> String {
    let c = Rgba::from(color);
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
}

/// 把公式 SVG 按字号和颜色画成图（SVG 按 16px 字号排的，这里整体缩放）。
pub(super) fn rasterize_math(svg: &MathSvg, font_px: f32, color: Hsla, scale: f32) -> Result<MathImage, String> {
    let colored = svg.svg.replace("currentColor", &hex_color(color));
    let em = font_px * MATH_SCALE;
    let zoom = em / 16.0;
    let (cached, w16, h16) =
        rasterize_path_svg_bytes(colored.as_bytes(), f32::MAX, zoom * scale.max(1.0))?;
    let height = h16 * zoom;
    Ok(MathImage {
        cached: Arc::new(cached),
        width: w16 * zoom,
        height,
        baseline: height - svg.depth_em * em,
    })
}

fn store_raster(s: &mut EngineState, raster_key: RasterKey, img: MathImage) {
    s.insert_math_raster_with_budget(raster_key, img, MAX_MATH_RASTERS, MAX_MATH_RASTER_BYTES);
}

/// 同一条公式、同样颜色，按别的字号画过的图里最接近的一张，拉到现在的字号先顶着，
/// 换字号时不会闪成源码。
pub(super) fn stand_in(s: &EngineState, (tex, font, color, scale): RasterKey) -> Option<MathStatus> {
    let font = f32::from_bits(font);
    let away = |bits: u32| (f32::from_bits(bits) / font).ln().abs();
    let (key, img) = s
        .math_rasters
        .iter()
        .filter(|((t, _, c, k), _)| (*t, *c, *k) == (tex, color, scale))
        .min_by(|(a, _), (b, _)| away(a.1).total_cmp(&away(b.1)))?;
    let k = font / f32::from_bits(key.1);
    Some(MathStatus::Ready(Arc::new(MathImage {
        cached: img.cached.clone(),
        width: img.width * k,
        height: img.height * k,
        baseline: img.baseline * k,
    })))
}

/// 取一条公式的图：缓存里有就直接给，没有就放到后台线程排版并光栅化。
/// 渲染热路径只做纯内存哈希查找，绝不在 UI 线程排版或调用 `resvg`。
pub fn render_math(tex: &str, display: bool, font_px: f32, color: Hsla, scale: f32, cx: &mut App) -> MathStatus {
    let tex = tex.trim();
    if tex.is_empty() {
        return MathStatus::Failed("empty formula".to_string());
    }
    let key = math_cache_key(tex, display);
    let raster_key = (key, font_px.to_bits(), u32::from_be_bytes(hex_rgba(color)), scale.to_bits());

    let known = ENGINE.with(|state| {
        let mut s = state.borrow_mut();
        if let Some(img) = s.math_rasters.get(&raster_key).cloned() {
            s.touch_math_raster(raster_key);
            return Err(MathStatus::Ready(img));
        }
        let known = match s.math_done.get(&key).cloned() {
            Some(Err(err)) => return Err(MathStatus::Failed(err)),
            other => other.and_then(Result::ok),
        };
        let meanwhile = stand_in(&s, raster_key).unwrap_or(MathStatus::Pending);
        if !s.math_rasterizing.insert(raster_key) {
            return Err(meanwhile);
        }
        Ok((known, meanwhile))
    });
    let (known, meanwhile) = match known {
        Ok(known) => known,
        Err(status) => return status,
    };

    let tex_owned = tex.to_string();
    cx.spawn(async move |cx| {
        let res = cx
            .background_executor()
            .spawn(async move {
                let svg = match known {
                    Some(svg) => svg,
                    None => Arc::new(render_math_svg(&tex_owned, display)?),
                };
                let img = rasterize_math(&svg, font_px, color, scale)?;
                Ok::<_, String>((svg, img))
            })
            .await;
        ENGINE.with(|state| {
            let mut s = state.borrow_mut();
            s.math_rasterizing.remove(&raster_key);
            match res {
                Ok((svg, img)) => {
                    s.insert_math(key, Ok(svg));
                    store_raster(&mut s, raster_key, img);
                }
                Err(err) => s.insert_math(key, Err(err)),
            }
        });
        image_cache::notify_ui_refresh();
    })
    .detach();
    meanwhile
}

fn hex_rgba(color: Hsla) -> [u8; 4] {
    let c = Rgba::from(color);
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [b(c.r), b(c.g), b(c.b), b(c.a)]
}

/// 导出 HTML/Word 用的公式 SVG：现排（任意线程可调），宽高换成 em、颜色留 currentColor 跟随网页文字；
/// 行内公式按深度往下对齐基线。TeX 写错时返回 None（导出里保留源码）。
pub fn math_svg_for_export(tex: &str, display: bool) -> Option<String> {
    let svg = render_math_svg(tex.trim(), display).ok()?;
    let body = &svg.svg[svg.svg.find('>')? + 1..];
    let em = |v: f32| format!("{:.3}em", v * MATH_SCALE);
    let head = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{}\" width=\"{}\" height=\"{}\"",
        root_attr(&svg.svg, "viewBox")?,
        em(svg.width_em),
        em(svg.height_em)
    );
    let style = if display {
        String::new()
    } else {
        format!(" style=\"vertical-align:-{}\"", em(svg.depth_em))
    };
    Some(format!("{head}{style}>{body}"))
}

/// 放进白板的公式：颜色写在 SVG 里，宽高是 `font_px` 字号下的像素值。返回 SVG 和宽高。
/// 现排，任意线程可调；TeX 写错时返回出错说明。
pub fn math_svg_for_board(tex: &str, font_px: f32, color: &str) -> Result<(String, f32, f32), String> {
    let svg = render_math_svg(tex.trim(), true)?;
    let broken = || "formula has no size".to_string();
    let body = &svg.svg[svg.svg.find('>').ok_or_else(broken)? + 1..];
    let view = root_attr(&svg.svg, "viewBox").ok_or_else(broken)?;
    let (width, height) = (svg.width_em * MATH_SCALE * font_px, svg.height_em * MATH_SCALE * font_px);
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view}\" width=\"{width:.3}\" height=\"{height:.3}\">{}",
        body.replace("currentColor", color)
    );
    Ok((svg, width, height))
}

/// 导出 Word 用的 MathML（Presentation MathML，供编译成原生 OMML）。TeX 写错，或 mathra 没有对应 MathML
/// 写法（`\boxed`、`\cancel` 等给出 `<semantics>` 源码注解）时返回 None，交给内置 LaTeX → MathML 回退。
pub fn math_mathml_for_export(tex: &str, display: bool) -> Option<String> {
    convert(tex.trim(), display)
        .ok()
        .map(|out| out.mathml)
        .filter(|mml| !mml.contains("<semantics"))
}
