//! 鼠标操作：按下、移动、松开时各个工具做什么，包括拖动、画线、套索、油漆桶和橡皮。

use crate::whiteboard::core::elbow;
use crate::whiteboard::core::model::{
    Bind, Element, Handle, Kind, Rect, Style, Vec2, inside_polygon, resized, rotation_toward,
    snap_direction, vec2,
};
use crate::whiteboard::core::route;

use super::{
    ALIGN_TOLERANCE, Button, DRAG_THRESHOLD, DRAW_SPACING, Drag, Editor, HANDLE_REACH,
    LASSO_MIN_POINTS, MIN_CREATE_SIZE, Modifiers, Tool, id_set,
};

impl Editor {
    // ---- 鼠标 ----

    pub fn pointer_down(&mut self, screen: Vec2, button: Button, modifiers: Modifiers, clicks: usize) {
        let point = self.camera.to_scene(screen);
        self.pointer = point;
        if let Drag::Polyline { id } = &self.drag {
            let id = id.clone();
            if button == Button::Left {
                self.place_point(&id, point, modifiers, clicks);
            }
            return;
        }
        // 拖着的时候又按下另一个键：手上的事接着做，不管这个键
        if self.is_dragging() {
            return;
        }
        // 刚输过透明度、色号：先记成一步，别和接下来的拖动混在一起
        self.end_adjusting();
        let plain_left = button == Button::Left && !self.space && self.tool != Tool::Hand;
        if plain_left && self.text_down(point, modifiers, clicks) {
            return;
        }
        let was_editing = self.editing.is_some();
        self.commit_text();
        if button == Button::Middle || (button == Button::Left && (self.tool == Tool::Hand || self.space)) {
            self.drag = Drag::Pan { last: screen };
            return;
        }
        if button != Button::Left {
            return;
        }
        // 连续写字、贴便签时，点别处是写完了，再点一下才放下一个
        if was_editing && matches!(self.tool, Tool::Create(Kind::Text | Kind::Sticky)) {
            return;
        }
        match self.tool {
            Tool::Select => self.select_down(point, modifiers, clicks),
            Tool::Create(Kind::Text) => self.start_text(point),
            Tool::Create(Kind::Sticky) => self.start_sticky(point),
            // 评论由窗口接手：点一下弹出输入框，写完才调 add_comment
            Tool::Create(Kind::Comment) => {}
            Tool::Lasso => self.lasso_down(point, modifiers, clicks),
            Tool::Bucket => self.fill_at(point),
            Tool::Create(kind) => {
                self.begin();
                let (id, seed) = (self.new_id(), self.new_seed());
                let mut origin = point;
                let mut element = Element::new(kind, id.clone(), seed, self.style, point);
                // 上次给文字选的对齐只用在文字上，形状里的字从居中开始
                element.style.align = None;
                if !kind.has_points() {
                    self.collect_aligners(&[]);
                    if modifiers.ctrl {
                        origin = self.align_corner(point, (true, true));
                        (element.x, element.y) = (origin.x, origin.y);
                    }
                }
                if kind.is_linear() {
                    // 连线从形状上起笔时连在形状上
                    let (start, bind, _) = self.snap_end(point, &id, None);
                    origin = start;
                    (element.x, element.y) = (start.x, start.y);
                    element.start_bind = bind;
                }
                match kind {
                    Kind::Arrow => (element.start_head, element.end_head) = self.heads,
                    Kind::Frame => {
                        let count = self.elements.iter().filter(|element| element.kind == Kind::Frame).count();
                        element.text = format!("{} {}", self.frame_label, count + 1);
                        element.style = Style::default();
                    }
                    _ => {}
                }
                self.elements.push(element);
                self.selected.clear();
                self.drag = if kind == Kind::Draw { Drag::Draw { id } } else { Drag::Create { id, origin } };
            }
            Tool::Eraser => {
                self.begin();
                self.drag = Drag::Erase { ids: Vec::new() };
                self.erase_at(point);
            }
            Tool::Hand | Tool::Laser => {}
        }
    }

    /// 套索：按在已经选中的元素或它的手柄上是拖动和缩放，按在别处开始圈新的范围。
    fn lasso_down(&mut self, point: Vec2, modifiers: Modifiers, clicks: usize) {
        let on_selection = self.handle_at(point).is_some()
            || self.on_selection(point)
            || self.hit(point).is_some_and(|element| self.is_selected(&element.id));
        if on_selection && !modifiers.shift {
            self.select_down(point, modifiers, clicks);
            return;
        }
        if !modifiers.shift {
            self.selected.clear();
        }
        self.drag = Drag::Lasso {
            points: vec![point],
            base: self.selected.clone(),
        };
    }

    /// 圈里的元素：元素上取几个点，过半在圈里就算。
    fn lassoed(&self, outline: &[Vec2]) -> Vec<String> {
        if outline.len() < LASSO_MIN_POINTS {
            return Vec::new();
        }
        self.elements
            .iter()
            .filter(|element| element.kind != Kind::Comment && !element.locked)
            .filter(|element| {
                let probes = element.probes();
                let inside = probes.iter().filter(|point| inside_polygon(**point, outline)).count();
                inside * 2 > probes.len()
            })
            .map(|element| element.id.clone())
            .collect()
    }

    /// 油漆桶：给点中的那块地方填上颜色。形状和便签在前，画框最后，
    /// 这样点画框里的形状填的是形状，点空的地方才是画框。
    fn fill_at(&mut self, point: Vec2) {
        let inside = |element: &&Element| element.is_fillable() && !element.locked && element.encloses(point);
        let target = self
            .elements
            .iter()
            .rev()
            .filter(|element| element.kind != Kind::Frame)
            .find(inside)
            .or_else(|| self.elements.iter().rev().find(inside))
            .map(|element| element.id.clone());
        let Some(id) = target else {
            return;
        };
        let (color, fill) = self.bucket;
        self.change(|editor| {
            if let Some(element) = editor.element_mut(&id) {
                element.style.background = color;
                // 便签是一张纸，只有实心一种
                if element.kind != Kind::Sticky {
                    element.style.fill = fill;
                }
            }
        });
    }

    fn select_down(&mut self, point: Vec2, modifiers: Modifiers, clicks: usize) {
        if let Some((element, handle)) = self.handle_at(point) {
            let original = element.clone();
            let id = original.id.clone();
            if let Handle::Segment(index, _) = handle {
                self.segment_down(&original, index, clicks, point);
                return;
            }
            self.begin();
            self.drag = match handle {
                Handle::Resize(horizontal, vertical) => {
                    let bounds = original.bounds();
                    let corner = vec2(horizontal as f32 * bounds.w / 2., vertical as f32 * bounds.h / 2.);
                    let offset = bounds.center() + corner.rotated(original.angle) - point;
                    Drag::Resize { original: Box::new(original), horizontal, vertical, offset }
                }
                Handle::Rotate => Drag::Rotate { id: original.id.clone() },
                Handle::Segment(..) => Drag::None,
                Handle::Insert(segment) => Drag::Insert { id: id.clone(), segment, origin: point },
                Handle::Point(index) if clicks >= 2 && index > 0 && index < original.points.len() - 1 && !original.is_elbow() => {
                    // 双击中间的拐点把它删掉；曲线至少留一个控制点
                    if !original.is_curve() || original.points.len() > 3 {
                        self.change(|editor| {
                            if let Some(element) = editor.element_mut(&id) {
                                element.bake_rotation();
                                let mut points = element.absolute_points();
                                points.remove(index);
                                element.set_absolute_points(&points);
                            }
                        });
                    }
                    Drag::None
                }
                Handle::Point(index) => {
                    if let Some(element) = self.element_mut(&original.id) {
                        element.bake_rotation();
                        // 拖开的这一头先断开，松手时再看落在哪里
                        if index == 0 {
                            element.start_bind = None;
                        } else if index + 1 == element.points.len() {
                            element.end_bind = None;
                        }
                    }
                    let tail = index > 0 && index + 1 == original.points.len();
                    Drag::Point { id: original.id.clone(), index, tail }
                }
            };
            self.collect_aligners(std::slice::from_ref(&id));
            self.followers = self.bound_to(std::slice::from_ref(&id));
            return;
        }
        let hit = self.hit(point).map(|element| (element.id.clone(), element.kind));
        if clicks >= 2 {
            match hit {
                // 双击连线是在线上写字
                Some((id, kind)) if matches!(kind, Kind::Text | Kind::Frame) || kind.is_container() || kind.is_linear() => {
                    self.edit_text(&id)
                }
                Some(_) => {}
                None => {
                    // 空心的形状点不中里面，但双击它里面是要在形状里写字
                    let inside = self
                        .elements
                        .iter()
                        .rev()
                        .find(|element| element.kind.is_container() && !element.locked && element.angle == 0. && element.bounds().contains(point))
                        .map(|element| element.id.clone());
                    match inside {
                        Some(id) => self.edit_text(&id),
                        None => self.start_text(point),
                    }
                }
            }
            return;
        }
        let in_frame = self.on_selection(point);
        match hit {
            Some((id, _)) if modifiers.shift => {
                let members = self.with_groups(vec![id.clone()]);
                if self.is_selected(&id) {
                    self.selected.retain(|selected| !members.contains(selected));
                    return;
                }
                for member in members {
                    if !self.is_selected(&member) {
                        self.selected.push(member);
                    }
                }
            }
            Some((id, _)) if !self.is_selected(&id) && !in_frame => self.selected = self.with_groups(vec![id]),
            Some(_) => {}
            None if in_frame && !modifiers.shift => {}
            None => {
                if !modifiers.shift {
                    self.selected.clear();
                }
                self.drag = Drag::Marquee {
                    origin: point,
                    current: point,
                    base: self.selected.clone(),
                };
                return;
            }
        }
        self.begin();
        let ids = self.movable_ids();
        self.followers = self.bound_to(&ids);
        self.collect_aligners(&ids);
        let moving = id_set(&ids);
        let area = self.elements.iter().filter(|element| moving.contains(element.id.as_str())).map(Element::aabb).reduce(Rect::union);
        self.drag = Drag::Move { origin: point, moved: Vec2::default(), area, ids };
    }

    /// 是不是正在点着画多段线。
    pub fn placing_line(&self) -> bool {
        matches!(self.drag, Drag::Polyline { .. })
    }

    /// 点着画多段线时又点了一下：固定跟着鼠标的那个点，再加一个跟着鼠标的点。
    /// 双击、点回上一个点上是画完；点在形状上（连上了）和折线点第二下也是画完。
    fn place_point(&mut self, id: &str, point: Vec2, modifiers: Modifiers, clicks: usize) {
        let Some(element) = self.element(id) else {
            self.drag = Drag::None;
            return;
        };
        let (points, elbow) = (element.absolute_points(), element.is_elbow());
        // 点回第一个点：围成一圈，画完
        let closes = element.kind == Kind::Line && !elbow && points.len() > 3 && (point - points[0]).length() <= self.reach(HANDLE_REACH);
        let anchor = if elbow { points[0] } else { points[points.len() - 2] };
        if clicks >= 2 || (point - anchor).length() <= self.reach(HANDLE_REACH) {
            self.finish_line();
            return;
        }
        let (end, bind) = if closes { (points[0], None) } else { self.place_end(id, point, anchor, modifiers.shift) };
        let done = bind.is_some() || elbow || closes;
        if let Some(element) = self.element_mut(id) {
            let mut points = points;
            if elbow {
                points = vec![points[0], end];
            } else {
                if let Some(last) = points.last_mut() {
                    *last = end;
                }
                if !done {
                    points.push(end);
                }
            }
            element.set_absolute_points(&points);
            element.end_bind = bind;
        }
        if done {
            self.close_line(false);
        } else {
            self.sync_bindings();
        }
    }

    /// 点着画的多段线画完（Enter、Esc、换工具）：最后那个跟着鼠标的点没点下去，不要。只剩一个点就整条不要。
    pub fn finish_line(&mut self) {
        self.close_line(true);
    }

    /// floating 时最后一个点是跟着鼠标的，不要它；否则最后一个点是刚点下的终点。
    fn close_line(&mut self, floating: bool) {
        let Drag::Polyline { id } = &self.drag else {
            return;
        };
        let id = id.clone();
        self.drag = Drag::None;
        self.snap = None;
        let mut keep = false;
        if let Some(element) = self.element_mut(&id) {
            let mut points = element.absolute_points();
            if floating {
                points.pop();
                element.end_bind = None;
            }
            // 两个点重合的线看不见
            keep = points.len() >= 2 && points.windows(2).any(|pair| pair[0] != pair[1]);
            element.set_absolute_points(&points);
        }
        if keep {
            self.select_drawn(id);
        } else {
            self.elements.retain(|element| element.id != id);
        }
        self.finish();
    }

    /// 画好了一个元素：选中它、回到选择工具。连续使用工具时都不做，接着画下一个。
    fn select_drawn(&mut self, id: String) {
        self.leave_tool();
        if self.selects() {
            self.selected = vec![id];
        }
    }

    /// 按在折线某段中间的圆点上：按住拖是平移这一段，双击是取消这一段的固定。
    fn segment_down(&mut self, element: &Element, index: usize, clicks: usize, point: Vec2) {
        let (start, end) = self.line_ends(element);
        let points = element.absolute_points();
        if clicks >= 2 {
            let Some((mut released, fixed)) = elbow::release(&points, &element.fixed, index, start, end) else {
                return;
            };
            // 一段固定的都不剩：整条线重新自动走
            if fixed.is_empty() {
                released = route::elbow(start, end, &self.elbow_obstacles(element, (start.point, end.point)));
            }
            let id = element.id.clone();
            self.change(|editor| {
                if let Some(line) = editor.element_mut(&id) {
                    line.set_absolute_points(&released);
                    line.fixed = fixed;
                }
            });
            return;
        }
        if let Some(grab) = elbow::grab(&points, &element.fixed, index, start, end) {
            self.begin();
            self.drag = Drag::Segment {
                id: element.id.clone(),
                grab,
                origin: point,
                started: false,
                index,
            };
        }
    }

    fn erase_at(&mut self, point: Vec2) {
        let hit = self.hit(point).map(|element| element.id.clone());
        if let (Some(id), Drag::Erase { ids }) = (hit, &mut self.drag)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }

    /// 画连线或拖端点时端点落在哪里：靠近形状就连上去，按住 Shift 时不连，方向按 15 度一档。
    fn place_end(&mut self, id: &str, point: Vec2, other: Vec2, shift: bool) -> (Vec2, Option<Bind>) {
        if shift {
            self.snap = None;
            return (snap_direction(other, point), None);
        }
        let (end, bind, snap) = self.snap_end(point, id, Some(other));
        self.snap = snap;
        (end, bind)
    }

    pub fn pointer_move(&mut self, screen: Vec2, modifiers: Modifiers) {
        let point = self.camera.to_scene(screen);
        self.pointer = point;
        let zoom = self.camera.zoom;
        let mut remeasure = None;
        // 连线的端点动了，曲线和折线要跟着重新算
        let mut relink = false;
        // 先把拖动状态拿出来，下面的分支才能随意用 self
        let mut drag = std::mem::replace(&mut self.drag, Drag::None);
        // 这次移动之后换成的拖动方式
        let mut next = None;
        match &mut drag {
            Drag::None => {
                let line = matches!(self.tool, Tool::Create(kind) if kind.is_linear());
                // 还没按下时就显示会连到哪里
                self.snap = if line { self.snap_end(point, "", None).2.filter(|snap| snap.target.is_some()) } else { None };
            }
            Drag::Pan { last } => {
                self.camera.scroll = self.camera.scroll + (screen - *last) * (1. / zoom);
                *last = screen;
            }
            Drag::Create { id, origin } => {
                let origin = *origin;
                let linear = self.element(id).is_some_and(|element| element.kind.is_linear());
                let placed = linear.then(|| self.place_end(id, point, origin, modifiers.shift));
                let aligned = !linear && !modifiers.shift && modifiers.ctrl;
                let point = if aligned { self.align_corner(point, (true, true)) } else { point };
                if !linear {
                    self.snap = None;
                }
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                    if let Some((end, bind)) = placed {
                        element.points = vec![Vec2::default(), end - origin];
                        element.end_bind = bind;
                        element.refresh_size();
                        relink = true;
                    } else {
                        let mut corner = point;
                        if modifiers.shift {
                            // 按住 Shift 画正方形和圆
                            let offset = point - origin;
                            let side = offset.x.abs().max(offset.y.abs());
                            corner = origin + vec2(side.copysign(offset.x), side.copysign(offset.y));
                        }
                        let rect = Rect::from_corners(origin, corner);
                        (element.x, element.y, element.width, element.height) = (rect.x, rect.y, rect.w, rect.h);
                        if aligned {
                            self.show_guides(rect, &[corner.x], &[corner.y]);
                        }
                    }
                }
            }
            Drag::Draw { id } => {
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                    let next = point - vec2(element.x, element.y);
                    let far_enough = element.points.last().is_none_or(|last| (next - *last).length() >= DRAW_SPACING / zoom);
                    if far_enough {
                        element.points.push(next);
                        element.refresh_size();
                    }
                }
            }
            Drag::Move { origin, moved, area, ids } => {
                let mut total = point - *origin;
                self.snap = None;
                if let Some(area) = area.filter(|_| modifiers.ctrl && total.length() >= self.reach(DRAG_THRESHOLD)) {
                    total = total + self.align_area(Rect { x: area.x + total.x, y: area.y + total.y, ..area });
                }
                let delta = total - *moved;
                *moved = total;
                // 真的拖动了才从形状上断开，只是点一下选中时连接还在
                if delta != Vec2::default() {
                    self.detach(ids);
                }
                let moving = id_set(ids);
                for element in self.elements.iter_mut().filter(|element| moving.contains(element.id.as_str())) {
                    element.translate(delta);
                }
                relink = true;
            }
            Drag::Resize { original, horizontal, vertical, offset } => {
                // 图片默认保持比例，按住 Shift 才能拉变形；其他元素反过来
                let keep_ratio = modifiers.shift != (original.kind == Kind::Image);
                let mut corner = point + *offset;
                self.snap = None;
                let aligned = modifiers.ctrl && Self::can_align(original, keep_ratio);
                if aligned {
                    corner = self.align_corner(corner, (*horizontal != 0, *vertical != 0));
                }
                let changed = resized(original, *horizontal, *vertical, corner, keep_ratio);
                if aligned {
                    let xs: &[f32] = if *horizontal != 0 { &[corner.x] } else { &[] };
                    let ys: &[f32] = if *vertical != 0 { &[corner.y] } else { &[] };
                    self.show_guides(changed.bounds(), xs, ys);
                }
                remeasure = (changed.kind == Kind::Text || changed.kind.is_container()).then(|| changed.id.clone());
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == changed.id) {
                    *element = changed;
                }
            }
            Drag::Rotate { id } => {
                if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                    element.angle = rotation_toward(element.center(), point, modifiers.shift);
                }
                relink = true;
            }
            Drag::Point { id, index, tail } => {
                let points = self.element(id).map(Element::absolute_points).unwrap_or_default();
                let last = points.len().saturating_sub(1);
                if *tail {
                    *index = last;
                }
                if *index > 0 && *index < last {
                    // 曲线中间的控制点：拖到哪算哪
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        let mut points = points;
                        points[*index] = point;
                        element.set_absolute_points(&points);
                    }
                } else if last > 0 {
                    let other = if *index == 0 { points[last] } else { points[0] };
                    let (end, bind) = self.place_end(id, point, other, modifiers.shift);
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        if *index == 0 {
                            element.move_ends(end, points[last]);
                            element.start_bind = bind;
                        } else {
                            element.move_ends(points[0], end);
                            element.end_bind = bind;
                        }
                    }
                    relink = true;
                }
            }
            Drag::Segment { id, grab, origin, started, index } => {
                *started |= (point - *origin).length() >= self.reach(DRAG_THRESHOLD);
                if *started {
                    let mut line = if grab.horizontal() { point.y } else { point.x };
                    // 拖到和隔一段的那段对齐时吸过去，中间的拐弯就收掉了
                    let tolerance = self.reach(ALIGN_TOLERANCE);
                    let guide = grab.guides().into_iter().filter(|guide| (guide - line).abs() <= tolerance).min_by(|a, b| (a - line).abs().total_cmp(&(b - line).abs()));
                    line = guide.unwrap_or(line);
                    let (points, fixed) = grab.moved(line);
                    *index = grab.locate(&points, &fixed, line).unwrap_or(*index);
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        element.set_absolute_points(&points);
                        element.fixed = fixed;
                    }
                }
            }
            Drag::Polyline { id } => {
                let (points, elbow) = self.element(id).map_or((Vec::new(), false), |element| (element.absolute_points(), element.is_elbow()));
                if points.len() >= 2 {
                    // 折线只有起点和终点，中间怎么走是算出来的
                    let anchor = if elbow { points[0] } else { points[points.len() - 2] };
                    let (end, bind) = self.place_end(id, point, anchor, modifiers.shift);
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        let mut points = points;
                        if elbow {
                            points = vec![points[0], end];
                        } else if let Some(last) = points.last_mut() {
                            *last = end;
                        }
                        element.set_absolute_points(&points);
                        element.end_bind = bind;
                    }
                    relink = true;
                }
            }
            Drag::Insert { id, segment, origin } => {
                if (point - *origin).length() >= self.reach(DRAG_THRESHOLD) {
                    if let Some(element) = self.elements.iter_mut().find(|element| element.id == *id) {
                        element.bake_rotation();
                        let mut points = element.absolute_points();
                        points.insert(*segment + 1, point);
                        element.set_absolute_points(&points);
                    }
                    next = Some(Drag::Point { id: id.clone(), index: *segment + 1, tail: false });
                }
            }
            Drag::Marquee { origin, current, base } => {
                *current = point;
                let area = Rect::from_corners(*origin, point);
                let mut selected = base.clone();
                for element in self.elements.iter().filter(|element| element.kind != Kind::Comment && !element.locked) {
                    if area.contains_rect(element.aabb()) && !selected.contains(&element.id) {
                        selected.push(element.id.clone());
                    }
                }
                self.selected = self.with_groups(selected);
            }
            Drag::Erase { ids } => {
                if let Some(id) = self.hit(point).map(|element| element.id.clone())
                    && !ids.contains(&id)
                {
                    ids.push(id);
                }
            }
            Drag::Lasso { points, base } => {
                let far_enough = points.last().is_none_or(|last| (point - *last).length() >= DRAW_SPACING / zoom);
                if far_enough {
                    points.push(point);
                    let mut selected = base.clone();
                    for id in self.lassoed(points) {
                        if !selected.contains(&id) {
                            selected.push(id);
                        }
                    }
                    self.selected = self.with_groups(selected);
                }
            }
            Drag::Text => self.drag_text(point),
        }
        self.drag = next.unwrap_or(drag);
        if let Some(id) = remeasure {
            self.remeasure(&id);
            self.sync_bindings();
        }
        if relink {
            self.sync_bindings();
        }
    }

    pub fn pointer_up(&mut self) {
        // 点着画多段线时松开鼠标不算画完
        if self.placing_line() {
            return;
        }
        self.snap = None;
        self.followers.clear();
        // 正在写字：这次点击只是开始编辑（双击、文字工具、便签）或选字，写完由 commit_text 一起记撤销，
        // 在这里收尾会把开始编辑时存的快照提前用掉，打的字就撤销不了
        if self.editing.is_some() {
            self.drag = Drag::None;
            return;
        }
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::Create { id, .. } => {
                let minimum = self.reach(MIN_CREATE_SIZE);
                let big_enough = self.element(&id).is_some_and(|element| {
                    let bounds = element.bounds();
                    bounds.w.max(bounds.h) >= minimum
                });
                let linear = self.element(&id).is_some_and(|element| element.kind.is_linear());
                if big_enough {
                    self.select_drawn(id);
                } else if linear {
                    // 线和箭头点一下没拖：开始一个点一个点地画，后面那个点先跟着鼠标
                    if let Some(element) = self.element_mut(&id) {
                        element.points = vec![Vec2::default(), Vec2::default()];
                        element.end_bind = None;
                        element.refresh_size();
                    }
                    self.drag = Drag::Polyline { id };
                    return;
                } else {
                    // 只点了一下没有拖动，不留下看不见的元素
                    self.elements.retain(|element| element.id != id);
                }
            }
            Drag::Marquee { origin, current, base } => {
                // 点了一下空处：底下有锁定的元素就选中它，好解锁
                let clicked = base.is_empty() && self.selected.is_empty() && (current - origin).length() < self.reach(DRAG_THRESHOLD);
                if let Some(id) = clicked.then(|| self.locked_at(origin)).flatten().map(|element| element.id.clone()) {
                    self.selected = self.with_groups(vec![id]);
                }
            }
            Drag::Erase { ids } => self.elements.retain(|element| !ids.contains(&element.id)),
            _ => {}
        }
        self.drop_missing_selection();
        self.finish();
    }

    /// Esc：依次放弃正在进行的拖动、退出当前工具、取消选择。
    pub fn escape(&mut self) {
        if self.editing.is_some() {
            self.commit_text();
        } else if self.placing_line() {
            self.finish_line();
        } else if self.cancel_drag() {
        } else if self.tool != Tool::Select {
            self.tool = Tool::Select;
        } else {
            self.selected.clear();
        }
    }

    /// 放弃正在进行的拖动（画了一半的线、拖了一半的元素都回到按下之前）。没有在拖时返回 false。
    pub fn cancel_drag(&mut self) -> bool {
        if self.drag == Drag::None {
            return false;
        }
        self.drag = Drag::None;
        self.snap = None;
        self.followers.clear();
        if let Some(before) = self.before.take() {
            self.elements = before;
        }
        self.drop_missing_selection();
        true
    }
}
