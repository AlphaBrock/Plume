//! 对元素的整体操作：删除、复制粘贴、插入、挪动、调整层级、整份替换。

use std::collections::HashSet;

use crate::whiteboard::codec::file;
use crate::whiteboard::core::model::{Bind, Element, Kind, Rect, Style, Picture, Vec2, vec2};
use crate::whiteboard::render::{extent, footprint, formula};

use super::{DUPLICATE_OFFSET, Drag, Editor, INSERT_GAP, Order, PICTURE_FIT, Tool};

impl Editor {
    /// 把一张图片放到窗口中间的空地上（见 [`Editor::free_spot`]），太大就缩小到合适的大小。
    /// size 是图片本来的宽高。
    pub fn insert_picture(&mut self, picture: Picture, size: (f32, f32), viewport: Vec2) {
        let room = viewport * (PICTURE_FIT / self.camera.zoom);
        let shrink = (room.x / size.0).min(room.y / size.1).min(1.);
        let (width, height) = (size.0 * shrink, size.1 * shrink);
        let center = self.free_spot(vec2(width, height), self.camera.to_scene(viewport * 0.5));
        self.reveal(Rect { x: center.x - width / 2., y: center.y - height / 2., w: width, h: height }, viewport);
        self.change(|editor| {
            let (id, seed) = (editor.new_id(), editor.new_seed());
            let origin = center - vec2(width / 2., height / 2.);
            let mut element = Element::new(Kind::Image, id.clone(), seed, Style::default(), origin);
            (element.width, element.height) = (width, height);
            element.picture = Some(picture);
            editor.elements.push(element);
            editor.selected = vec![id];
        });
        self.tool = Tool::Select;
    }

    // ---- 公式 ----

    /// 把一条公式放到窗口中间的空地上。写错了返回出错说明，画布不变。
    pub fn insert_formula(&mut self, tex: &str, viewport: Vec2) -> Result<(), String> {
        let style = Style { opacity: 100, ..self.style };
        let formula = formula::element("formula".into(), 1, tex, style)?;
        self.insert_in_view(vec![formula], viewport);
        Ok(())
    }

    /// 换掉一条公式的源码，字号、颜色、中心不变；围着它的形状装不下时撑大，中心也不变。
    pub fn set_formula(&mut self, id: &str, tex: &str) -> Result<(), String> {
        let Some(mut changed) = self.element(id).filter(|element| !element.locked).cloned() else {
            return Ok(());
        };
        let size = formula::font_size(&changed).unwrap_or(changed.style.font_size);
        let host = formula::host(&changed, &self.elements).map(|host| host.id.clone());
        formula::set(&mut changed, tex, size)?;
        self.change(|editor| {
            if let Some(host) = host.and_then(|host| editor.element_mut(&host)) {
                let (center, room) = (host.center(), formula::room(host.kind, vec2(changed.width, changed.height)));
                (host.width, host.height) = (host.width.max(room.x), host.height.max(room.y));
                (host.x, host.y) = (center.x - host.width / 2., center.y - host.height / 2.);
            }
            if let Some(element) = editor.element_mut(&changed.id) {
                *element = changed;
            }
        });
        Ok(())
    }

    /// 双击 `screen` 这个位置要改的公式：点在公式上，或者点在放着公式的形状里。
    pub fn formula_at(&self, screen: Vec2) -> Option<&Element> {
        let point = self.camera.to_scene(screen);
        if !self.selects() {
            return None;
        }
        let hit = self.hit(point).or_else(|| {
            self.elements.iter().rev().find(|element| element.kind.is_shape() && !element.locked && element.encloses(point))
        })?;
        let found = if formula::source(hit).is_some() { Some(hit) } else { formula::inside(hit, &self.elements) };
        found.filter(|element| !element.locked)
    }

    /// 选中的东西里只有一条公式时是它：按 Enter 改。
    pub fn selected_formula(&self) -> Option<&Element> {
        let mut formulas = self.selected_elements().filter(|element| formula::source(element).is_some() && !element.locked);
        formulas.next().filter(|_| formulas.next().is_none())
    }

    // ---- 对选中元素的操作 ----

    pub fn delete_selected(&mut self) {
        self.change(|editor| {
            let doomed = editor.movable_ids();
            editor.elements.retain(|element| !doomed.contains(&element.id));
            editor.drop_missing_selection();
        });
    }

    /// 放进新元素并选中。和画布上的重名时 id 换成新的，没重名的照旧；它们之间的连接和画框关系保留，
    /// 指向外面的断开。返回换过的 id：（原来的，新的）。
    fn insert_copies(&mut self, copies: Vec<Element>, offset: Vec2) -> Vec<(String, String)> {
        self.selected.clear();
        let taken: HashSet<String> = self.elements.iter().map(|element| element.id.clone()).collect();
        let fresh = |editor: &mut Self, id: &String, used: bool| (id.clone(), if used { editor.new_id() } else { id.clone() });
        let renamed: Vec<(String, String)> = copies.iter().map(|copy| fresh(self, &copy.id, taken.contains(&copy.id))).collect();
        let rename = |id: &str| renamed.iter().find(|(old, _)| old == id).map(|(_, new)| new.clone());
        // 编组重名时也换成新的：复制出来的是另一组，不会和原来的连在一起
        let grouped: HashSet<String> = self.elements.iter().flat_map(|element| element.groups.iter().cloned()).collect();
        let mut regrouped: Vec<(String, String)> = Vec::new();
        for group in copies.iter().flat_map(|copy| copy.groups.iter()) {
            if !regrouped.iter().any(|(old, _)| old == group) {
                regrouped.push(fresh(self, group, grouped.contains(group)));
            }
        }
        for mut copy in copies {
            let Some(id) = rename(&copy.id) else {
                continue;
            };
            copy.id = id;
            copy.seed = self.new_seed();
            copy.translate(offset);
            copy.frame = copy.frame.as_deref().and_then(rename);
            for group in &mut copy.groups {
                if let Some((_, new)) = regrouped.iter().find(|(old, _)| old == group) {
                    *group = new.clone();
                }
            }
            for bind in [&mut copy.start_bind, &mut copy.end_bind] {
                *bind = bind.take().and_then(|bind| Some(Bind { id: rename(&bind.id)?, ratio: bind.ratio }));
            }
            copy.on = copy.on.take().and_then(|on| Some(Bind { id: rename(&on.id)?, ratio: on.ratio }));
            // 画框里的元素跟着画框走，不单独选中，否则移动时会被算两次
            if copy.frame.is_none() {
                self.selected.push(copy.id.clone());
            }
            self.elements.push(copy);
        }
        renamed.into_iter().filter(|(old, new)| old != new).collect()
    }

    fn grouped_elements(&self) -> Vec<Element> {
        let ids = self.grouped_ids();
        self.elements.iter().filter(|element| ids.contains(&element.id)).cloned().collect()
    }

    pub fn duplicate_selected(&mut self) {
        self.change(|editor| {
            let mut copies = editor.grouped_elements();
            // 复制出来是要挪开、要改的，不锁
            copies.iter_mut().for_each(|copy| copy.locked = false);
            editor.insert_copies(copies, vec2(DUPLICATE_OFFSET, DUPLICATE_OFFSET));
        });
    }

    /// 把一组新元素（导入的图表、文件）放到窗口中间的空地上（见 [`Editor::free_spot`]），
    /// 不在视野里就把视图移过去。viewport 是画布区域的大小（屏幕像素）。返回和画布上重名、换过的 id。
    pub fn insert_in_view(&mut self, elements: Vec<Element>, viewport: Vec2) -> Vec<(String, String)> {
        let Some(area) = extent(elements.iter()) else {
            return Vec::new();
        };
        let target = self.free_spot(vec2(area.w, area.h), self.camera.to_scene(viewport * 0.5));
        let offset = target - area.center();
        self.reveal(Rect { x: area.x + offset.x, y: area.y + offset.y, ..area }, viewport);
        let mut renamed = Vec::new();
        self.change(|editor| renamed = editor.insert_copies(elements, offset));
        self.tool = Tool::Select;
        renamed
    }

    // ---- AI 的修改 ----

    /// 用户正拖着东西、画着线、写着字，这时不能从外面改画布。平移画布不算。
    pub fn is_busy(&self) -> bool {
        !matches!(self.drag, Drag::None | Drag::Pan { .. }) || self.editing.is_some() || self.adjusting
    }

    /// 从外面改画布，整个算一步撤销；出错时画布不变。
    pub fn revise<T>(&mut self, action: impl FnOnce(&mut Self) -> Result<T, String>) -> Result<T, String> {
        self.settle();
        self.begin();
        let done = action(self);
        if done.is_err()
            && let Some(before) = self.before.take()
        {
            self.elements = before;
        }
        self.drop_missing_selection();
        self.finish();
        done
    }

    /// 放一块 size 大小的新内容的中心：wanted（一般是视口中心）放得下、不压着已有的东西就放那里；
    /// 否则在已有内容的上下左右找紧挨着的位置（和旁边的内容对齐，留出 [`INSERT_GAP`]），
    /// 取不压东西、离 wanted 最近的。最外面一圈总是空的，一定找得到。评论标记不算占地方。
    ///
    /// 挨得近的元素（一张图的节点和连着它们的箭头）合成一整块算：图里节点之间的空隙不能塞别的东西，
    /// 否则两张图虽然元素各不相压，看起来还是搅在一起。
    pub fn free_spot(&self, size: Vec2, wanted: Vec2) -> Vec2 {
        let near = |a: Rect, b: Rect| a.expanded(INSERT_GAP / 2. - 1.).intersects(b.expanded(INSERT_GAP / 2. - 1.));
        let mut clusters: Vec<Rect> = Vec::new();
        for element in self.elements.iter().filter(|element| element.kind != Kind::Comment) {
            let mut merged = footprint(element);
            // 合大以后可能又碰到别的块，一直合到不再变
            loop {
                let count = clusters.len();
                clusters.retain(|cluster| {
                    let touches = near(*cluster, merged);
                    if touches {
                        merged = merged.union(*cluster);
                    }
                    !touches
                });
                if clusters.len() == count {
                    break;
                }
            }
            clusters.push(merged);
        }
        let taken: Vec<Rect> = clusters.into_iter().map(|cluster| cluster.expanded(INSERT_GAP)).collect();
        let (half_w, half_h) = (size.x / 2., size.y / 2.);
        // 候选位置正好贴着间距的边；边挨边不算压着，缩一点再比，免得浮点误差把它们全排除掉
        let fits = |center: Vec2| {
            let spot = Rect { x: center.x - half_w, y: center.y - half_h, w: size.x, h: size.y }.expanded(-0.5);
            !taken.iter().any(|other| other.intersects(spot))
        };
        if fits(wanted) {
            return wanted;
        }
        let mut candidates = Vec::with_capacity(taken.len() * 8 + 4);
        for o in &taken {
            // 紧挨着右边、左边、下边、上边：和 wanted 对齐，或者和这个元素本身（不算间距）的上边、左边对齐
            let (right, left) = (o.right() + half_w, o.x - half_w);
            let (below, above) = (o.bottom() + half_h, o.y - half_h);
            let (top, side) = (o.y + INSERT_GAP + half_h, o.x + INSERT_GAP + half_w);
            candidates.extend([
                vec2(right, wanted.y),
                vec2(left, wanted.y),
                vec2(wanted.x, below),
                vec2(wanted.x, above),
                vec2(right, top),
                vec2(left, top),
                vec2(side, below),
                vec2(side, above),
            ]);
        }
        let fallback = taken.iter().copied().reduce(Rect::union).map_or(wanted, |all| vec2(all.right() + half_w, all.y + half_h));
        candidates
            .into_iter()
            .filter(|center| fits(*center))
            .min_by(|a, b| (*a - wanted).length().total_cmp(&(*b - wanted).length()))
            .unwrap_or(fallback)
    }

    pub fn nudge(&mut self, delta: Vec2) {
        self.change(|editor| {
            let moving = editor.movable_ids();
            editor.detach(&moving);
            for element in editor.elements.iter_mut().filter(|element| moving.contains(&element.id)) {
                element.translate(delta);
            }
        });
    }

    pub fn reorder(&mut self, order: Order) {
        self.change(|editor| {
            let selected = editor.selected.clone();
            let chosen = |element: &Element| selected.contains(&element.id);
            let elements = &mut editor.elements;
            match order {
                // 稳定排序：选中的整体移到最上或最下，各自的先后不变
                Order::Front => elements.sort_by_key(|element| chosen(element)),
                Order::Back => elements.sort_by_key(|element| !chosen(element)),
                Order::Forward => {
                    for index in (0..elements.len().saturating_sub(1)).rev() {
                        if chosen(&elements[index]) && !chosen(&elements[index + 1]) {
                            elements.swap(index, index + 1);
                        }
                    }
                }
                Order::Backward => {
                    for index in 1..elements.len() {
                        if chosen(&elements[index]) && !chosen(&elements[index - 1]) {
                            elements.swap(index, index - 1);
                        }
                    }
                }
            }
        });
    }

    /// 选中元素的剪贴板内容，没有选中时返回 None。
    pub fn copy(&self) -> Option<String> {
        let copied = self.grouped_elements();
        (!copied.is_empty()).then(|| file::to_clipboard(&copied, self.measure))
    }

    /// 粘贴到鼠标所在位置。内容是画布元素就还原成元素，否则当作一段文字。
    pub fn paste(&mut self, content: &str) {
        let target = self.pointer;
        if let Some(mut copies) = file::from_clipboard(content) {
            copies.iter_mut().for_each(|copy| copy.locked = false);
            let Some(area) = extent(copies.iter()) else {
                return;
            };
            self.change(|editor| {
                editor.insert_copies(copies, target - area.center());
            });
        } else if !content.trim().is_empty() {
            let content = content.replace("\r\n", "\n");
            self.change(|editor| {
                let (id, seed) = (editor.new_id(), editor.new_seed());
                let mut element = Element::new(Kind::Text, id.clone(), seed, editor.style, target);
                element.text = content.trim_end().to_string();
                editor.elements.push(element);
                editor.remeasure(&id);
                editor.selected = vec![id];
            });
        }
        self.tool = Tool::Select;
    }

    pub fn clear(&mut self) {
        self.change(|editor| {
            editor.elements.clear();
            editor.selected.clear();
        });
    }

    /// 启动时恢复上次的画布，不进撤销记录。连线和画框归属先整理一遍，之后点一下不会多出一步撤销。
    pub fn restore(&mut self, elements: Vec<Element>) {
        self.elements = elements;
        self.sync_bindings();
        self.refresh_frames();
        self.settle_pins();
    }

    /// 打开文件：替换全部内容，可以撤销。
    pub fn replace_all(&mut self, elements: Vec<Element>) {
        self.change(|editor| {
            editor.elements = elements;
            editor.selected.clear();
        });
        self.tool = Tool::Select;
    }
}
