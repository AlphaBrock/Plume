//! 全仓统一动效系统。菜单、浮层、页面切换、滚动和所有退场都不回弹（ζ=1.0）；
//! 有轻微回弹的（ζ≈0.53~0.72）：滑块和开关、勾选、拖动的块、图片放大、白板打开、放映翻页、更多菜单子面板的上下移动。
//! 面板开合、新行展开、列表和宫格切换介于两者之间（ζ=0.86~0.92），几乎看不出回弹。
//! 都遵守 `reduce_motion`；除一次性的入场外，中途打断会从当前位置和速度接着走。
//!
//! 手感和几处算法参考了 `liquid-glass`（按克隆时间推断是提交 `7780238`）；数值以这里为准，和它不全一样。
//!
//! - `Spring`：有状态的解析弹簧（侧栏宽度、格式栏高度、平滑滚动、白板与看图层、放映翻页）
//! - `FrameSpring`：按帧推进、可以有多个分量的弹簧（块拖拽的位移、浮起和褪色）
//! - `BaseSpring` / `spring_px`：桥接 `gpui_kit::base::motion::spring`，按 `ElementId` 跨帧保留位置与速度，
//!   用于全站 Traveling Lens 滑动指示器与二级子菜单形态平滑过渡
//! - `OverlayPresence` / `overlay_presence`：浮层的进场和退场（两段各用一条不回弹的弹簧，随时可以反过来）
//! - `PopoverDirection` / `ViewDirection`：方向同源入场（上/下/左/右），告别全站统一往下掉
//! - `reveal_vertical`：基于 `MotionReveal` + 弹簧的平滑折叠/展开容器
//! - `stagger_enter`：列表项错峰入场
//! - `fade_in`：只淡入、不移动的小元素
//! - `shake_offset_px`：表单校验失败时水平轻颤 220ms、最大 ±5px
//!   （想法来自 `liquid-glass` 的 `INPUT_SHAKE`，它是 200ms、±2px）
//! - `rubber_band`：越界拖拽橡皮筋阻尼（移植自 `liquid-glass` `rubberBand`）

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::base::motion::{
    self as base_motion, Easing, Keyframe, Keyframes, MotionReveal, Spring as BaseSpring, Timing,
    TransitionId,
};
use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, ParentElement, Pixels, Point, Styled, Window, div, point, px,
};

/// 弹簧手感：`response` 为无阻尼时走一个来回的时长（秒，越小越快），
/// `damping` 为阻尼比（1 = 不回弹，0.53~0.72 有轻微回弹）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringParams {
    pub response: f32,
    pub damping: f32,
}

impl SpringParams {
    pub const fn new(response: f32, damping: f32) -> Self {
        Self { response, damping }
    }

    fn omega(self) -> f32 {
        std::f32::consts::TAU / self.response.max(0.01)
    }

    fn zeta(self) -> f32 {
        self.damping.clamp(0.05, 1.0)
    }

    /// 相对目标的偏移 `x0`、速度 `v0`，过 `t` 秒后变成多少。按公式直接算，不受刷新率影响
    pub fn advance(self, x0: f32, v0: f32, t: f32) -> (f32, f32) {
        let w = self.omega();
        let z = self.zeta();
        if z >= 0.999 {
            let b = v0 + w * x0;
            let e = (-w * t).exp();
            ((x0 + b * t) * e, (v0 - w * t * b) * e)
        } else {
            let wd = w * (1.0 - z * z).sqrt();
            let e = (-z * w * t).exp();
            let (sin, cos) = (wd * t).sin_cos();
            let x = e * (x0 * cos + (v0 + z * w * x0) / wd * sin);
            let v = e * (v0 * cos - (z * w * v0 + w * w * x0) / wd * sin);
            (x, v)
        }
    }
}

/// 进场（看图弹开与还原、白板弹起、幻灯片）：柔润轻弹性（~3.8% 微弹，舒展不生硬）
pub const SPRING_ENTER: SpringParams = SpringParams::new(0.28, 0.72);
/// 退场：快、临界阻尼不回弹，干脆让开
pub const SPRING_LEAVE: SpringParams = SpringParams::new(0.16, 1.0);
/// 大幅变形：舒展且带极微弹性
pub const SPRING_MORPH: SpringParams = SpringParams::new(0.34, 0.86);
/// 全屏窗口级变形（看图全屏 ↔ 编辑区）：舒缓流畅的桌面级全屏过渡（约 460~540ms，不突兀、绝不越界）
pub const SPRING_FULLSCREEN: SpringParams = SpringParams::new(0.46, 0.92);
/// 浮层、命令面板、查找栏、行内工具条、抽屉卡片：临界阻尼丝滑落位（零反向弹回，绝不显生硬或卡顿）
pub const SPRING_POPOVER: SpringParams = SpringParams::new(0.22, 1.0);
/// 锚定下拉菜单（高亮块类型、代码语言选择、更多菜单、右键/斜杠/块/Emoji 菜单）：清脆临界阻尼零回弹
pub const SPRING_MENU: SpringParams = SpringParams::new(0.19, 1.0);
/// 页面与标签视图切换：临界阻尼零回弹（避免整页文字终点回弹造成抖动感）
pub const SPRING_VIEW: SpringParams = SpringParams::new(0.24, 1.0);
/// 编辑器回车/删除行双向流式展开与收拢：干脆顺滑跟手（~180ms 零过冲落位，连续回车或退格如流体且绝不晃眼）
pub const SPRING_LINE_ENTER: SpringParams = SpringParams::new(0.18, 0.92);
/// 编辑区光标亚像素滑行：极快临界阻尼零过冲（~75ms 丝滑贴合打字与方向键）
pub const SPRING_CARET: SpringParams = SpringParams::new(0.085, 1.0);
/// 光标柔和呼吸淡入淡出（临界阻尼 ~190ms）
pub const SPRING_BLINK: SpringParams = SpringParams::new(0.20, 1.0);
/// 打字机模式跟随滚动：较快临界阻尼，连续上下键或换行时丝滑跟随不晕眩
pub const SPRING_TYPEWRITER: SpringParams = SpringParams::new(0.22, 1.0);
/// 段落聚焦模式透明度聚光灯过渡
pub const SPRING_FOCUS_DIM: SpringParams = SpringParams::new(0.18, 1.0);
/// 正文页宽切换时的纯 GPU 亚像素柔和过渡弹簧（临界阻尼 ~360ms 零回弹、零重排抖动，对齐全局 `SPRING_VIEW` / `SPRING_PANEL` 节奏）
pub const SPRING_PAGE_WIDTH: SpringParams = SpringParams::new(0.30, 1.0);
/// 复选框勾选等超微元素灵动弹出（~200ms 轻弹）
pub const SPRING_MICRO_POP: SpringParams = SpringParams::new(0.22, 0.62);
/// 拖动、交换和缩进时块的滑移：停下前带轻微回弹
pub const SPRING_DRAG: SpringParams = SpringParams::new(0.3066, 0.671);
/// 块被拖起来时浮成卡片：快，带一点弹，像被轻轻提起来
pub const SPRING_LIFT: SpringParams = SpringParams::new(0.2755, 0.526);
/// 拖动时落点空位的渐显和渐隐
pub const SPRING_SLOT_FADE: SpringParams = SpringParams::new(0.2755, 1.0);
/// 块落下后的灰色慢慢褪掉（约一秒）
pub const SPRING_GLOW: SpringParams = SpringParams::new(1.34, 1.0);
/// 侧栏、抽屉、格式栏这类会推动正文的面板：高阻尼顺滑推开，不晃正文
pub const SPRING_PANEL: SpringParams = SpringParams::new(0.28, 0.92);
/// 平滑滚动：临界阻尼绝不回弹，避免阅读晕眩
pub const SPRING_SCROLL: SpringParams = SpringParams::new(0.34, 1.0);
/// 像素单位的弹簧差不到这么多就算停稳
pub const PIXEL_REST: f32 = 0.3;

/// 只淡入、不移动的小元素用的时长；也同步给 `Theme::motion.duration_fast`
pub const FADE_FAST: Duration = Duration::from_millis(120);

/// 位置与速度都在这么小以内就算停稳（单位跟着数值走：进度 0..1 时约等于千分之一）
const SPRING_REST: f32 = 0.0015;

// ---- gpui-kit base::motion 语义弹簧（同步注入 Theme::motion 并供全站复用） ----

/// 控件微交互（Switch / Checkbox / 按钮反馈）：同步注入 `Theme::motion.spring_control`
pub const CONTROL_SPRING: BaseSpring =
    BaseSpring::new(Duration::from_millis(200)).with_damping(0.64);
/// 常规移动（TabBar 分段滑块）：同步注入 `Theme::motion.spring_move`
pub const MOVE_SPRING: BaseSpring = BaseSpring::new(Duration::from_millis(250))
    .with_damping(0.64)
    .with_epsilon(0.1);
/// Traveling Lens 滑动胶囊/指示条的手感（导航栏、标签栏、页宽卡片、大纲指示条、演示工具栏）
pub const LENS: SpringParams = SpringParams::new(0.25, 0.64);
/// `LENS` 的 `spring_px` 版本；标签栏的指示条在绘制阶段自己逐帧推进，直接用 `LENS`
pub const LENS_SPRING: BaseSpring = BaseSpring::new(Duration::from_millis((LENS.response * 1000.0) as u64))
    .with_damping(LENS.damping)
    .with_epsilon(0.15);
/// 二级子菜单纵向滑移变形（在更多菜单不同行间切换时平滑随行）
pub const SUBMENU_MORPH_SPRING: BaseSpring = BaseSpring::new(Duration::from_millis(235))
    .with_damping(0.66)
    .with_epsilon(0.2);
/// 折叠内容展开（如查找替换行）：近临界阻尼顺滑展开，不反向回弹
pub const REVEAL_OPEN_SPRING: BaseSpring = BaseSpring::new(Duration::from_millis(230))
    .with_damping(0.98)
    .with_epsilon(0.002);
/// 折叠内容收起：临界阻尼干脆合拢
pub const REVEAL_CLOSE_SPRING: BaseSpring = BaseSpring::new(Duration::from_millis(155))
    .with_damping(1.0)
    .with_epsilon(0.002);

/// 浮层入场/退场方向（按触发锚点同源展开）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PopoverDirection {
    /// 从上方锚点向下弹出（例如顶栏 `…`、查找栏、命令面板）
    Down(f32),
    /// 从下方锚点向上弹出（例如底部空间不足向上翻折的菜单）
    Up(f32),
    /// 从右侧锚点向左推出（例如顶栏 `…` 菜单左侧展开的二级子面板）
    Left(f32),
    /// 从左侧锚点向右推出（例如左侧块手柄菜单、右开二级子菜单）
    Right(f32),
}

impl PopoverDirection {
    /// 将归一化弹簧进度 `progress`（支持 >1 的轻过冲）转为亚像素偏移量。
    pub fn offset(self, progress: f32) -> Point<Pixels> {
        let rem = 1.0 - progress;
        match self {
            PopoverDirection::Down(d) => point(px(0.), px(-rem * d)),
            PopoverDirection::Up(d) => point(px(0.), px(rem * d)),
            PopoverDirection::Left(d) => point(px(rem * d), px(0.)),
            PopoverDirection::Right(d) => point(px(-rem * d), px(0.)),
        }
    }
}

/// 亚像素偏移包装元素：通过 `window.with_element_offset` 在 prepaint 阶段施加 GPU 偏移，
/// 不触发布局重排，不产生像素阶梯感，点击命中区自动随动。
struct MotionOffset {
    child: AnyElement,
    offset: Point<Pixels>,
}

impl Element for MotionOffset {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_offset(self.offset, |window| self.child.prepaint(window, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

/// 亚像素 GPU 偏移包装（零 Taffy 重排、点击命中自动随动；静息偏移近似 0 时直接零成本透传）。
pub fn offset(dx: f32, dy: f32, child: impl IntoElement) -> AnyElement {
    if dx.abs() < 0.01 && dy.abs() < 0.01 {
        return child.into_any_element();
    }
    MotionOffset {
        child: child.into_any_element(),
        offset: point(px(dx), px(dy)),
    }
    .into_any_element()
}

/// 页面与内容区切换方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewDirection {
    Up,
    Down,
    Left,
    Right,
}

/// 有状态浮层的进退场采样结果：
/// - `visible()` 为 `true` 时保留渲染（退场期间仍绘制、但业务层应放行鼠标事件不遮挡编辑区）
/// - `progress` 进场时从 0 平滑到 1，退场时从当前值收回 0；现在传入的弹簧都是 ζ=1.0，不会超过 1
#[derive(Clone, Copy, Debug)]
pub struct OverlayPresence {
    pub open: bool,
    pub progress: f32,
}

impl OverlayPresence {
    /// 是否需要挂载渲染（打开中，或正在退场尚未完全淡出）
    pub fn visible(self) -> bool {
        self.open || self.progress > 0.01
    }

    /// 面板不透明度：退场时略快于几何收起（参考 `liquid-glass` `closeFade`），避免拖泥带水
    pub fn opacity(self) -> f32 {
        if self.open {
            self.progress.clamp(0.0, 1.0)
        } else {
            ((self.progress - 0.12) / 0.88).clamp(0.0, 1.0)
        }
    }

    /// 背景遮罩不透明度（线性紧跟进度）
    pub fn scrim_opacity(self) -> f32 {
        self.progress.clamp(0.0, 1.0)
    }

    /// 按方向将当前弹簧进度施加到元素（透明度 + 亚像素 GPU 弹性位移，零 Taffy 重排）
    pub fn apply<E: IntoElement + Styled>(self, el: E, dir: PopoverDirection) -> AnyElement {
        let off = dir.offset(self.progress);
        offset(
            f32::from(off.x),
            f32::from(off.y),
            el.opacity(self.opacity()),
        )
    }
}

/// 弹簧从静止启动时的首帧防吃帧状态：
/// 事件处理回调启动动画后，首帧往往承担全列换行/图标光栅化/DOM 首次挂载等一次性开销；
/// 通过两步状态机在第二帧到来时检测首帧是否超时（>16.7ms），若超时则将起算时刻回拨至
/// `now - 8.3ms`，防止首帧耗时直接吞掉前 30%~50% 的动效行程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstFramePhase {
    Idle,
    Frame0,
    Frame1,
}

/// 阻尼弹簧数值：按解析解随时间求值，不需要每帧步进；改目标时从当前位置和速度接着走，绝不回跳。
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    target: f32,
    /// 起点时刻相对目标的偏移与速度
    x0: f32,
    v0: f32,
    since: Option<Instant>,
    params: SpringParams,
    /// 差这么多以内就算停稳（默认按 0..1 的进度算；像素单位用 `with_rest(PIXEL_REST)`）
    rest: f32,
    first_frame: FirstFramePhase,
}

impl Spring {
    pub fn new(initial: f32, params: SpringParams) -> Self {
        Self {
            target: initial,
            x0: 0.0,
            v0: 0.0,
            since: None,
            params,
            rest: SPRING_REST,
            first_frame: FirstFramePhase::Idle,
        }
    }

    /// 换一个停稳阈值（数值是像素时用，不然要多跑一大截肉眼看不出的尾巴）
    pub fn with_rest(mut self, rest: f32) -> Self {
        self.rest = rest.max(f32::EPSILON);
        self
    }

    /// `t` 秒后相对目标的 (偏移, 速度)
    fn state_at(&self, t: f32) -> (f32, f32) {
        self.params.advance(self.x0, self.v0, t)
    }

    fn current(&self) -> Option<(f32, f32)> {
        let since = self.since?;
        let (x, v) = self.state_at(since.elapsed().as_secs_f32());
        (x.abs() > self.rest || v.abs() > self.rest * 10.0).then_some((x, v))
    }

    pub fn value(&self) -> f32 {
        self.target + self.current().map_or(0.0, |(x, _)| x)
    }

    pub fn is_moving(&self) -> bool {
        self.current().is_some()
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// 弹向新目标（沿用当前手感）
    pub fn animate_to(&mut self, target: f32) {
        self.animate_to_with(target, self.params);
    }

    /// 换一种手感弹向新目标：从当前实时位置、带着当前速度出发
    pub fn animate_to_with(&mut self, target: f32, params: SpringParams) {
        let cur = self.current();
        let was_idle = cur.is_none();
        let (x, v) = cur.unwrap_or((0.0, 0.0));
        let pos = self.target + x;
        self.params = params;
        self.target = target;
        self.x0 = pos - target;
        self.v0 = v;
        let moving = self.x0.abs() > self.rest || v.abs() > self.rest * 10.0;
        self.since = moving.then(Instant::now);
        self.first_frame = if moving && was_idle {
            FirstFramePhase::Frame0
        } else {
            FirstFramePhase::Idle
        };
    }

    /// 每帧渲染前调用：消除重型首帧（图标光栅化、页宽重排、冷挂载）吞掉动画起手进度的跳帧感；
    /// 若首帧很快（≤16.7ms）则零延迟直通。
    pub fn on_frame_render(&mut self) {
        match self.first_frame {
            FirstFramePhase::Idle => {}
            FirstFramePhase::Frame0 => {
                if self.since.is_some() {
                    self.since = Some(Instant::now());
                    self.first_frame = FirstFramePhase::Frame1;
                } else {
                    self.first_frame = FirstFramePhase::Idle;
                }
            }
            FirstFramePhase::Frame1 => {
                self.first_frame = FirstFramePhase::Idle;
                if let Some(since) = self.since
                    && since.elapsed() > Duration::from_micros(16_667)
                {
                    self.since = Instant::now().checked_sub(Duration::from_micros(8_333));
                }
            }
        }
    }

    /// 立即停在某个值（手动拖拽调宽时保证 1:1 跟手）
    pub fn jump(&mut self, value: f32) {
        self.target = value;
        self.x0 = 0.0;
        self.v0 = 0.0;
        self.since = None;
        self.first_frame = FirstFramePhase::Idle;
    }

    /// 叠加一段瞬时位移（保持当前目标与实时速度不变，专用于 FLIP 布局重排：
    /// 布局坐标突变 `Δ` 时把 `−Δ` 注入当前视觉偏移，首帧视觉原地不动再沿弹簧滑到新槽位）。
    pub fn shift_origin(&mut self, delta: f32) {
        if delta == 0.0 {
            return;
        }
        let cur = self.current();
        let was_idle = cur.is_none();
        let (x, v) = cur.unwrap_or((0.0, 0.0));
        self.x0 = x + delta;
        self.v0 = v;
        let moving = self.x0.abs() > self.rest || v.abs() > self.rest * 10.0;
        self.since = moving.then(Instant::now);
        // `shift_origin` 在布局跳变的当帧 `prepaint` 内调用（当帧即 Frame0），
        // 下一帧直接进入 Frame1 仅作重帧保护，避免多停滞一帧再启动。
        self.first_frame = if moving && was_idle {
            FirstFramePhase::Frame1
        } else {
            FirstFramePhase::Idle
        };
    }

    /// 停在当前实时位置（用户手动滚动时立即让出控制权）
    pub fn stop(&mut self) {
        let here = self.value();
        self.jump(here);
    }
}

/// 按帧推进的弹簧，`N` 个分量各走各的。和 `Spring` 一样按公式求解，区别是每帧由调用方给出过了多久：
/// 可以限制单帧最多走多少，一批弹簧也能用同一个时钟。
#[derive(Clone, Copy, Debug)]
pub struct FrameSpring<const N: usize> {
    pub pos: [f32; N],
    pub vel: [f32; N],
    pub target: [f32; N],
    params: SpringParams,
    rest: f32,
}

impl<const N: usize> FrameSpring<N> {
    /// 从 `pos` 静止出发弹向 `target`
    pub fn new(pos: [f32; N], target: [f32; N], params: SpringParams) -> Self {
        Self { pos, vel: [0.0; N], target, params, rest: SPRING_REST }
    }

    /// 换一个停稳阈值（数值是像素时用）
    pub fn with_rest(mut self, rest: f32) -> Self {
        self.rest = rest;
        self
    }

    pub fn resting(&self) -> bool {
        self.pos == self.target && self.vel == [0.0; N]
    }

    /// 走 `dt` 秒；还在动时返回 true
    pub fn step(&mut self, dt: f32) -> bool {
        for i in 0..N {
            let (x, v) = self.params.advance(self.pos[i] - self.target[i], self.vel[i], dt);
            let settled = x.abs() < self.rest && v.abs() < self.rest * 10.0;
            (self.pos[i], self.vel[i]) = if settled { (self.target[i], 0.0) } else { (self.target[i] + x, v) };
        }
        !self.resting()
    }
}

fn compute_settle_secs(params: SpringParams) -> f32 {
    // 归一化的 0→1，差千分之四就算到位：浮层只挪几像素，再往后是看不出的尾巴
    const STEP_REST: f32 = 0.004;
    let mut step = Spring::new(0.0, params);
    step.target = 1.0;
    step.x0 = -1.0;
    let mut settle = 0.0f32;
    while settle < 1.5 {
        let (x, v) = step.state_at(settle);
        if settle > 0.02 && x.abs() <= STEP_REST && v.abs() <= STEP_REST * 10.0 {
            break;
        }
        settle += 0.002;
    }
    settle
}

/// 按弹簧参数 O(1) 获取停稳时长（内置常量全部通过 `OnceLock` 缓存，零每帧循环开销）。
fn cached_settle_secs(params: SpringParams) -> f32 {
    macro_rules! cached {
        ($target:expr) => {{
            static CELL: OnceLock<f32> = OnceLock::new();
            *CELL.get_or_init(|| compute_settle_secs($target))
        }};
    }
    if params == SPRING_POPOVER {
        cached!(SPRING_POPOVER)
    } else if params == SPRING_MENU {
        cached!(SPRING_MENU)
    } else if params == SPRING_VIEW {
        cached!(SPRING_VIEW)
    } else if params == SPRING_LINE_ENTER {
        cached!(SPRING_LINE_ENTER)
    } else if params == SPRING_CARET {
        cached!(SPRING_CARET)
    } else if params == SPRING_BLINK {
        cached!(SPRING_BLINK)
    } else if params == SPRING_TYPEWRITER {
        cached!(SPRING_TYPEWRITER)
    } else if params == SPRING_FOCUS_DIM {
        cached!(SPRING_FOCUS_DIM)
    } else if params == SPRING_PAGE_WIDTH {
        cached!(SPRING_PAGE_WIDTH)
    } else if params == SPRING_MICRO_POP {
        cached!(SPRING_MICRO_POP)
    } else if params == SPRING_ENTER {
        cached!(SPRING_ENTER)
    } else if params == SPRING_LEAVE {
        cached!(SPRING_LEAVE)
    } else if params == SPRING_MORPH {
        cached!(SPRING_MORPH)
    } else if params == SPRING_FULLSCREEN {
        cached!(SPRING_FULLSCREEN)
    } else if params == SPRING_PANEL {
        cached!(SPRING_PANEL)
    } else if params == SPRING_SCROLL {
        cached!(SPRING_SCROLL)
    } else {
        compute_settle_secs(params)
    }
}

/// 弹簧从 0 弹到 1 的曲线：返回停稳要多久，以及按 0..1 的时间进度取值的函数（中途可以略超过 1）。
pub fn spring_curve(params: SpringParams) -> (Duration, impl Fn(f32) -> f32 + Clone + 'static) {
    let settle = cached_settle_secs(params);
    let mut step = Spring::new(0.0, params);
    step.target = 1.0;
    step.x0 = -1.0;
    let curve = move |t: f32| {
        if t >= 1.0 {
            1.0
        } else {
            1.0 + step.state_at(t.max(0.0) * settle).0
        }
    };
    (Duration::from_secs_f32(settle), curve)
}

/// 一段沿弹簧曲线走的 gpui 动画（给 `with_animation` 用）
pub fn spring_animation(params: SpringParams) -> Animation {
    let (settle, curve) = spring_curve(params);
    Animation::new(settle).with_easing(curve)
}

/// 小元素原地淡入，不移动。换一个 `id` 就重新播放一次
pub fn fade_in<E>(el: E, id: impl Into<ElementId>) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    el.with_animation(id, Animation::new(FADE_FAST), |el, t| el.opacity(t.clamp(0.0, 1.0))).into_any_element()
}

#[derive(Clone, Copy)]
struct SpringSlideState {
    epoch: Option<u64>,
    dir: PopoverDirection,
    accum_secs: f32,
    last_tick: Instant,
}

/// 换到第 `epoch` 份内容时动画从哪接着走，返回滑入方向和已经走过的时间。
/// 上一次还没走完就沿原来的曲线走完，只换内容：连点切换时不会反复变暗、跳回起点；走完了才从头播
fn slide_from(
    prev: Option<(Option<u64>, PopoverDirection, f32)>,
    epoch: Option<u64>,
    dir: PopoverDirection,
    settle: f32,
) -> (PopoverDirection, f32) {
    match prev {
        Some((prev_epoch, prev_dir, secs)) if prev_epoch == epoch || secs < settle => (prev_dir, secs),
        _ => (dir, 0.0),
    }
}

/// 零重排弹簧滑入元素：在 `request_layout` 按单帧步长限幅（`dt ≤ 1/30s`）推进缓存解析弹簧，
/// 即使冷启动首帧因大量 SVG 图标光栅化耗时较长也不跳帧；
/// 在 `prepaint` 通过 `window.with_element_offset` 施加亚像素位移，不触发布局重排。
struct SpringSlide<E> {
    id: ElementId,
    /// 同一个位置上换内容时的编号；`None` 表示这个元素只播放一次
    epoch: Option<u64>,
    element: Option<E>,
    params: SpringParams,
    delay: Duration,
    dir: PopoverDirection,
    min_opacity: f32,
}

impl<E> SpringSlide<E> {
    /// 换了内容，里面元素的状态（滚动、悬停）就不沿用上一份的
    fn scoped<R>(&self, window: &mut Window, f: impl FnOnce(&mut Window) -> R) -> R {
        match self.epoch {
            Some(epoch) => window.with_id(ElementId::Integer(epoch), f),
            None => f(window),
        }
    }
}

impl<E: IntoElement + Styled + 'static> Element for SpringSlide<E> {
    type RequestLayoutState = (AnyElement, Point<Pixels>);
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let params = self.params;
        let delay = self.delay;
        let (epoch, next_dir) = (self.epoch, self.dir);
        window.with_element_state(
            global_id.unwrap(),
            |state: Option<SpringSlideState>, window| {
                let now = Instant::now();
                let prev = state.map(|prev| {
                    let dt = now
                        .duration_since(prev.last_tick)
                        .as_secs_f32()
                        .clamp(0.0, 1.0 / 30.0);
                    (prev.epoch, prev.dir, prev.accum_secs + dt)
                });
                let ends_at = delay.as_secs_f32() + cached_settle_secs(params);
                let (dir, mut accum_secs) = slide_from(prev, epoch, next_dir, ends_at);
                let (delta, done) = if cx.reduce_motion() {
                    accum_secs = 10.0;
                    (1.0, true)
                } else {
                    let settle = cached_settle_secs(params);
                    let elapsed = accum_secs - delay.as_secs_f32();
                    if elapsed <= 0.0 {
                        (0.0, false)
                    } else if elapsed >= settle {
                        (1.0, true)
                    } else {
                        let mut step = Spring::new(0.0, params);
                        step.target = 1.0;
                        step.x0 = -1.0;
                        (1.0 + step.state_at(elapsed).0, false)
                    }
                };

                if !done {
                    window.request_animation_frame();
                }

                let off = if done {
                    point(px(0.), px(0.))
                } else {
                    dir.offset(delta)
                };
                let el = self.element.take().expect("SpringSlide rendered once");
                let min_op = self.min_opacity.clamp(0.0, 1.0);
                let mut child = if done {
                    el.into_any_element()
                } else {
                    let op = min_op + (1.0 - min_op) * delta.clamp(0.0, 1.0);
                    el.opacity(op).into_any_element()
                };
                let layout_id = self.scoped(window, |window| child.request_layout(window, cx));
                // 首帧在子元素布局完成后才记时，确保重型下拉列表首次渲染不会吃掉动画起手帧
                let stamped = if accum_secs == 0.0 { Instant::now() } else { now };
                (
                    (layout_id, (child, off)),
                    SpringSlideState {
                        epoch,
                        dir,
                        accum_secs,
                        last_tick: stamped,
                    },
                )
            },
        )
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        (child, off): &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.scoped(window, |window| {
            if off.x != px(0.) || off.y != px(0.) {
                window.with_element_offset(*off, |window| child.prepaint(window, cx));
            } else {
                child.prepaint(window, cx);
            }
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        (child, _): &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.scoped(window, |window| child.paint(window, cx));
    }
}

/// 采样一个键控弹簧数值（像素或归一化进度），静息时仅做两次浮点比较，零额外开销。
pub fn spring_px(
    id: impl Into<ElementId>,
    target: f32,
    policy: BaseSpring,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    base_motion::spring(TransitionId::from(id.into()), target, policy, window, cx)
}

/// 滑动选中块的格距。布局先把每一格和间距各自取整到物理像素再排，这里照同样的规则算；
/// 直接用「格宽 + 间距」的话，缩放 125%、150% 时越往后的格子偏得越多。
pub fn lens_pitch(item: f32, gap: f32, window: &Window) -> f32 {
    f32::from(window.pixel_snap(px(item)) + window.pixel_snap(px(gap)))
}

/// 浮层存在性状态（存入 GPUI keyed state，支持首次挂载即从 0 弹入、退场干脆收回、中途打断无缝衔接）
#[derive(Clone, Copy)]
struct OverlayPresenceState {
    spring: Spring,
    open: bool,
    epoch: u64,
}

/// 有状态浮层的进退场采样器：打开走果冻弹簧进场，关闭走干脆临界阻尼退场，中途反转无缝衔接。
pub fn overlay_presence(
    id: impl Into<ElementId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> OverlayPresence {
    overlay_presence_epoch(id, open, 0, window, cx)
}

/// 带版本号的有状态浮层进退场采样器：当浮层保持打开但 `epoch` 递增（例如右键菜单换新位置）时，
/// 自动从 0 重播进场动效；关闭时沿用当前状态干脆退场。
pub fn overlay_presence_epoch(
    id: impl Into<ElementId>,
    open: bool,
    epoch: u64,
    window: &mut Window,
    cx: &mut App,
) -> OverlayPresence {
    overlay_presence_with(id, open, epoch, SPRING_POPOVER, window, cx)
}

/// 可指定进场弹簧手感的浮层进退场采样器（例如锚定下拉菜单使用高阻尼 `SPRING_MENU`，消除生硬反向弹回）。
pub fn overlay_presence_with(
    id: impl Into<ElementId>,
    open: bool,
    epoch: u64,
    enter_params: SpringParams,
    window: &mut Window,
    cx: &mut App,
) -> OverlayPresence {
    let key: ElementId = id.into();
    let state = window.use_keyed_state(key, cx, |_, _| OverlayPresenceState {
        spring: Spring::new(0.0, enter_params),
        open: false,
        epoch,
    });
    let snapshot = *state.read(cx);
    let reduce = cx.reduce_motion();

    let mut next = snapshot;
    let mut dirty = false;

    if open != snapshot.open {
        next.open = open;
        next.epoch = epoch;
        if reduce {
            next.spring.jump(if open { 1.0 } else { 0.0 });
        } else if open {
            next.spring.animate_to_with(1.0, enter_params);
        } else {
            next.spring.animate_to_with(0.0, SPRING_LEAVE);
        }
        dirty = true;
    } else if open && epoch != snapshot.epoch {
        next.epoch = epoch;
        if reduce {
            next.spring.jump(1.0);
        } else {
            next.spring.jump(0.0);
            next.spring.animate_to_with(1.0, enter_params);
        }
        dirty = true;
    } else if reduce && next.spring.is_moving() {
        next.spring.jump(if open { 1.0 } else { 0.0 });
        dirty = true;
    }

    let prev_ff = next.spring.first_frame;
    next.spring.on_frame_render();
    if next.spring.first_frame != prev_ff {
        dirty = true;
    }

    if dirty {
        state.update(cx, |st, _| *st = next);
    }

    let progress = next.spring.value();
    if next.spring.is_moving() && (open || progress > 0.01) {
        window.request_animation_frame();
    }
    OverlayPresence { open, progress }
}

/// 平滑垂直展开/收起容器（`MotionReveal` + 弹性弹簧，关闭完毕自动卸载为零高度）。
pub fn reveal_vertical(
    id: impl Into<ElementId>,
    open: bool,
    child: impl IntoElement,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let id = id.into();
    match reveal_progress(id.clone(), open, window, cx) {
        Some(progress) => reveal_at(id, progress, child),
        None => div().into_any_element(),
    }
}

/// [`reveal_vertical`] 拆开的前半：现在展开到几成，已经完全收起时返回 `None`。
/// 内容多的地方先问这一句，收起时就不用每帧白白构造内容；要显示时交给 [`reveal_at`]
pub fn reveal_progress(
    id: impl Into<ElementId>,
    open: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    let policy = if open {
        REVEAL_OPEN_SPRING
    } else {
        REVEAL_CLOSE_SPRING
    };
    let progress = base_motion::spring(
        (id.into(), "reveal"),
        if open { 1.0f32 } else { 0.0f32 },
        policy,
        window,
        cx,
    );
    (open || progress > 0.005).then_some(progress)
}

/// 按 [`reveal_progress`] 给出的进度画展开中的内容
pub fn reveal_at(id: impl Into<ElementId>, progress: f32, child: impl IntoElement) -> AnyElement {
    let clamped = progress.clamp(0.0, 1.0);
    // 外层裁剪高度严格 0..=1，内部内容经亚像素 GPU 偏移呈现 4px 轻回弹果冻张力（不干扰高度测算）
    let inner_offset = (1.0 - progress) * 4.0;
    MotionReveal::new(
        id,
        clamped,
        offset(
            0.0,
            inner_offset,
            div().w_full().opacity(clamped).child(child),
        ),
    )
    .into_any_element()
}

/// 方向感知浮层入场动画（临界阻尼亚像素 GPU 偏移，零反向弹回、零布局重排）。
pub fn animate_popover_dir<E>(
    el: E,
    id: impl Into<ElementId>,
    dir: PopoverDirection,
) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    SpringSlide {
        id: id.into(),
        epoch: None,
        element: Some(el),
        params: SPRING_POPOVER,
        delay: Duration::ZERO,
        dir,
        min_opacity: 0.0,
    }
}

/// 锚定下拉/右键/子菜单入场动画（清脆临界阻尼亚像素滑入，绝对零反向弹回）。
pub fn animate_menu_dir<E>(
    el: E,
    id: impl Into<ElementId>,
    dir: PopoverDirection,
) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    SpringSlide {
        id: id.into(),
        epoch: None,
        element: Some(el),
        params: SPRING_MENU,
        delay: Duration::ZERO,
        dir,
        min_opacity: 0.0,
    }
}

/// 方向感知页面或页签切换入场动效（临界阻尼亚像素滑入，零文字回弹、零首帧白闪、零布局重排）。
/// `epoch` 变了就是换了内容；上一次还没走完时接着走，不从头播。
pub fn animate_view_dir<E>(
    el: E,
    (id, epoch): (&'static str, u64),
    dir: ViewDirection,
) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    let pop_dir = match dir {
        ViewDirection::Up => PopoverDirection::Up(10.0),
        ViewDirection::Down => PopoverDirection::Down(10.0),
        ViewDirection::Left => PopoverDirection::Left(12.0),
        ViewDirection::Right => PopoverDirection::Right(12.0),
    };
    SpringSlide {
        id: id.into(),
        epoch: Some(epoch),
        element: Some(el),
        params: SPRING_VIEW,
        delay: Duration::ZERO,
        dir: pop_dir,
        min_opacity: 0.30,
    }
}

/// 列表项错峰入场（每项错开 16ms，上限 `max_stagger`，亚像素 GPU 偏移不触发网格重排）。
pub fn stagger_enter<E>(
    el: E,
    id: impl Into<ElementId>,
    index: usize,
    max_stagger: usize,
    slide_px: f32,
) -> impl IntoElement
where
    E: IntoElement + Styled + 'static,
{
    let delay = Duration::from_millis((index.min(max_stagger) as u64) * 16);
    SpringSlide {
        id: id.into(),
        epoch: None,
        element: Some(el),
        params: SPRING_POPOVER,
        delay,
        dir: PopoverDirection::Up(slide_px),
        min_opacity: 0.0,
    }
}

/// 表单校验失败水平轻颤关键帧，最大 ±5px（`liquid-glass` 的 `INPUT_SHAKE` 是 ±2px）。
fn build_shake_keyframes() -> Keyframes<f32> {
    Keyframes::try_new([
        Keyframe::new(0.0, 0.0).ease(Easing::EaseIn),
        Keyframe::new(0.16, -5.0).ease(Easing::EaseInOut),
        Keyframe::new(0.34, 5.0).ease(Easing::EaseInOut),
        Keyframe::new(0.52, -3.5).ease(Easing::EaseInOut),
        Keyframe::new(0.70, 3.0).ease(Easing::EaseInOut),
        Keyframe::new(0.86, -1.5).ease(Easing::EaseOut),
        Keyframe::new(1.0, 0.0),
    ])
    .expect("static shake keyframes are valid")
}

/// 当 `epoch > 0` 时播放一次 220ms 水平轻颤并返回当前 X 偏移（px），校验失败递增 `epoch` 即可重播。
pub fn shake_offset_px(
    id: &'static str,
    epoch: u64,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    if epoch == 0 {
        return 0.0;
    }
    thread_local! {
        static SHAKE_FRAMES: Keyframes<f32> = build_shake_keyframes();
    }
    SHAKE_FRAMES.with(|frames| {
        base_motion::animate_keyframes(
            TransitionId::from(ElementId::from((id, epoch as usize))),
            frames,
            Timing::new(Duration::from_millis(220)),
            window,
            cx,
        )
        .value
    })
}

/// 橡皮筋越界阻尼公式（移植自 `liquid-glass` `rubberBand`）：
/// 短距离拖拽近乎 1:1 跟手，超出边界越远阻力越强，永不超过 `limit`。
pub fn rubber_band(offset: f32, limit: f32, resistance: f32) -> f32 {
    if limit <= 0.0 || offset == 0.0 {
        return 0.0;
    }
    let r = resistance.max(0.01);
    offset.signum() * limit * (1.0 - 1.0 / ((offset.abs() * r) / limit + 1.0))
}

#[derive(Clone, Copy)]
struct FlipEntry {
    last_rel: [f32; 2],
    sx: Spring,
    sy: Spring,
    last_seen_gen: u64,
}

#[derive(Default)]
struct FlipStore {
    epoch: u64,
    frame_seq: u64,
    origin: Point<Pixels>,
    items: HashMap<u64, FlipEntry>,
}

impl FlipStore {
    fn begin_frame(&mut self, epoch: u64) {
        if self.epoch != epoch {
            self.items.clear();
            self.epoch = epoch;
        }
        self.frame_seq = self.frame_seq.wrapping_add(1);
        let cur_gen = self.frame_seq;
        // 超过两帧未渲染的离屏/筛选过滤卡片自动淘汰，避免切回时从陈旧坐标误飞入
        self.items
            .retain(|_, e| cur_gen.wrapping_sub(e.last_seen_gen) <= 2);
    }

    fn resolve_item(
        &mut self,
        key: u64,
        rel: [f32; 2],
        params: SpringParams,
        reduce_motion: bool,
    ) -> ([f32; 2], bool) {
        let cur_gen = self.frame_seq;
        let entry = self.items.entry(key).or_insert_with(|| FlipEntry {
            last_rel: rel,
            sx: Spring::new(0.0, params).with_rest(PIXEL_REST),
            sy: Spring::new(0.0, params).with_rest(PIXEL_REST),
            last_seen_gen: cur_gen,
        });
        entry.last_seen_gen = cur_gen;

        if reduce_motion {
            entry.last_rel = rel;
            entry.sx.jump(0.0);
            entry.sy.jump(0.0);
            return ([0.0, 0.0], false);
        }

        entry.sx.on_frame_render();
        entry.sy.on_frame_render();

        let dx = entry.last_rel[0] - rel[0];
        let dy = entry.last_rel[1] - rel[1];
        if dx.abs() > 0.5 || dy.abs() > 0.5 {
            entry.sx.shift_origin(dx);
            entry.sy.shift_origin(dy);
            entry.last_rel = rel;
        }
        let ox = entry.sx.value();
        let oy = entry.sy.value();
        let moving = entry.sx.is_moving() || entry.sy.is_moving();
        ([ox, oy], moving)
    }
}

/// FLIP 网格重排作用域：由外层 `flip_container` 记录容器基准原点，子项 `flip_item`
/// 在 `prepaint` 同帧捕获列数变化或排序造成的相对坐标跳变，并以零重排 GPU 亚像素弹簧平滑滑入新槽位。
#[derive(Clone)]
pub struct FlipScope {
    store: Rc<RefCell<FlipStore>>,
}

/// 获取（或按 `epoch` 重置）一份与窗口绑定的 FLIP 网格重排作用域。
pub fn flip_scope(
    id: impl Into<ElementId>,
    epoch: u64,
    window: &mut Window,
    cx: &mut App,
) -> FlipScope {
    let store = window
        .use_keyed_state(id.into(), cx, |_, _| Rc::new(RefCell::new(FlipStore::default())))
        .read(cx)
        .clone();
    store.borrow_mut().begin_frame(epoch);
    FlipScope { store }
}

struct FlipContainerEl<E> {
    scope: FlipScope,
    element: Option<E>,
}

impl<E: IntoElement + 'static> Element for FlipContainerEl<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child = self.element.take().expect("FlipContainerEl rendered once").into_any_element();
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.scope.store.borrow_mut().origin = bounds.origin;
        child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

/// 标记 FLIP 相对坐标的基准容器（必须在对应 `flip_item` 祖先节点上包裹，天然免疫滚动与外层视图偏移）。
pub fn flip_container<E: IntoElement + 'static>(scope: &FlipScope, el: E) -> impl IntoElement {
    FlipContainerEl {
        scope: scope.clone(),
        element: Some(el),
    }
}

struct FlipItemEl<E> {
    scope: FlipScope,
    key: u64,
    params: SpringParams,
    element: Option<E>,
}

impl<E: IntoElement + 'static> Element for FlipItemEl<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child = self.element.take().expect("FlipItemEl rendered once").into_any_element();
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let ([ox, oy], moving) = {
            let mut store = self.scope.store.borrow_mut();
            let rel = [
                f32::from(bounds.origin.x - store.origin.x),
                f32::from(bounds.origin.y - store.origin.y),
            ];
            store.resolve_item(self.key, rel, self.params, cx.reduce_motion())
        };
        if moving {
            window.request_animation_frame();
        }
        if ox != 0.0 || oy != 0.0 {
            window.with_element_offset(point(px(ox), px(oy)), |window| {
                child.prepaint(window, cx);
            });
        } else {
            child.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

/// 为可变列数网格中的单张卡片提供同帧零闪烁 Apple 风格 FLIP 弹簧重排（零 Taffy 重排、支持中途打断反向衔接）。
pub fn flip_item<E: IntoElement + 'static>(
    scope: &FlipScope,
    key: u64,
    params: SpringParams,
    el: E,
) -> impl IntoElement {
    FlipItemEl {
        scope: scope.clone(),
        key,
        params,
        element: Some(el),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_spring_lands_the_same_at_any_refresh_rate() {
        let run = |hz: usize| {
            let mut s = FrameSpring::new([0.0, 40.0], [0.0; 2], SPRING_DRAG).with_rest(0.05);
            for _ in 0..hz / 10 {
                assert!(s.step(1.0 / hz as f32));
            }
            s.pos
        };
        let (slow, fast) = (run(60), run(240));
        assert_eq!(slow[0], 0.0, "没有位移的分量不动");
        assert!((slow[1] - fast[1]).abs() < 0.01, "{slow:?} {fast:?}");
    }

    #[test]
    fn switching_again_midway_continues_and_only_a_finished_slide_starts_over() {
        use PopoverDirection::{Down, Up};
        const SETTLE: f32 = 0.3;
        let (up, down) = (Up(10.0), Down(10.0));
        assert_eq!(slide_from(None, Some(1), up, SETTLE), (up, 0.0));
        // 同一份内容照常往前走，走完以后停在终点
        assert_eq!(slide_from(Some((Some(1), up, 0.1)), Some(1), up, SETTLE), (up, 0.1));
        assert_eq!(slide_from(Some((Some(1), up, 9.0)), Some(1), up, SETTLE), (up, 9.0));
        // 没走完就换内容：进度和方向都不变
        assert_eq!(slide_from(Some((Some(1), up, 0.1)), Some(2), down, SETTLE), (up, 0.1));
        // 走完了再换：按新方向从头播
        assert_eq!(slide_from(Some((Some(1), up, 0.4)), Some(2), down, SETTLE), (down, 0.0));
    }

    fn settle(params: SpringParams, from: f32, to: f32) -> (f32, f32) {
        let mut s = Spring::new(from, params);
        s.animate_to(to);
        let (mut peak, mut t) = (from, 0.0f32);
        while t < 3.0 {
            let (x, _) = s.state_at(t);
            peak = peak.max(to + x);
            if x.abs() <= SPRING_REST && t > 0.05 && s.state_at(t).1.abs() <= SPRING_REST * 10.0 {
                break;
            }
            t += 0.001;
        }
        (peak, t)
    }

    #[test]
    fn enter_spring_has_lively_bounce_and_settles_fast() {
        let (peak, t) = settle(SPRING_ENTER, 0.0, 1.0);
        assert!(peak > 1.02 && peak < 1.08, "gentle lively peak {peak}");
        assert!(t < 0.70, "settle {t}");
    }

    #[test]
    fn leave_spring_never_overshoots_and_exits_fast() {
        let mut s = Spring::new(1.0, SPRING_LEAVE);
        s.animate_to(0.0);
        for i in 0..2000 {
            assert!(s.state_at(i as f32 * 0.001).0 >= -1e-4);
        }
        assert!(settle(SPRING_LEAVE, 1.0, 0.0).1 < 0.35);
    }

    #[test]
    fn retarget_keeps_position_and_velocity() {
        let mut s = Spring::new(0.0, SPRING_ENTER);
        s.animate_to(1.0);
        s.since = Some(Instant::now() - Duration::from_millis(80));
        let (x, v) = s.current().unwrap();
        let before = 1.0 + x;
        s.animate_to(0.0);
        // 新起点就是刚才的位置，速度原样带过来
        assert!((s.target + s.x0 - before).abs() < 0.02);
        assert!((s.v0 - v).abs() / v.abs().max(1.0) < 0.2);
        // 停住后跳到目标，不再报告运动
        s.jump(0.0);
        assert!(!s.is_moving());
        assert_eq!(s.value(), 0.0);
    }

    #[test]
    fn advancing_in_small_steps_lands_where_one_big_step_does() {
        for p in [LENS, SPRING_SCROLL] {
            let (x, v) = p.advance(-200.0, 300.0, 0.12);
            for hz in [60.0f32, 144.0, 180.0] {
                let n = (0.12 * hz).round();
                let (mut sx, mut sv) = (-200.0, 300.0);
                for _ in 0..n as usize {
                    (sx, sv) = p.advance(sx, sv, 0.12 / n);
                }
                assert!((sx - x).abs() < 0.1 && (sv - v).abs() < 2.0, "{p:?} {hz} Hz: {sx} vs {x}");
            }
        }
    }

    #[test]
    fn step_curve_starts_at_zero_ends_exactly_at_one() {
        let (settle_dur, curve) = spring_curve(SPRING_POPOVER);
        assert!(curve(0.0).abs() < 1e-4);
        assert_eq!(curve(1.0), 1.0);
        assert!(
            settle_dur > Duration::from_millis(160) && settle_dur < Duration::from_millis(450),
            "{settle_dur:?}"
        );
        // 浮层、下拉菜单、视图切换均为临界阻尼，严格单调零反向弹回
        let peak = (0..=100)
            .map(|i| curve(i as f32 / 100.0))
            .fold(0.0f32, f32::max);
        assert!(peak <= 1.0005, "popover must not snap back: {peak}");
        assert!(curve(0.25) > 0.5, "起步要跟手");

        for p in [SPRING_POPOVER, SPRING_MENU, SPRING_VIEW] {
            let (p_peak, p_t) = settle(p, 0.0, 1.0);
            assert!(p_peak <= 1.0005, "critically damped spring {p:?} overshot: {p_peak}");
            assert!(p_t < 0.42, "settle {p_t}");
        }

        let (line_peak, line_t) = settle(SPRING_LINE_ENTER, 0.0, 1.0);
        assert!(line_peak <= 1.01, "line enter should not overshoot: {line_peak}");
        assert!(line_t < 0.32, "line enter settle {line_t}");
    }

    #[test]
    fn pixel_spring_rests_quickly_and_stop_holds_position() {
        let mut s = Spring::new(0.0, SPRING_PANEL).with_rest(PIXEL_REST);
        s.animate_to(280.0);
        s.since = Some(Instant::now() - Duration::from_millis(800));
        assert!(!s.is_moving(), "像素弹簧 0.8s 内必须停稳");
        assert_eq!(s.value(), 280.0);
        let mut s = Spring::new(0.0, SPRING_SCROLL).with_rest(PIXEL_REST);
        s.animate_to(-900.0);
        s.since = Some(Instant::now() - Duration::from_millis(60));
        let here = s.value();
        s.stop();
        assert!(!s.is_moving());
        assert!((s.value() - here).abs() < 30.0);
        // 平滑滚动不许冲过头
        let mut s = Spring::new(0.0, SPRING_SCROLL).with_rest(PIXEL_REST);
        s.animate_to(-900.0);
        for i in 0..1500 {
            assert!(s.state_at(i as f32 * 0.001).0 >= -1e-3);
        }
    }

    #[test]
    fn rubber_band_is_monotonic_symmetric_and_bounded() {
        assert_eq!(rubber_band(0.0, 24.0, 0.55), 0.0);
        let small = rubber_band(4.0, 24.0, 0.55);
        let large = rubber_band(400.0, 24.0, 0.55);
        assert!(small > 0.0 && small < 4.0);
        assert!(large > small && large < 24.0);
        assert!((rubber_band(-20.0, 24.0, 0.55) + rubber_band(20.0, 24.0, 0.55)).abs() < 1e-5);
    }

    #[test]
    fn shake_keyframes_start_and_end_at_zero_with_oscillation() {
        let kf = build_shake_keyframes();
        assert_eq!(kf.sample(0.0), 0.0);
        assert_eq!(kf.sample(1.0), 0.0);
        assert!(kf.sample(0.16) < -3.0);
        assert!(kf.sample(0.34) > 3.0);
    }

    #[test]
    fn overlay_presence_fades_content_faster_on_exit() {
        let entering = OverlayPresence { open: true, progress: 0.5 };
        let exiting = OverlayPresence { open: false, progress: 0.5 };
        assert!(entering.visible() && exiting.visible());
        assert!(exiting.opacity() < entering.opacity());
        assert!(!(OverlayPresence { open: false, progress: 0.005 }).visible());
    }

    #[test]
    fn fullscreen_spring_is_high_damped_and_fast() {
        let (peak, t) = settle(SPRING_FULLSCREEN, 0.0, 1.0);
        assert!(peak <= 1.01, "fullscreen morph should stay within bounds: {peak}");
        assert!(t > 0.35 && t < 0.90, "fullscreen morph should feel unhurried and smooth: {t}");
    }

    #[test]
    fn cached_settle_matches_direct_compute() {
        for p in [
            SPRING_ENTER,
            SPRING_LEAVE,
            SPRING_MORPH,
            SPRING_FULLSCREEN,
            SPRING_POPOVER,
            SPRING_MENU,
            SPRING_VIEW,
            SPRING_LINE_ENTER,
            SPRING_CARET,
            SPRING_BLINK,
            SPRING_TYPEWRITER,
            SPRING_FOCUS_DIM,
            SPRING_PAGE_WIDTH,
            SPRING_MICRO_POP,
            SPRING_PANEL,
            SPRING_SCROLL,
        ] {
            assert!((cached_settle_secs(p) - compute_settle_secs(p)).abs() < 1e-6);
        }
    }

    #[test]
    fn first_frame_stall_rebases_clock_without_skipping_progress() {
        let mut s = Spring::new(0.0, SPRING_MENU);
        s.animate_to(1.0);
        // Frame 1 开始：落位 Frame0 -> Frame1，进度仍接近 0
        s.on_frame_render();
        assert!(s.value() < 0.05);
        // 模拟重型首帧卡住 45ms 后进入 Frame 2
        s.since = Instant::now().checked_sub(Duration::from_millis(45));
        s.on_frame_render();
        let after_rebase = s.value();
        assert!(
            after_rebase < 0.15,
            "stalled first frame must rebase to smooth initial step instead of jumping (got {after_rebase})"
        );
        // 快速首帧（6ms）不应被回拨
        let mut fast = Spring::new(0.0, SPRING_MENU);
        fast.animate_to(1.0);
        fast.on_frame_render();
        let t0 = Instant::now().checked_sub(Duration::from_millis(6));
        fast.since = t0;
        fast.on_frame_render();
        assert_eq!(fast.since, t0);
    }

    #[test]
    fn flip_store_inverts_layout_reflow_on_same_frame_and_resets_on_epoch_change() {
        let mut store = FlipStore::default();
        store.begin_frame(1);
        // 首次出现于 4 列第 4 位 (792, 0)：无位移
        let (off0, moving0) = store.resolve_item(42, [792.0, 0.0], SPRING_MORPH, false);
        assert_eq!(off0, [0.0, 0.0]);
        assert!(!moving0);

        // 快捷键栏展开，网格压成 3 列，该卡片折行到 (0, 224)：同帧立刻反演 (+792, -224) 杜绝 1 帧硬跳
        store.begin_frame(1);
        let (off1, moving1) = store.resolve_item(42, [0.0, 224.0], SPRING_MORPH, false);
        assert!(moving1);
        assert!((off1[0] - 792.0).abs() < 15.0, "expected ~792, got {}", off1[0]);
        assert!((off1[1] + 224.0).abs() < 15.0, "expected ~-224, got {}", off1[1]);

        // reduce_motion 下立即归零不动画
        store.begin_frame(1);
        let (off_rm, moving_rm) = store.resolve_item(42, [264.0, 224.0], SPRING_MORPH, true);
        assert_eq!(off_rm, [0.0, 0.0]);
        assert!(!moving_rm);

        // 切换分页（epoch 变化）清空历史坐标，不跨页误飞入
        store.begin_frame(2);
        let (off_tab, moving_tab) = store.resolve_item(42, [0.0, 0.0], SPRING_MORPH, false);
        assert_eq!(off_tab, [0.0, 0.0]);
        assert!(!moving_tab);
    }
}
