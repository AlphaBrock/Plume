//! 流程图的布局：节点分层排列，子图当成一个整体，连线走横平竖直的折线。
//! 这里只算位置，不认识 Mermaid，也不认识画布元素。
//!
//! 内部统一按“从上往下”计算：cross 是一层之内排开的方向，main 是层与层推进的方向，
//! 最后按图的方向换成 x、y。

use std::cmp::Ordering;
use std::collections::HashMap;

use crate::whiteboard::core::model::{Rect, Vec2, vec2};

/// 同一层里相邻两个节点的间距
const NODE_GAP: f32 = 36.;
/// 长连线经过中间层时占的宽度和它两边的间距
const PASS_WIDTH: f32 = 8.;
const PASS_GAP: f32 = 18.;
/// 层与层的间距，中间有很多横向走线时加宽
const RANK_GAP: f32 = 56.;
/// 有字的连线：层和层之间除了字的高度，上下再留这么多，线能拐个弯再进节点
const LABEL_SPACE: f32 = 40.;
const TRACK_STEP: f32 = 10.;
const TRACK_MARGIN: f32 = 16.;
/// 子图边框到里面内容的距离
const GROUP_PADDING: f32 = 28.;
/// 一个节点同一侧有多条连线时，接入点之间的距离
const PORT_STEP: f32 = 22.;
/// 接入点最多占节点这一侧的比例
const PORT_SPREAD: f32 = 0.75;
/// 并排两条线上的字之间至少隔这么远；线上有字时接入点可以排到离节点的角这么近
const LABEL_GAP: f32 = 12.;
const PORT_EDGE: f32 = 10.;
/// 两头的接入点差得很少时拉成一条直线
const STRAIGHTEN: f32 = 10.;
const ORDER_SWEEPS: usize = 8;
const ALIGN_SWEEPS: usize = 8;
const LOOP_REACH: f32 = 28.;
const LOOP_SPAN: f32 = 10.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Down,
    Up,
    Right,
    Left,
}

/// 连线的一头：节点，或者整个子图。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum End {
    Node(usize),
    Group(usize),
}

pub struct Node {
    pub size: Vec2,
    /// 直接所在的子图
    pub group: Option<usize>,
}

pub struct Graph {
    pub nodes: Vec<Node>,
    /// 每个子图的上一级子图
    pub groups: Vec<Option<usize>>,
    pub edges: Vec<(End, End)>,
    /// 两头都有箭头的连线（和 edges 一一对应，少了的算没有）：表示平级的关系，
    /// 终点已经有单向的线连进来时不拿它来分层，两头可能排在同一层
    pub peers: Vec<bool>,
    pub direction: Direction,
    /// 连线拐进节点之前至少走多长的直线，给两头的标记留地方。0 用默认的间距
    pub margin: f32,
    /// 连线上最高的那段字有多高。层和层之间至少留出这么高再加上下的空，字不压在节点上
    pub label_room: f32,
    /// 每条连线上的字在 cross 方向占多宽（上下排时是字宽，左右排时是字高），和 edges 一一对应，
    /// 少了的算没有字。同一侧并排的线按它拉开接入点，两条线上的字不叠在一起
    pub labels: Vec<f32>,
}

#[derive(Debug, Default)]
pub struct Placed {
    pub nodes: Vec<Rect>,
    pub groups: Vec<Rect>,
    /// 每条连线从起点到终点经过的点。画不出来的连线（比如子图连到自己里面的节点、
    /// 两头排在同一层的平级连线）是空的，调用的人自己找路。
    pub edges: Vec<Vec<Vec2>>,
}

/// cross、main 方向上的一个矩形。
#[derive(Clone, Copy, Debug, Default)]
struct Span {
    c: f32,
    m: f32,
    cw: f32,
    mh: f32,
}

impl Span {
    fn center(&self) -> f32 {
        self.c + self.cw / 2.
    }
}

/// 一条连线在它所在那一级里的走法。
struct Route {
    edge: usize,
    /// 为了分层把方向反过来了（图里有环）
    reversed: bool,
    from_rank: usize,
    /// 经过的中间层上的位置（cross 方向的中心），相对这一级的内容区
    passes: Vec<f32>,
}

/// 一个容器（整张图或一个子图）里面的排列，坐标相对它的内容区左上角。
#[derive(Default)]
struct Level {
    items: Vec<End>,
    boxes: Vec<Span>,
    size: (f32, f32),
    /// 每一层在 main 方向上的起止
    bands: Vec<(f32, f32)>,
    routes: Vec<Route>,
}

pub fn layout(graph: &Graph) -> Placed {
    let margin = TRACK_MARGIN.max(graph.margin);
    let group_count = graph.groups.len();
    let root = group_count;
    let container_of = |end: End| match end {
        End::Node(index) => graph.nodes[index].group.unwrap_or(root),
        End::Group(index) => graph.groups[index].unwrap_or(root),
    };
    // 从里到外：每一级容器，以及在那一级里代表这一头的东西
    let chain = |end: End| {
        let mut steps = vec![(container_of(end), end)];
        while let Some(&(container, _)) = steps.last() {
            if container == root || steps.len() > group_count + 1 {
                break;
            }
            steps.push((container_of(End::Group(container)), End::Group(container)));
        }
        steps
    };

    // 每个容器里直接放着的东西，按在图里第一次出现的先后排
    let mut first_node = vec![usize::MAX; group_count];
    for (index, node) in graph.nodes.iter().enumerate() {
        for (container, _) in chain(End::Node(index)) {
            if container != root && node.group.is_some() {
                first_node[container] = first_node[container].min(index);
            }
        }
    }
    let mut children: Vec<Vec<End>> = vec![Vec::new(); group_count + 1];
    for index in 0..graph.nodes.len() {
        children[container_of(End::Node(index))].push(End::Node(index));
    }
    for index in 0..group_count {
        children[container_of(End::Group(index))].push(End::Group(index));
    }
    for items in &mut children {
        items.sort_by_key(|item| match item {
            End::Node(index) => (*index, 0),
            End::Group(index) => (first_node[*index], 1),
        });
    }

    // 每条连线归到两头第一次分开的那一级
    let mut level_edges: Vec<Vec<(End, End, usize)>> = vec![Vec::new(); group_count + 1];
    for (index, (from, to)) in graph.edges.iter().enumerate() {
        let (from_chain, to_chain) = (chain(*from), chain(*to));
        let shared = from_chain.iter().find_map(|(container, from_item)| {
            let (_, to_item) = to_chain.iter().find(|(other, _)| other == container)?;
            (from_item != to_item).then_some((*container, *from_item, *to_item))
        });
        if let Some((container, from_item, to_item)) = shared {
            level_edges[container].push((from_item, to_item, index));
        }
    }

    // 先排最里面的子图，知道它多大以后才能排外面一级
    let depth = |container: usize| chain(End::Group(container)).len();
    let mut order: Vec<usize> = (0..group_count).collect();
    order.sort_by_key(|container| std::cmp::Reverse(depth(*container)));
    order.push(root);
    let cross_main = |size: Vec2| match graph.direction {
        Direction::Down | Direction::Up => (size.x, size.y),
        Direction::Right | Direction::Left => (size.y, size.x),
    };
    let mut levels: Vec<Level> = (0..=group_count).map(|_| Level::default()).collect();
    for container in order {
        let sizes: Vec<(f32, f32)> = children[container]
            .iter()
            .map(|item| match item {
                End::Node(index) => cross_main(graph.nodes[*index].size),
                End::Group(index) => {
                    let (cross, main) = levels[*index].size;
                    (cross + GROUP_PADDING * 2., main + GROUP_PADDING * 2.)
                }
            })
            .collect();
        levels[container] = arrange(&children[container], &sizes, &level_edges[container], &graph.peers, margin, graph.label_room);
    }

    // 从外到里换成整张图里的位置
    let mut origins = vec![(0f32, 0f32); group_count + 1];
    let mut node_spans = vec![Span::default(); graph.nodes.len()];
    let mut group_spans = vec![Span::default(); group_count];
    let mut pending = vec![root];
    while let Some(container) = pending.pop() {
        let (origin_c, origin_m) = origins[container];
        for (item, span) in levels[container].items.iter().zip(&levels[container].boxes) {
            let placed = Span {
                c: span.c + origin_c,
                m: span.m + origin_m,
                ..*span
            };
            match item {
                End::Node(index) => node_spans[*index] = placed,
                End::Group(index) => {
                    group_spans[*index] = placed;
                    origins[*index] = (placed.c + GROUP_PADDING, placed.m + GROUP_PADDING);
                    pending.push(*index);
                }
            }
        }
    }
    let span_of = |end: End| match end {
        End::Node(index) => node_spans[index],
        End::Group(index) => group_spans[index],
    };

    // ---- 连线 ----
    struct Wire {
        edge: usize,
        reversed: bool,
        upper: End,
        lower: End,
        container: usize,
        from_rank: usize,
        /// 依次经过的位置：上面那头的接入点、中间层、下面那头的接入点
        stops: Vec<f32>,
    }
    let mut wires: Vec<Wire> = Vec::new();
    for (container, level) in levels.iter().enumerate() {
        for route in &level.routes {
            let (from, to) = graph.edges[route.edge];
            let (upper, lower) = if route.reversed { (to, from) } else { (from, to) };
            let mut stops = vec![span_of(upper).center()];
            stops.extend(route.passes.iter().map(|pass| pass + origins[container].0));
            stops.push(span_of(lower).center());
            wires.push(Wire {
                edge: route.edge,
                reversed: route.reversed,
                upper,
                lower,
                container,
                from_rank: route.from_rank,
                stops,
            });
        }
    }
    // 同一侧的多条连线把接入点排开，按对面的位置排序，线之间不交叉
    let mut below: HashMap<End, Vec<usize>> = HashMap::new();
    let mut above: HashMap<End, Vec<usize>> = HashMap::new();
    for (index, wire) in wires.iter().enumerate() {
        below.entry(wire.upper).or_default().push(index);
        above.entry(wire.lower).or_default().push(index);
    }
    let fan_out: Vec<usize> = wires.iter().map(|wire| below[&wire.upper].len()).collect();
    let fan_in: Vec<usize> = wires.iter().map(|wire| above[&wire.lower].len()).collect();
    let mut spread = |sides: HashMap<End, Vec<usize>>, upper_side: bool| {
        for (end, mut attached) in sides {
            let span = span_of(end);
            let facing = |index: usize| {
                let stops = &wires[index].stops;
                if upper_side { stops[1] } else { stops[stops.len() - 2] }
            };
            attached.sort_by(|a, b| facing(*a).total_cmp(&facing(*b)).then(a.cmp(b)));
            let count = attached.len() as f32;
            // 同样两个节点之间并排的几条线（来回两条、并排的关系）上有字：接入点至少隔开两段字宽的一半，
            // 节点这一侧放得下就不叠。连到不同节点的线各自拐弯，字写在弯上，不用拉开；
            // 菱形底下拉得太开，线头会离开菱形的边
            let label = |index: usize| graph.labels.get(wires[index].edge).copied().unwrap_or(0.);
            let same_ends = |a: usize, b: usize| wires[a].upper == wires[b].upper && wires[a].lower == wires[b].lower;
            let need = attached
                .windows(2)
                .filter(|pair| same_ends(pair[0], pair[1]))
                .map(|pair| (label(pair[0]), label(pair[1])))
                .filter(|(a, b)| *a > 0. || *b > 0.)
                .map(|(a, b)| (a + b) / 2. + LABEL_GAP)
                .fold(0., f32::max);
            let room = span.cw * PORT_SPREAD / count;
            let room = if need > 0. && count > 1. { room.max((span.cw - PORT_EDGE * 2.) / (count - 1.)) } else { room };
            // 两头要放标记、数量的图（ER 图、类图）接入点也拉开一些，标记和字不挤在一起
            let step = PORT_STEP.max(graph.margin).max(need).min(room);
            for (position, index) in attached.into_iter().enumerate() {
                let port = span.center() + (position as f32 - (count - 1.) / 2.) * step;
                let stops = &mut wires[index].stops;
                let slot = if upper_side { 0 } else { stops.len() - 1 };
                stops[slot] = port;
            }
        }
    };
    spread(below, true);
    spread(above, false);
    for wire in &mut wires {
        if wire.stops.len() == 2 && (wire.stops[0] - wire.stops[1]).abs() < STRAIGHTEN {
            let middle = (wire.stops[0] + wire.stops[1]) / 2.;
            wire.stops = vec![middle, middle];
        }
    }
    // 两层之间的横向走线各占一条道。从同一个节点散开的线，走得远的靠近起点；
    // 汇到同一个节点的线，走得远的靠近终点。这样它们互相不穿过。
    let mut gaps: HashMap<(usize, usize), Vec<(usize, usize)>> = HashMap::new();
    for (index, wire) in wires.iter().enumerate() {
        for hop in 0..wire.stops.len() - 1 {
            if (wire.stops[hop] - wire.stops[hop + 1]).abs() > 0.5 {
                gaps.entry((wire.container, wire.from_rank + hop)).or_default().push((index, hop));
            }
        }
    }
    let mut tracks: HashMap<(usize, usize), f32> = HashMap::new();
    for ((container, rank), mut jogs) in gaps {
        let reach = |&(index, hop): &(usize, usize)| (wires[index].stops[hop] - wires[index].stops[hop + 1]).abs();
        let spreading = |&(index, hop): &(usize, usize)| hop == 0 && fan_out[index] > 1 && fan_out[index] >= fan_in[index];
        jogs.sort_by(|a, b| {
            let key = |jog: &(usize, usize)| if spreading(jog) { (0, -reach(jog)) } else { (1, reach(jog)) };
            let (first, second) = (key(a), key(b));
            first.0.cmp(&second.0).then(first.1.total_cmp(&second.1)).then(a.cmp(b))
        });
        let bands = &levels[container].bands;
        let (start, end) = (bands[rank].1 + origins[container].1, bands[rank + 1].0 + origins[container].1);
        let count = jogs.len() as f32;
        let step = if count > 1. { TRACK_STEP.min((end - start - margin * 2.).max(0.) / (count - 1.)) } else { 0. };
        let first = (start + end) / 2. - step * (count - 1.) / 2.;
        for (position, jog) in jogs.into_iter().enumerate() {
            tracks.insert(jog, first + step * position as f32);
        }
    }

    let total_main = levels[root].size.1;
    let to_point = |c: f32, m: f32| match graph.direction {
        Direction::Down => vec2(c, m),
        Direction::Up => vec2(c, total_main - m),
        Direction::Right => vec2(m, c),
        Direction::Left => vec2(total_main - m, c),
    };
    let to_rect = |span: Span| {
        let (a, b) = (to_point(span.c, span.m), to_point(span.c + span.cw, span.m + span.mh));
        Rect::from_corners(a, b)
    };
    let mut placed = Placed {
        nodes: node_spans.iter().map(|span| to_rect(*span)).collect(),
        groups: group_spans.iter().map(|span| to_rect(*span)).collect(),
        edges: vec![Vec::new(); graph.edges.len()],
    };
    for (index, wire) in wires.iter().enumerate() {
        let (upper, lower) = (span_of(wire.upper), span_of(wire.lower));
        let mut points = vec![to_point(wire.stops[0], upper.m + upper.mh)];
        for hop in 0..wire.stops.len() - 1 {
            if let Some(track) = tracks.get(&(index, hop)) {
                points.push(to_point(wire.stops[hop], *track));
                points.push(to_point(wire.stops[hop + 1], *track));
            }
        }
        points.push(to_point(wire.stops[wire.stops.len() - 1], lower.m));
        if wire.reversed {
            points.reverse();
        }
        placed.edges[wire.edge] = points;
    }
    // 自己连自己：在右边绕一个小圈
    for (index, (from, to)) in graph.edges.iter().enumerate() {
        if let (End::Node(node), true) = (from, from == to) {
            let rect = placed.nodes[*node];
            let (right, middle) = (rect.x + rect.w, rect.y + rect.h / 2.);
            placed.edges[index] = vec![
                vec2(right, middle - LOOP_SPAN),
                vec2(right + LOOP_REACH, middle - LOOP_SPAN),
                vec2(right + LOOP_REACH, middle + LOOP_SPAN),
                vec2(right, middle + LOOP_SPAN),
            ];
        }
    }
    placed
}

/// 排一个容器里的东西。sizes 是每样东西在 cross、main 方向上的大小。
fn arrange(items: &[End], sizes: &[(f32, f32)], edges: &[(End, End, usize)], peers: &[bool], margin: f32, label_room: f32) -> Level {
    let count = items.len();
    if count == 0 {
        return Level::default();
    }
    let index_of: HashMap<End, usize> = items.iter().enumerate().map(|(index, item)| (*item, index)).collect();
    let links: Vec<(usize, usize, usize)> = edges
        .iter()
        .filter_map(|(from, to, edge)| Some((*index_of.get(from)?, *index_of.get(to)?, *edge)))
        .collect();

    // 平级的连线：终点已经有单向的线从别处连进来，就不拿它来分层。
    // 比如两个中心都由入口分出来，中心之间的双向连线不该把一个中心压到另一个下面
    let peer = |edge: usize| peers.get(edge).copied().unwrap_or(false);
    let one_way_in: Vec<bool> =
        (0..count).map(|item| links.iter().any(|(from, to, edge)| *to == item && *from != item && !peer(*edge))).collect();
    let ranking: Vec<bool> = links.iter().map(|(_, to, edge)| !(peer(*edge) && one_way_in[*to])).collect();

    // 有环时把回头的连线反过来看，分层才排得下去
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (position, (from, _, _)) in links.iter().enumerate() {
        if ranking[position] {
            outgoing[*from].push(position);
        }
    }
    let mut reversed = vec![false; links.len()];
    let mut state = vec![0u8; count];
    for start in 0..count {
        if state[start] != 0 {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        state[start] = 1;
        while let Some((item, next)) = stack.last_mut() {
            let Some(&position) = outgoing[*item].get(*next) else {
                state[*item] = 2;
                stack.pop();
                continue;
            };
            *next += 1;
            let target = links[position].1;
            match state[target] {
                0 => {
                    state[target] = 1;
                    stack.push((target, 0));
                }
                1 => reversed[position] = true,
                _ => {}
            }
        }
    }
    let directed: Vec<(usize, usize)> = links
        .iter()
        .zip(&reversed)
        .zip(&ranking)
        .filter(|(_, ranking)| **ranking)
        .map(|(((from, to, _), reversed), _)| if *reversed { (*to, *from) } else { (*from, *to) })
        .collect();

    // 分层：每样东西排在它所有上游的下一层
    let mut rank = vec![0usize; count];
    for _ in 0..count {
        let mut changed = false;
        for (from, to) in &directed {
            if rank[*to] < rank[*from] + 1 {
                rank[*to] = rank[*from] + 1;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // 没有上游的往下靠，紧挨着它的下游
    for item in 0..count {
        let has_upstream = directed.iter().any(|(_, to)| *to == item);
        let nearest = directed.iter().filter(|(from, _)| *from == item).map(|(_, to)| rank[*to]).min();
        if let (false, Some(nearest)) = (has_upstream, nearest) {
            rank[item] = nearest - 1;
        }
    }
    let rank_count = rank.iter().max().map_or(1, |highest| highest + 1);
    // 要在这一级走线的连线：上面那头、下面那头、是不是反着画。
    // 没拿来分层的按排好的层定方向，两头在同一层的这里不走
    let routed: Vec<(usize, (usize, usize), bool)> = links
        .iter()
        .enumerate()
        .filter_map(|(position, (from, to, _))| {
            if ranking[position] {
                let pair = if reversed[position] { (*to, *from) } else { (*from, *to) };
                return Some((position, pair, reversed[position]));
            }
            match rank[*from].cmp(&rank[*to]) {
                Ordering::Less => Some((position, (*from, *to), false)),
                Ordering::Greater => Some((position, (*to, *from), true)),
                Ordering::Equal => None,
            }
        })
        .collect();

    // 跨过好几层的连线，在每个中间层占一个位置
    let mut slot_rank = rank.clone();
    let mut slot_width: Vec<f32> = sizes.iter().map(|size| size.0).collect();
    let mut joins: Vec<(usize, usize)> = Vec::new();
    let mut chains: Vec<Vec<usize>> = Vec::new();
    for (_, (from, to), _) in &routed {
        let mut passes = Vec::new();
        let mut previous = *from;
        for between in rank[*from] + 1..rank[*to] {
            let slot = slot_rank.len();
            slot_rank.push(between);
            slot_width.push(PASS_WIDTH);
            joins.push((previous, slot));
            passes.push(slot);
            previous = slot;
        }
        joins.push((previous, *to));
        chains.push(passes);
    }
    let slot_count = slot_rank.len();
    let is_pass = |slot: usize| slot >= count;
    let mut upward: Vec<Vec<usize>> = vec![Vec::new(); slot_count];
    let mut downward: Vec<Vec<usize>> = vec![Vec::new(); slot_count];
    for (upper, lower) in &joins {
        downward[*upper].push(*lower);
        upward[*lower].push(*upper);
    }

    // 每层里的先后：反复按相邻层的平均位置排，留下交叉最少的一次
    let mut rows: Vec<Vec<usize>> = vec![Vec::new(); rank_count];
    for slot in 0..slot_count {
        rows[slot_rank[slot]].push(slot);
    }
    let positions = |rows: &[Vec<usize>]| {
        let mut position = vec![0usize; slot_count];
        for row in rows {
            for (index, slot) in row.iter().enumerate() {
                position[*slot] = index;
            }
        }
        position
    };
    let crossings = |rows: &[Vec<usize>]| {
        let position = positions(rows);
        let mut total = 0;
        for (index, first) in joins.iter().enumerate() {
            for second in &joins[index + 1..] {
                if slot_rank[first.0] != slot_rank[second.0] {
                    continue;
                }
                let upper = position[first.0].cmp(&position[second.0]);
                let lower = position[first.1].cmp(&position[second.1]);
                if upper != lower && upper.is_ne() && lower.is_ne() {
                    total += 1;
                }
            }
        }
        total
    };
    let mut best = (crossings(&rows), rows.clone());
    for sweep in 0..ORDER_SWEEPS {
        let down = sweep % 2 == 0;
        let sequence: Vec<usize> = if down { (1..rank_count).collect() } else { (0..rank_count.saturating_sub(1)).rev().collect() };
        for row in sequence {
            let position = positions(&rows);
            let weight = |slot: usize| {
                let neighbours = if down { &upward[slot] } else { &downward[slot] };
                if neighbours.is_empty() {
                    position[slot] as f32
                } else {
                    neighbours.iter().map(|other| position[*other] as f32).sum::<f32>() / neighbours.len() as f32
                }
            };
            rows[row].sort_by(|a, b| weight(*a).total_cmp(&weight(*b)));
        }
        let found = crossings(&rows);
        if found < best.0 {
            best = (found, rows.clone());
        }
        if best.0 == 0 {
            break;
        }
    }
    let rows = best.1;

    // cross 方向的位置：先各层挨着排开，再反复把每样东西往它连着的东西那边拉，先后和间距不变
    let gap = |a: usize, b: usize| if is_pass(a) && is_pass(b) { PASS_GAP } else if is_pass(a) || is_pass(b) { (NODE_GAP + PASS_GAP) / 2. } else { NODE_GAP };
    let mut center = vec![0f32; slot_count];
    for row in &rows {
        let mut cursor = 0.;
        for (index, slot) in row.iter().enumerate() {
            if index > 0 {
                cursor += gap(row[index - 1], *slot);
            }
            center[*slot] = cursor + slot_width[*slot] / 2.;
            cursor += slot_width[*slot];
        }
        let shift = cursor / 2.;
        for slot in row {
            center[*slot] -= shift;
        }
    }
    let settle = |row: &[usize], wanted: &[f32], center: &mut [f32]| {
        let apart = |a: usize, b: usize| slot_width[a] / 2. + gap(a, b) + slot_width[b] / 2.;
        let mut pushed_right: Vec<f32> = Vec::with_capacity(row.len());
        for (index, slot) in row.iter().enumerate() {
            let least = if index > 0 { pushed_right[index - 1] + apart(row[index - 1], *slot) } else { f32::MIN };
            pushed_right.push(wanted[index].max(least));
        }
        let mut pushed_left = vec![0f32; row.len()];
        for (index, slot) in row.iter().enumerate().rev() {
            let most = if index + 1 < row.len() { pushed_left[index + 1] - apart(*slot, row[index + 1]) } else { f32::MAX };
            pushed_left[index] = wanted[index].min(most);
        }
        for (index, slot) in row.iter().enumerate() {
            center[*slot] = (pushed_right[index] + pushed_left[index]) / 2.;
        }
    };
    for sweep in 0..ALIGN_SWEEPS {
        // 最后一轮上下两边一起看
        let both = sweep + 1 == ALIGN_SWEEPS;
        let down = sweep % 2 == 0;
        let sequence: Vec<usize> = if down { (0..rank_count).collect() } else { (0..rank_count).rev().collect() };
        for row in sequence {
            let wanted: Vec<f32> = rows[row]
                .iter()
                .map(|slot| {
                    let mut neighbours: Vec<usize> = Vec::new();
                    if down || both {
                        neighbours.extend(&upward[*slot]);
                    }
                    if !down || both {
                        neighbours.extend(&downward[*slot]);
                    }
                    if neighbours.is_empty() {
                        center[*slot]
                    } else {
                        neighbours.iter().map(|other| center[*other]).sum::<f32>() / neighbours.len() as f32
                    }
                })
                .collect();
            settle(&rows[row], &wanted, &mut center);
        }
    }
    let left = (0..slot_count).map(|slot| center[slot] - slot_width[slot] / 2.).fold(f32::MAX, f32::min);
    let right = (0..slot_count).map(|slot| center[slot] + slot_width[slot] / 2.).fold(f32::MIN, f32::max);
    for value in &mut center {
        *value -= left;
    }

    // main 方向：一层一条带，带之间留出走线的地方
    let mut bands = Vec::with_capacity(rank_count);
    let mut cursor = 0.;
    for row in 0..rank_count {
        if row > 0 {
            let jogs = joins
                .iter()
                .filter(|(upper, lower)| slot_rank[*upper] == row - 1 && (center[*upper] - center[*lower]).abs() > 1.)
                .count();
            cursor += RANK_GAP.max(margin * 2. + TRACK_STEP * jogs as f32).max(if label_room > 0. { label_room + LABEL_SPACE } else { 0. });
        }
        let height = (0..count).filter(|item| rank[*item] == row).map(|item| sizes[item].1).fold(0., f32::max);
        bands.push((cursor, cursor + height));
        cursor += height;
    }
    let boxes = (0..count)
        .map(|item| {
            let (band_start, band_end) = bands[rank[item]];
            // 节点在这一层里居中；子图顶部对齐，并排的几个子图高矮不同时不会错开
            let m = match items[item] {
                End::Group(_) => band_start,
                End::Node(_) => (band_start + band_end - sizes[item].1) / 2.,
            };
            Span {
                c: center[item] - sizes[item].0 / 2.,
                m,
                cw: sizes[item].0,
                mh: sizes[item].1,
            }
        })
        .collect();
    let routes = routed
        .iter()
        .zip(&chains)
        .map(|((position, (upper, _), reversed), passes)| Route {
            edge: links[*position].2,
            reversed: *reversed,
            from_rank: rank[*upper],
            passes: passes.iter().map(|slot| center[*slot]).collect(),
        })
        .collect();
    Level {
        items: items.to_vec(),
        boxes,
        size: (right - left, cursor),
        bands,
        routes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(group: Option<usize>) -> Node {
        Node {
            size: vec2(100., 40.),
            group,
        }
    }

    fn graph(nodes: usize, edges: &[(usize, usize)]) -> Graph {
        Graph {
            nodes: (0..nodes).map(|_| node(None)).collect(),
            groups: Vec::new(),
            edges: edges.iter().map(|(from, to)| (End::Node(*from), End::Node(*to))).collect(),
            peers: Vec::new(),
            direction: Direction::Down,
            margin: 0.,
            label_room: 0.,
            labels: Vec::new(),
        }
    }

    fn overlap(a: Rect, b: Rect) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    /// 每一段不是横的就是竖的
    fn orthogonal(points: &[Vec2]) -> bool {
        points.windows(2).all(|pair| (pair[0].x - pair[1].x).abs() < 0.01 || (pair[0].y - pair[1].y).abs() < 0.01)
    }

    /// 入口分到两个子图，子图里各是一串双向连线，两个子图之间也有双向连线。
    fn two_centers() -> Graph {
        let mut nodes = vec![node(None)];
        nodes.extend((0..3).map(|_| node(Some(0))));
        nodes.extend((0..3).map(|_| node(Some(1))));
        let link = |from: usize, to: usize| (End::Node(from), End::Node(to));
        let edges = vec![link(0, 1), link(0, 4), link(1, 2), link(2, 3), link(4, 5), link(5, 6), link(3, 6)];
        Graph {
            nodes,
            groups: vec![None, None],
            peers: vec![false, false, true, true, true, true, true],
            edges,
            direction: Direction::Down,
            margin: 0.,
            label_room: 0.,
            labels: Vec::new(),
        }
    }

    #[test]
    fn labelled_links_side_by_side_leave_room_for_their_words() {
        // 两个节点之间来回两条线，线上的字 60 宽：两条线隔得开，字不叠
        let mut labelled = graph(2, &[(0, 1), (1, 0)]);
        labelled.labels = vec![60., 60.];
        let placed = layout(&labelled);
        let (a, b) = (&placed.edges[0], &placed.edges[1]);
        let middle = |points: &Vec<Vec2>| (points[0].x + points[points.len() - 1].x) / 2.;
        assert!((middle(a) - middle(b)).abs() >= 60., "{a:?} {b:?}");
        // 接入点还在节点这一侧上
        let rect = placed.nodes[0];
        for points in [a, b] {
            assert!(points.iter().all(|point| point.x > rect.x && point.x < rect.right()), "{points:?}");
        }
        // 没有字的照旧挨得近
        let plain = layout(&graph(2, &[(0, 1), (1, 0)]));
        assert!((middle(&plain.edges[0]) - middle(&plain.edges[1])).abs() < 30.);
        // 分到不同节点的线不拉开：字写在各自的弯上
        let mut fan = graph(3, &[(0, 1), (0, 2)]);
        fan.labels = vec![60., 60.];
        let placed = layout(&fan);
        assert!((placed.edges[0][0].x - placed.edges[1][0].x).abs() < 30., "{:?}", placed.edges);
    }

    #[test]
    fn peer_links_keep_siblings_side_by_side() {
        let placed = layout(&two_centers());
        let (left, right) = (placed.groups[0], placed.groups[1]);
        assert!((left.y - right.y).abs() < 0.01, "两个中心并排：{left:?} {right:?}");
        assert!(!overlap(left, right));
        // 子图里面的双向连线照样一层一层往下排
        for center in [[1, 2, 3], [4, 5, 6]] {
            assert!(placed.nodes[center[0]].y < placed.nodes[center[1]].y && placed.nodes[center[1]].y < placed.nodes[center[2]].y);
        }
        assert!(placed.edges[6].is_empty(), "同一层之间的平级连线留给调用的人找路");
        assert!(placed.edges[..6].iter().all(|edge| edge.len() >= 2));
    }

    #[test]
    fn peer_links_still_rank_when_nothing_else_does() {
        let mut graph = graph(3, &[(0, 1), (1, 2)]);
        graph.peers = vec![true, true];
        let placed = layout(&graph);
        assert!(placed.nodes[0].y < placed.nodes[1].y && placed.nodes[1].y < placed.nodes[2].y);
    }

    #[test]
    fn a_chain_is_a_straight_column() {
        let placed = layout(&graph(3, &[(0, 1), (1, 2)]));
        assert!(placed.nodes[0].y < placed.nodes[1].y && placed.nodes[1].y < placed.nodes[2].y);
        assert!((placed.nodes[0].x - placed.nodes[2].x).abs() < 0.01);
        for (edge, (from, to)) in placed.edges.iter().zip([(0, 1), (1, 2)]) {
            assert_eq!(edge.len(), 2, "{edge:?}");
            assert_eq!(edge[0].y, placed.nodes[from].y + 40.);
            assert_eq!(edge[1].y, placed.nodes[to].y);
            assert_eq!(edge[0].x, edge[1].x);
        }
    }

    #[test]
    fn branches_share_a_row_and_never_overlap() {
        let placed = layout(&graph(5, &[(0, 1), (0, 2), (0, 3), (1, 4), (2, 4), (3, 4)]));
        assert!(placed.nodes[1].y == placed.nodes[2].y && placed.nodes[2].y == placed.nodes[3].y);
        for first in 0..5 {
            for second in first + 1..5 {
                assert!(!overlap(placed.nodes[first], placed.nodes[second]));
            }
        }
        // 父节点在三个分支的正中间
        let middle = placed.nodes[2].x;
        assert!((placed.nodes[0].x - middle).abs() < 1. && (placed.nodes[4].x - middle).abs() < 1.);
        assert!(placed.edges.iter().all(|edge| orthogonal(edge) && edge.len() >= 2));
        // 从同一个节点出发的三条线，起点互相错开
        let starts: Vec<f32> = placed.edges[..3].iter().map(|edge| edge[0].x).collect();
        assert!(starts[0] < starts[1] && starts[1] < starts[2]);
    }

    #[test]
    fn long_edges_go_around_the_nodes_in_between() {
        // 0 → 1 → 2，另有 0 → 2 跨过中间一层
        let placed = layout(&graph(3, &[(0, 1), (1, 2), (0, 2)]));
        let long = &placed.edges[2];
        assert!(orthogonal(long));
        let middle = placed.nodes[1];
        let through = long.windows(2).any(|pair| {
            let (left, right) = (pair[0].x.min(pair[1].x), pair[0].x.max(pair[1].x));
            let (top, bottom) = (pair[0].y.min(pair[1].y), pair[0].y.max(pair[1].y));
            left < middle.x + middle.w && middle.x < right && top < middle.y + middle.h && middle.y < bottom
        });
        assert!(!through, "{long:?} crosses {middle:?}");
    }

    #[test]
    fn cycles_are_laid_out_and_keep_their_direction() {
        let placed = layout(&graph(2, &[(0, 1), (1, 0)]));
        assert!(placed.nodes[0].y < placed.nodes[1].y);
        let back = &placed.edges[1];
        // 回头的线从 1 出发，到 0 结束
        assert!(back[0].y > back[back.len() - 1].y);
        let own = layout(&graph(1, &[(0, 0)]));
        assert_eq!(own.edges[0].len(), 4);
    }

    #[test]
    fn groups_wrap_their_nodes_and_keep_others_out() {
        let mut flow = graph(4, &[(0, 1), (0, 2), (1, 3), (2, 3)]);
        flow.groups = vec![None];
        flow.nodes[1].group = Some(0);
        flow.nodes[2].group = Some(0);
        let placed = layout(&flow);
        let frame = placed.groups[0];
        for inside in [1, 2] {
            let rect = placed.nodes[inside];
            assert!(rect.x > frame.x && rect.y > frame.y && rect.x + rect.w < frame.x + frame.w && rect.y + rect.h < frame.y + frame.h);
        }
        for outside in [0, 3] {
            assert!(!overlap(placed.nodes[outside], frame));
        }
        assert!(placed.edges.iter().all(|edge| orthogonal(edge) && edge.len() >= 2));
        // 连到子图本身的线停在边框上
        flow.edges.push((End::Node(0), End::Group(0)));
        let placed = layout(&flow);
        assert_eq!(placed.edges[4].last().unwrap().y, placed.groups[0].y);
    }

    #[test]
    fn direction_turns_the_whole_picture() {
        let mut flow = graph(2, &[(0, 1)]);
        flow.direction = Direction::Right;
        let placed = layout(&flow);
        assert!(placed.nodes[0].x + 100. < placed.nodes[1].x);
        assert_eq!(placed.nodes[0].y, placed.nodes[1].y);
        assert_eq!((placed.nodes[0].w, placed.nodes[0].h), (100., 40.));
        assert_eq!(placed.edges[0], vec![vec2(100., 20.), vec2(placed.nodes[1].x, 20.)]);
        flow.direction = Direction::Up;
        let placed = layout(&flow);
        assert!(placed.nodes[1].y + 40. < placed.nodes[0].y);
        assert_eq!(placed.edges[0][0].y, placed.nodes[0].y);
    }
}
