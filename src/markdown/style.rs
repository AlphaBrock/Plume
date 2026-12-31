//! 基于 `gpui-kit` 的 Markdown WYSIWYG 样式配置、GitHub Alert 解析与行内原子渲染插件：
//! - 紧凑舒适的行高与段落/表格/代码块样式（`wysiwyg_base_text_view_style`）
//! - GFM 提示块（`[!NOTE]` / `[!TIP]` / `[!IMPORTANT]` / `[!WARNING]` / `[!CAUTION]`）解析与配色
//! - 行内原子渲染（行内公式、上标、下标、脚注编号），通过 `OnceLock` 单例复用

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui_kit::component::shimmer::ShimmerText;
use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin,
};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, Size, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, FontFeatures, FontWeight, HighlightStyle, Hsla, ImageSource, InteractiveElement,
    IntoElement, ParentElement, Pixels, SharedUri, StyleRefinement, Styled, Window, div, img,
    linear, px, relative, rems, rgb, rgba,
};
use markdown::mdast;

use crate::media::image_cache;
use crate::media::mermaid_engine::{self, MathStatus};
use crate::ui::i18n::Locale;
use crate::ui::theme;

/// 正文默认字号与行高（1.6×，中文段落读起来不挤）。
pub const BODY_FONT_SIZE: f32 = 15.5;
pub const BODY_LINE_HEIGHT: f32 = 1.6;
/// 行高可选范围：下限刚好放得下微软雅黑一行字的上下伸（约 1.27×），再小字就会叠到邻行
pub const BODY_LINE_HEIGHT_MIN: f32 = 1.3;
pub const BODY_LINE_HEIGHT_MAX: f32 = 2.2;
/// 行高按整像素排版，最小字号 11px 下每 0.1 也至少差一个像素，再细的档位看不出变化
pub const BODY_LINE_HEIGHT_STEP: f32 = 0.1;
/// 表格单元格内边距单一数据源（`wysiwyg_base_text_view_style` 渲染与 `wysiwyg::TableGrid` 命中测试共用）。
pub const TABLE_CELL_PAD_X: f32 = 12.0;
pub const TABLE_CELL_PAD_Y: f32 = 7.0;

/// 行内原子节点的名字：公式、上标、下标、脚注编号与图片加载/失败骨架占位（richtext 生成，这里渲染）
pub const INLINE_MATH_NODE: &str = "md-inline-math";
pub const SUP_NODE: &str = "md-sup";
pub const SUB_NODE: &str = "md-sub";
pub const FOOTNOTE_REF_NODE: &str = "md-footnote-ref";
pub const IMAGE_LOADING_NODE: &str = "md-img-loading";
pub const IMAGE_FAILED_NODE: &str = "md-img-failed";

/// 正文一行的高度（px），`ratio` 为字号的倍数。
/// 只管正文、列表、引用和表格：标题用自己更紧的行高，代码块固定 1.5 倍，都不跟着变。
pub fn body_line_height(font_size: f32, ratio: f32) -> f32 {
    (font_size * ratio).round()
}

/// 把存下的行高归到可选档位上；不是正常数字时用默认值
pub fn clamp_body_line_height(stored: f64) -> f32 {
    if !stored.is_finite() {
        return BODY_LINE_HEIGHT;
    }
    let ratio = stored.clamp(f64::from(BODY_LINE_HEIGHT_MIN), f64::from(BODY_LINE_HEIGHT_MAX));
    ((ratio * 10.0).round() / 10.0) as f32
}

/// 正文默认字重、可选范围和每次调整的量。微软雅黑最细的字面是 290、最粗的是 700：
/// 再细画出来都一样，再粗笔画之间会糊在一起，所以是 300 到 700
pub const BODY_FONT_WEIGHT: u16 = 400;
pub const BODY_FONT_WEIGHT_MIN: u16 = 300;
pub const BODY_FONT_WEIGHT_MAX: u16 = 700;
pub const BODY_FONT_WEIGHT_STEP: u16 = 100;

/// 告诉文字渲染层正文字重的伪字体特性，见 `vendor/gpui_platform_windows` 的 `synthetic_weight`：
/// 微软雅黑只有 290、400、700 三种字面，中间的字重由它沿字形轮廓把笔画加粗补出来，加粗文字也随之更粗。
const BODY_WEIGHT_FEATURE: &str = "PLWT";

/// 把存下的字重归到可选的一档上
pub fn clamp_body_font_weight(stored: u16) -> u16 {
    let step = BODY_FONT_WEIGHT_STEP;
    (stored.clamp(BODY_FONT_WEIGHT_MIN, BODY_FONT_WEIGHT_MAX) + step / 2) / step * step
}

/// 正文用的字重和随它一起设的字体特性。两者要设在同一处，里面的加粗文字才知道该比正文粗多少。
#[derive(Clone, PartialEq)]
pub struct BodyWeight {
    pub weight: FontWeight,
    pub features: FontFeatures,
}

impl BodyWeight {
    pub fn new(stored: u16) -> Self {
        let weight = clamp_body_font_weight(stored);
        // 细和常规有现成的字面，不用补；默认的常规和不设一样
        if weight <= BODY_FONT_WEIGHT {
            return Self { weight: FontWeight(f32::from(weight)), features: FontFeatures::default() };
        }
        Self {
            // 多出的半个单位表示这是正文自己：正文设到 700 时，里面加粗文字要的也是 700
            weight: FontWeight(f32::from(weight) + 0.5),
            features: FontFeatures(Arc::new(vec![(BODY_WEIGHT_FEATURE.to_string(), u32::from(weight))])),
        }
    }

    pub fn is_default(&self) -> bool {
        self.weight == FontWeight::NORMAL
    }

    pub fn apply<E: Styled>(&self, element: E) -> E {
        element.font_weight(self.weight).font_features(self.features.clone())
    }
}

impl Default for BodyWeight {
    fn default() -> Self {
        Self::new(BODY_FONT_WEIGHT)
    }
}

pub fn heading_font_size_scaled(level: u8, body_size: f32) -> Pixels {
    let scale = (body_size / BODY_FONT_SIZE).clamp(0.45, 2.60);
    let base = match level {
        1 => 27.0,
        2 => 21.5,
        3 => 18.0,
        4 => 16.0,
        5 => 15.0,
        _ => 14.0,
    };
    px(base * scale)
}

/// 为 `editor_host::RenderContext` 构建与外层卡片无缝融合的 `gpui_base::TextViewStyle`：
/// - `paragraph_gap = 0rem`：消除 `gpui-base` 默认 12px 隐藏段距与外层容器叠加导致的过宽行距
/// - 去掉表格 `Overflow::Scroll`（避免多个表格碰撞同一 `ScrollHandle` ID 导致表格内图片裁切丢失）
/// - 去掉代码块内部多余边框与背景，保留顶部 38px 给外层透明融合卡片头
#[allow(clippy::field_reassign_with_default)] // 嵌套很深的 refinement，逐字段赋值更好读
pub fn wysiwyg_base_text_view_style(
    base: gpui_kit::base::text::TextViewStyle,
    font_size: f32,
    dark: bool,
) -> gpui_kit::base::text::TextViewStyle {
    let mut code_block = StyleRefinement::default();
    code_block.background = Some(gpui_kit::transparent_black().into());
    code_block.border_widths.top = Some(px(0.).into());
    code_block.border_widths.right = Some(px(0.).into());
    code_block.border_widths.bottom = Some(px(0.).into());
    code_block.border_widths.left = Some(px(0.).into());
    // 顶部已有外层统一标题栏（语言与操作按钮不再叠在第一行代码上），正文上下留白紧凑均衡并随字号等比缩放
    let code_scale = (font_size / BODY_FONT_SIZE).clamp(0.5, 2.4);
    code_block.padding.top = Some(px((12.0 * code_scale).round()).into());
    code_block.padding.bottom = Some(px((12.0 * code_scale).round()).into());
    // 左边留出行号区：三位数行号 + 和代码之间的空（行号画在 code_line_numbers_overlay）
    code_block.padding.left = Some(px((font_size * 0.875 * 0.9 * 0.6 * 3.0 + 12.0 * code_scale + 12.0 * code_scale).round()).into());
    code_block.padding.right = Some(px((16.0 * code_scale).round()).into());
    code_block.text.line_height = Some(relative(1.5));
    code_block.text.font_fallbacks = Some(crate::ui::theme::mono_fallbacks());
    code_block.text.font_family = Some(crate::ui::theme::MONO_FONT.into());
    // 未着色的标识符用语法色板的正文色，与暖色代码底配套
    code_block.text.color = Some(Hsla::from(rgb(crate::markdown::highlight::palette(dark).text)));
    // 代码块不跟正文字重走
    code_block.text.font_features = Some(FontFeatures::default());
    // 浅底上 Regular 偏细发虚，用 Medium；深底上浅色字本来就显粗，Regular 正好
    code_block.text.font_weight = Some(if dark { FontWeight::NORMAL } else { FontWeight::MEDIUM });
    code_block.corner_radii.top_left = Some(px(0.).into());
    code_block.corner_radii.top_right = Some(px(0.).into());
    code_block.corner_radii.bottom_left = Some(px(0.).into());
    code_block.corner_radii.bottom_right = Some(px(0.).into());

    let mut table_cell = base.table_cell().clone();
    table_cell.padding.left = Some(px(TABLE_CELL_PAD_X).into());
    table_cell.padding.right = Some(px(TABLE_CELL_PAD_X).into());
    table_cell.padding.top = Some(px(TABLE_CELL_PAD_Y).into());
    table_cell.padding.bottom = Some(px(TABLE_CELL_PAD_Y).into());

    base.with_paragraph_gap(rems(0.0))
        .with_code_background(gpui_kit::transparent_black())
        .with_code_block(code_block)
        .with_table_head(table_head_style(dark))
        .with_table_cell(table_cell)
        .with_heading(move |level| {
            let mut s = StyleRefinement::default();
            s.text.font_size = Some(heading_font_size_scaled(level, font_size).into());
            s.text.font_weight = Some(FontWeight::BOLD);
            s
        })
        .with_inline_code(inline_code_style(dark))
        .with_blockquote_style(blockquote_style(dark))
        .with_dark(dark)
}

/// 引用竖线加粗加深一档：默认 2px 边框色太淡，和正文分不开
fn blockquote_style(dark: bool) -> StyleRefinement {
    let mut s = StyleRefinement::default();
    s.border_widths.left = Some(px(3.).into());
    s.border_color = Some(crate::ui::theme::quote_bar(dark));
    s
}

/// 行内代码不用彩色字，等宽字体加一层浅底就够分辨。
fn inline_code_style(dark: bool) -> HighlightStyle {
    HighlightStyle {
        color: None,
        background_color: Some(if dark {
            rgba(0xffffff1a).into()
        } else {
            rgb(0xeff1f3).into()
        }),
        ..Default::default()
    }
}

/// 表头用正文色加粗；默认的表头字色在深色纸面上几乎看不见。
fn table_head_style(dark: bool) -> StyleRefinement {
    let mut head = StyleRefinement::default();
    head.text.color = Some(Hsla::from(if dark { rgb(0xe8e9ec) } else { rgb(0x1f2328) }));
    head.text.font_weight = Some(FontWeight::SEMIBOLD);
    head
}

// ============================================================================
// 1. GFM Alert 提示块类型与解析（[!NOTE] / [!TIP] / [!IMPORTANT] / [!WARNING] / [!CAUTION]）
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl AlertKind {
    pub const ALL: [Self; 5] = [
        Self::Note,
        Self::Tip,
        Self::Important,
        Self::Warning,
        Self::Caution,
    ];

    pub fn parse_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_uppercase().as_str() {
            "[!NOTE]" => Some(Self::Note),
            "[!TIP]" => Some(Self::Tip),
            "[!IMPORTANT]" => Some(Self::Important),
            "[!WARNING]" => Some(Self::Warning),
            "[!CAUTION]" => Some(Self::Caution),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "NOTE",
            Self::Tip => "TIP",
            Self::Important => "IMPORTANT",
            Self::Warning => "WARNING",
            Self::Caution => "CAUTION",
        }
    }

    pub fn localized_label(self, locale: crate::ui::i18n::Locale) -> &'static str {
        match self {
            Self::Note => locale.text("alert_note"),
            Self::Tip => locale.text("alert_tip"),
            Self::Important => locale.text("alert_important"),
            Self::Warning => locale.text("alert_warning"),
            Self::Caution => locale.text("alert_caution"),
        }
    }

    pub fn icon_path(self) -> &'static str {
        match self {
            Self::Note => "icons/info.svg",
            Self::Tip => "icons/lightbulb.svg",
            Self::Important => "icons/message-square-warning.svg",
            Self::Warning => "icons/triangle-alert.svg",
            Self::Caution => "icons/octagon-alert.svg",
        }
    }

    pub fn colors(self, dark: bool) -> (Hsla, Hsla) {
        match (self, dark) {
            (Self::Note, false) => (rgb(0x2563eb).into(), rgb(0xeff6ff).into()),
            (Self::Note, true) => (rgb(0x60a5fa).into(), rgba(0x2563eb22).into()),
            (Self::Tip, false) => (rgb(0x16a34a).into(), rgb(0xf0fdf4).into()),
            (Self::Tip, true) => (rgb(0x4ade80).into(), rgba(0x16a34a22).into()),
            (Self::Important, false) => (rgb(0x7c3aed).into(), rgb(0xf5f3ff).into()),
            (Self::Important, true) => (rgb(0xa78bfa).into(), rgba(0x7c3aed24).into()),
            (Self::Warning, false) => (rgb(0xd97706).into(), rgb(0xfffbeb).into()),
            (Self::Warning, true) => (rgb(0xfbbf24).into(), rgba(0xd9770624).into()),
            (Self::Caution, false) => (rgb(0xdc2626).into(), rgb(0xfef2f2).into()),
            (Self::Caution, true) => (rgb(0xf87171).into(), rgba(0xdc262624).into()),
        }
    }
}

/// 从引用块的原始 Markdown 源码提取 `[!KIND]` 标记、可选自定义 Emoji、标题与正文。
/// 标准 GFM `> [!TIP]\n> 正文` 返回 `emoji = None`；带自定义表情 `> [!TIP] 🔥\n> 正文` 返回 `emoji = Some("🔥")`。
pub fn parse_alert_blockquote_source_with_emoji(
    raw: &str,
) -> Option<(AlertKind, Option<String>, String, String)> {
    let mut lines: Vec<&str> = raw
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let stripped = trimmed.strip_prefix('>').unwrap_or(trimmed);
            stripped.strip_prefix(' ').unwrap_or(stripped)
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let first = lines[0].trim();
    let (tag, inline_rest) = match first.split_once(char::is_whitespace) {
        Some((t, r)) => (t, r.trim()),
        None => (first, ""),
    };
    let kind = AlertKind::parse_tag(tag)?;
    let title = kind.label().to_string();
    lines.remove(0);

    let (emoji, body_first) = if !inline_rest.is_empty() && crate::markdown::emoji::is_single_emoji(inline_rest) {
        (Some(inline_rest.to_string()), "")
    } else {
        (None, inline_rest)
    };

    let mut body = String::new();
    if !body_first.is_empty() {
        body.push_str(body_first);
        if !lines.is_empty() {
            body.push('\n');
        }
    }
    body.push_str(&lines.join("\n"));
    Some((kind, emoji, title, body.trim().to_string()))
}

/// 从引用块的原始 Markdown 源码提取 `[!KIND]` 标记与正文。
pub fn parse_alert_blockquote_source(raw: &str) -> Option<(AlertKind, String, String)> {
    let (kind, _, title, body) = parse_alert_blockquote_source_with_emoji(raw)?;
    Some((kind, title, body))
}

// ============================================================================
// 2. 行内原子渲染插件（上标、下标、脚注编号、行内公式、图片加载/失败骨架占位）
// ============================================================================

/// 脚注引用胶囊的强类型参数（供行内原子渲染稳定 ID 与悬停交互）。
#[derive(Clone, Debug)]
pub struct FootnoteRefSpec {
    pub shown: String,
    pub id_seed: u64,
}

/// 图片加载中/失败占位符的强类型参数（供 Markdown 行内原子与 HTML 块图片复用同一套 shadcn/ui 视觉）。
#[derive(Clone, Debug)]
pub struct ImagePlaceholderSpec {
    pub width: f32,
    pub height: f32,
    pub compact: bool,
    pub id_seed: u64,
    pub alt: String,
}

/// 统一的 shadcn/ui 风格图片占位组件（复用 `gpui-kit` 原生 `Skeleton`、`Spinner` 与 `ShimmerText`）：
/// - 加载态：柔和呼吸脉冲骨架面 + 居中匀速旋转加载环 + 可选微光文字（行内小图自动收束为紧凑骨架条）
/// - 失败态：克制中性静音卡片 + `image-off` 矢量图标 + 柔和说明（不刺眼、高 DPI 下绝对锐利）
pub fn render_image_placeholder(
    loading: bool,
    spec: &ImagePlaceholderSpec,
    cx: &App,
) -> AnyElement {
    let pal = theme::palette(cx);
    let locale = cx
        .try_global::<crate::Shell>()
        .map_or(Locale::English, |s| s.locale);
    let w = spec.width.max(24.0);
    let h = spec.height.max(20.0);
    let compact = spec.compact || h < 56.0 || w < 104.0;
    let label = if !spec.alt.trim().is_empty() {
        spec.alt.trim().to_string()
    } else if loading {
        locale.text("html_image_loading").to_string()
    } else {
        locale.text("image_load_failed").to_string()
    };

    if loading {
        let radius = if compact { px(6.) } else { px(10.) };
        let spinner_px = if compact {
            12.0
        } else if h >= 110.0 {
            18.0
        } else {
            15.0
        };
        let spinner = Spinner::new()
            .icon(Icon::default().path("icons/loader-circle.svg"))
            .with_size(Size::Size(px(spinner_px)))
            .color(pal.text_dimmed)
            .ease(linear);

        let overlay: AnyElement = if compact {
            h_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .px(px(6.))
                .child(spinner)
                .into_any_element()
        } else {
            let show_label = h >= 100.0 && w >= 148.0;
            let mut col = v_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .px(px(16.))
                .child(spinner);
            if show_label {
                col = col.child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(pal.text_dimmed)
                        .child(
                            ShimmerText::new(label)
                                .id(("img-skel-shimmer", spec.id_seed))
                                .duration(Duration::from_millis(1800)),
                        ),
                );
            }
            col.into_any_element()
        };

        return div()
            .id(("img-skel-box", spec.id_seed))
            .relative()
            .flex_none()
            .w(px(w))
            .h(px(h))
            .rounded(radius)
            .overflow_hidden()
            .border_1()
            .border_color(pal.subtle_border)
            .child(Skeleton::new().size_full().rounded(radius))
            .child(overlay)
            .into_any_element();
    }

    if compact {
        return h_flex()
            .flex_none()
            .max_w(px(w.max(128.0)))
            .h(px(h.max(24.0)))
            .px(px(8.))
            .gap(px(5.))
            .items_center()
            .rounded(px(6.))
            .bg(pal.muted_surface)
            .border_1()
            .border_color(pal.subtle_border)
            .text_size(px(11.5))
            .text_color(pal.text_muted)
            .overflow_hidden()
            .child(
                Icon::default()
                    .path("icons/image-off.svg")
                    .size(px(12.5))
                    .flex_shrink_0()
                    .text_color(pal.text_dimmed),
            )
            .child(div().min_w_0().truncate().child(label))
            .into_any_element();
    }

    let icon_el: AnyElement = if h >= 96.0 {
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(34.))
            .rounded(px(8.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.subtle_border)
            .child(
                Icon::default()
                    .path("icons/image-off.svg")
                    .size(px(16.))
                    .text_color(pal.text_dimmed),
            )
            .into_any_element()
    } else {
        Icon::default()
            .path("icons/image-off.svg")
            .size(px(15.))
            .flex_shrink_0()
            .text_color(pal.text_dimmed)
            .into_any_element()
    };

    v_flex()
        .flex_none()
        .w(px(w))
        .h(px(h))
        .px(px(16.))
        .gap(px(8.))
        .items_center()
        .justify_center()
        .rounded(px(10.))
        .bg(pal.muted_surface)
        .border_1()
        .border_color(pal.subtle_border)
        .overflow_hidden()
        .child(icon_el)
        .child(
            div()
                .max_w_full()
                .truncate()
                .text_size(px(12.))
                .text_color(pal.text_muted)
                .child(label),
        )
        .into_any_element()
}

/// 基线压在盒子底边的行内元素（内容贴顶、底边落在正文基线上，用于上标、脚注胶囊等）。
///
/// GPUI 布局会把盒子高度取整到物理像素（如 125% 缩放下 18.72px → 18.55px），而 gpui-base 要求
/// 基线不超过量得的高度，否则整个元素被丢弃、退回成纯文字——脚注胶囊就这样变成了普通的「1」。
/// 所以盒子比基线多留 1px：取整误差最多半个物理像素，基线永远落在盒子里，多出的 1px 只是基线下方的空白。
fn bottom_baseline(content: impl IntoElement, baseline: Pixels) -> InlineElement {
    let el = div().h(baseline + px(1.)).child(content);
    InlineElement::new(el).with_baseline(baseline)
}

struct InlineAtomPlugin {
    name: &'static str,
}

impl MarkdownPlugin for InlineAtomPlugin {
    fn name(&self) -> &str {
        self.name
    }

    fn parse(&self, node: &mdast::Node, cx: &MarkdownParseContext<'_>) -> Option<MarkdownNode> {
        match (self.name, node) {
            (INLINE_MATH_NODE, mdast::Node::InlineMath(math)) => Some(
                MarkdownNode::new(INLINE_MATH_NODE, math.value.clone())
                    .text(math.value.clone())
                    .markdown(cx.node_source(node).unwrap_or(math.value.as_str())),
            ),
            _ => None,
        }
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let size = context.font_size();
        let text = node.as_text().to_string();
        let small = size * 0.72;
        let theme = cx.theme();
        match self.name {
            FOOTNOTE_REF_NODE => {
                // 脚注引用胶囊上标：淡主题底色 + 细描边 + 轻微上抬；悬停时显示手型指针并提亮描边，右侧恢复输入光标
                let spec = node.data::<FootnoteRefSpec>();
                let shown = spec.map_or(text.as_str(), |s| s.shown.as_str()).to_string();
                let id_seed = spec.map_or(0, |s| s.id_seed);
                let pill_font = (size * 0.68).max(px(10.5));
                let pill_h = pill_font + px(4.);
                let lift = size * 0.24;
                let hover_bg = theme.link.opacity(0.22);
                let hover_border = theme.link.opacity(0.62);
                let pill = div()
                    .id(("fn-ref-pill", id_seed))
                    .h(pill_h)
                    .px(px(5.))
                    .ml(px(2.))
                    .mr(px(1.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .bg(theme.link.opacity(0.13))
                    .border_1()
                    .border_color(theme.link.opacity(0.36))
                    .text_size(pill_font)
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(pill_font)
                    .text_color(theme.link)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                    .child(shown);
                Some(bottom_baseline(pill, pill_h + lift))
            }
            SUP_NODE => {
                // 盒子比小字高出一截、字贴顶，基线落在盒子底部：小字就被抬高
                let lift = size * 0.34;
                let el = div()
                    .text_size(small)
                    .line_height(small)
                    .text_color(context.text_style().color)
                    .child(text);
                Some(bottom_baseline(el, small + lift))
            }
            SUB_NODE => {
                let el = div()
                    .text_size(small)
                    .line_height(small)
                    .text_color(context.text_style().color)
                    .child(text);
                Some(InlineElement::new(el).with_baseline(small * 0.55))
            }
            IMAGE_LOADING_NODE | IMAGE_FAILED_NODE => {
                let loading = self.name == IMAGE_LOADING_NODE;
                let fallback_spec = ImagePlaceholderSpec {
                    width: 280.0,
                    height: 156.0,
                    compact: false,
                    id_seed: 0,
                    alt: text,
                };
                let spec = node.data::<ImagePlaceholderSpec>().unwrap_or(&fallback_spec);
                let el = render_image_placeholder(loading, spec, cx);
                if spec.compact {
                    Some(InlineElement::new(el))
                } else {
                    Some(bottom_baseline(el, px(spec.height.max(20.0))))
                }
            }
            _ => {
                // 行内公式：mathra 排好的图，基线和正文对齐；还没出图或写错时显示源码
                let color = context.text_style().color;
                let status = mermaid_engine::render_math(
                    &text,
                    false,
                    f32::from(size),
                    color,
                    window.scale_factor(),
                    cx,
                );
                if let MathStatus::Ready(math) = status {
                    let image = img(ImageSource::Render(math.cached.render_image.clone()))
                        .w(px(math.width))
                        .h(px(math.height));
                    // 和 `bottom_baseline` 一样多留一点：没有下伸部分的公式（如 `E=mc^2`）基线就在底边，
                    // 高度取整后会落到盒子外面，在有些字号下整个公式被丢弃、显示成源码
                    let el = div().h(px(math.height.max(math.baseline + 1.0))).child(image);
                    return Some(InlineElement::new(el).with_baseline(px(math.baseline)));
                }
                let theme = cx.theme();
                let el = div()
                    .px(px(3.))
                    .rounded(px(3.))
                    .bg(theme.muted)
                    .font(crate::ui::theme::mono_font())
                    .text_size(size * 0.9)
                    .child(text);
                Some(InlineElement::new(el))
            }
        }
    }
}

// ============================================================================
// 3. 图片加载解析器 & 单例 MarkdownExtensions
// ============================================================================

pub fn resolve_image_source(
    uri: &SharedUri,
    base_dir: Option<&Path>,
    dark: bool,
    is_zh: bool,
) -> ImageSource {
    image_cache::resolve_image_source(uri, base_dir, dark, is_zh)
}

/// 全局单例 `MarkdownExtensions`（仅注册 6 个无状态行内原子插件，无需按标签/路径反复重建）。
pub fn markdown_extensions() -> Arc<MarkdownExtensions> {
    static EXT: OnceLock<Arc<MarkdownExtensions>> = OnceLock::new();
    EXT.get_or_init(|| {
        Arc::new(
            MarkdownExtensions::default()
                .plugin(InlineAtomPlugin { name: SUP_NODE })
                .plugin(InlineAtomPlugin { name: SUB_NODE })
                .plugin(InlineAtomPlugin { name: FOOTNOTE_REF_NODE })
                .plugin(InlineAtomPlugin { name: INLINE_MATH_NODE })
                .plugin(InlineAtomPlugin { name: IMAGE_LOADING_NODE })
                .plugin(InlineAtomPlugin { name: IMAGE_FAILED_NODE }),
        )
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_line_height_snaps_to_steps_and_keeps_the_default_look() {
        assert_eq!(body_line_height(BODY_FONT_SIZE, clamp_body_line_height(1.6)), 25.0);
        assert_eq!(clamp_body_line_height(0.0), BODY_LINE_HEIGHT_MIN);
        assert_eq!(clamp_body_line_height(5.0), BODY_LINE_HEIGHT_MAX);
        assert_eq!(clamp_body_line_height(f64::NAN), BODY_LINE_HEIGHT);
        assert_eq!(clamp_body_line_height(1.849), 1.8);
        // 从最小按到最大：每按一次都前进一档，每一档在最小字号下也比前一档高
        let (mut ratio, mut steps) = (BODY_LINE_HEIGHT_MIN, 0);
        while ratio < BODY_LINE_HEIGHT_MAX {
            let next = clamp_body_line_height(f64::from(ratio + BODY_LINE_HEIGHT_STEP));
            assert!(body_line_height(11.0, next) > body_line_height(11.0, ratio), "{ratio} -> {next}");
            (ratio, steps) = (next, steps + 1);
        }
        assert_eq!(steps, 9);
    }

    #[test]
    fn body_weight_snaps_to_steps_and_only_marks_what_must_be_made_up() {
        for (stored, weight) in [(0, 300), (349, 300), (350, 400), (480, 500), (700, 700), (u16::MAX, 700)] {
            assert_eq!(clamp_body_font_weight(stored), weight, "{stored}");
        }
        assert!(BodyWeight::default().is_default());
        assert_eq!(BodyWeight::new(300).weight, FontWeight::LIGHT);
        for stored in [300, 400] {
            assert!(BodyWeight::new(stored).features.tag_value_list().is_empty());
        }
        let bold = BodyWeight::new(700);
        assert_ne!(bold.weight, FontWeight::BOLD);
        assert_eq!(bold.features.tag_value_list(), [(BODY_WEIGHT_FEATURE.to_string(), 700)]);
    }

    #[test]
    fn alert_blockquote_parser_detects_all_github_types() {
        let sample = "> [!TIP]\n> Use **Ctrl+/** to switch modes.\n> Second line.";
        let (kind, title, body) = parse_alert_blockquote_source(sample).unwrap();
        assert_eq!(kind, AlertKind::Tip);
        assert_eq!(title, "TIP");
        assert!(body.contains("**Ctrl+/**"));
        assert!(body.contains("Second line."));

        assert!(parse_alert_blockquote_source("> Regular quote").is_none());
        assert_eq!(AlertKind::parse_tag("[!warning]"), Some(AlertKind::Warning));
        assert_eq!(AlertKind::parse_tag("[!caution]"), Some(AlertKind::Caution));
    }

    #[test]
    fn mermaid_renderer_produces_valid_image() {
        let src = "flowchart LR\n  A[Start] --> B[End]";
        let diagram = mermaid_engine::render_mermaid_sync(src, false, 2.0)
            .expect("mermaid renders");
        assert!(diagram.width > 10.0);
        assert!(diagram.height > 10.0);
    }
}
