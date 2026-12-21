//! 流程图的布局：节点统一分层，子图围着自己的节点，连线走横平竖直的折线。
//! 这里只算位置，不认识 Mermaid，也不认识画布元素。
//!
//! 节点、子图和线上的字放在哪由 `mermaid_svg::sugiyama` 算（正文里的 Mermaid 图用的也是它）：
//! 子图里外的节点一起分层，跨进跨出的连线不会绕远；字在层和层之间占一个位置，线从字中间穿过去。
//! 这里把它给的位置连成折线：接入点在节点边上排开，拐弯的横段各走一条道。
//!
//! 子图自己写了方向、里面的节点又没有线连到外面时，它里面单独按自己的方向排，排好后当成一个节点放回整张图。
//!
//! 内部统一按“从上往下”计算：cross 是一层之内排开的方向，main 是层与层推进的方向，
//! 最后按图的方向换成 x、y。

use std::collections::{HashMap, HashSet};

use mermaid_svg::sugiyama;

use crate::whiteboard::core::model::{Rect, Vec2, vec2};
use crate::whiteboard::core::route;

/// 同一层里相邻两样东西的间距
const NODE_GAP: f32 = 36.;
/// 层与层的间距。中间有一层字时，字的上下各占一半
const RANK_GAP: f32 = 64.;
/// 相邻两条走线道的距离
const TRACK_STEP: f32 = 12.;
/// 拐弯的横段离节点、离线上的字、离子图边框至少这么远
const TRACK_MARGIN: f32 = 20.;
/// 从别的节点旁边经过时离得再远一点，不从它的箭头上穿过去
const PASSING_MARGIN: f32 = 28.;
const LABEL_MARGIN: f32 = 8.;
const FRAME_MARGIN: f32 = 6.;
/// 两条线在排开方向上隔得比这近，横段就不能走同一条道
const TRACK_APART: f32 = 8.;
/// 子图边框到里面内容的距离
const GROUP_PADDING: f32 = 28.;
/// 一个节点同一侧有多条连线时，接入点之间的距离
const PORT_STEP: f32 = 22.;
/// 接入点最多占节点这一侧的比例
const PORT_SPREAD: f32 = 0.75;
/// 并排两条线上的字之间至少隔这么远；线上有字时接入点可以排到离节点的角这么近
const LABEL_GAP: f32 = 12.;
const PORT_EDGE: f32 = 10.;
/// 两头差得很少时拉成一条直线
const STRAIGHTEN: f32 = 10.;
/// 为了让线变直，接入点最多离开节点这一侧的正中间多远：占这一侧的比例，和绝对的距离
const PORT_SLIDE: f32 = 0.3;
const PORT_REACH: f32 = 48.;
const SWAP_ROUNDS: usize = 4;
/// 地方不够时加宽层间距，加宽后重新排道，最多来回这么几次
const WIDEN_ROUNDS: usize = 3;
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
    /// 每个子图的名称占多大，写在边框外面的左上角。和 groups 一一对应，少了的算没有名称
    pub titles: Vec<Vec2>,
    /// 每个子图自己写的方向，和 groups 一一对应，少了的算没写。没写的、里面有节点连到外面的跟着外层
    pub directions: Vec<Option<Direction>>,
    pub edges: Vec<(End, End)>,
    /// 两头都有箭头的连线（和 edges 一一对应，少了的算没有）：表示平级的关系，
    /// 终点已经有单向的线连进来时不拿它来分层，两头可能排在同一层
    pub peers: Vec<bool>,
    pub direction: Direction,
    /// 连线拐进节点之前至少走多长的直线，给两头的标记留地方。0 用默认的间距
    pub margin: f32,
    /// 每条连线上的字占多大，和 edges 一一对应，少了的算没有字
    pub labels: Vec<Vec2>,
}

#[derive(Debug, Default)]
pub struct Placed {
    pub nodes: Vec<Rect>,
    /// 子图的边框，不含外面的名称
    pub groups: Vec<Rect>,
    /// 每条连线从起点到终点经过的点。画不出来的连线（比如子图连到自己里面的节点、
    /// 两头排在同一层的平级连线、让不开节点的）是空的，调用的人自己找路。
    pub edges: Vec<Vec<Vec2>>,
    /// 给每条连线上的字留的位置（字的中心），在线上。没有字、线没画出来的是 None
    pub labels: Vec<Option<Vec2>>,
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

    fn right(&self) -> f32 {
        self.c + self.cw
    }

    fn bottom(&self) -> f32 {
        self.m + self.mh
    }
}

/// 连线必须经过的一个位置：两头的接入点、中间层上让出来的空位、线上的字。
/// 在 top 到 bottom 之间走直线，拐弯只在两个位置之间。
#[derive(Clone, Copy, Debug)]
struct Stop {
    c: f32,
    top: f32,
    bottom: f32,
    /// 字在 cross 方向占多宽，不是字的是 0
    wide: f32,
}

struct Wire {
    edge: usize,
    /// 终点排在起点上面（图里有环），stops 是从终点往起点数的
    reversed: bool,
    upper: End,
    lower: End,
    stops: Vec<Stop>,
    /// 字是 stops 里的第几个
    label: Option<usize>,
}

/// 两个位置之间的一次拐弯。横段能放在 low 到 high 之间；放不下时 low 比 high 大。
#[derive(Clone, Copy, Debug)]
struct Jog {
    wire: usize,
    hop: usize,
    from: f32,
    to: f32,
    low: f32,
    high: f32,
}

impl Jog {
    fn covers(&self, c: f32) -> bool {
        c > self.from.min(self.to) + 0.5 && c < self.from.max(self.to) - 0.5
    }

    /// 两次拐弯挤在一起，不能走同一条道。
    fn meets(&self, other: &Jog) -> bool {
        let apart = |a: (f32, f32), b: (f32, f32), gap: f32| a.0.min(a.1) > b.0.max(b.1) + gap || b.0.min(b.1) > a.0.max(a.1) + gap;
        !apart((self.from, self.to), (other.from, other.to), TRACK_APART) && !apart((self.low, self.high), (other.low, other.high), 0.)
    }

    /// 这一条的横段放在 other 上面时，两条线交叉几次。竖段叠在一起比交叉差得多。
    fn cost_above(&self, other: &Jog) -> i64 {
        let overlaid = if (self.to - other.from).abs() < 1. { 100 } else { 0 };
        i64::from(self.covers(other.from)) + i64::from(other.covers(self.to)) + overlaid
    }
}

/// 挤在一起的一堆弯，各走一条道。
struct Bundle {
    /// 在全部弯里的下标，和各走第几条道（从上往下数）
    members: Vec<(usize, usize)>,
    /// 最后一条道
    last: usize,
    /// 这一堆都能用的那一段，没有就各走各的
    shared: Option<(f32, f32)>,
}

impl Bundle {
    fn room(&self, jog: &Jog) -> (f32, f32) {
        self.shared.unwrap_or((jog.low, jog.high))
    }
}

/// 排好的位置，还没有换成图的方向。
struct Plan<'a> {
    graph: &'a Graph,
    margin: f32,
    nodes: Vec<Span>,
    /// 含边框外面的名称
    groups: Vec<Span>,
    /// 名称占的地方在边框的哪一侧：main 方向的头、尾，cross 方向的头
    bands: Vec<[f32; 3]>,
    wires: Vec<Wire>,
}

pub fn layout(graph: &Graph) -> Placed {
    let blocks: Vec<Block> = turned_groups(graph)
        .into_iter()
        .filter_map(|(group, direction)| {
            let node = (0..graph.nodes.len()).find(|node| inside(graph, End::Node(*node), group))?;
            let part = Part::new(graph, direction, |end| inside(graph, end, group), &[]);
            let placed = layout(&part.graph);
            let area = placed.area(&part.graph);
            Some(Block { group, node, part, placed, area })
        })
        .collect();
    if blocks.is_empty() {
        return layout_one_way(graph);
    }
    let rest = Part::new(graph, graph.direction, |end| !blocks.iter().any(|block| inside(graph, end, block.group)), &blocks);
    let mut placed = Placed {
        nodes: vec![Rect::default(); graph.nodes.len()],
        groups: vec![Rect::default(); graph.groups.len()],
        edges: vec![Vec::new(); graph.edges.len()],
        labels: vec![None; graph.edges.len()],
    };
    placed.put(&rest, layout_one_way(&rest.graph), vec2(0., 0.));
    for block in blocks {
        let spot = placed.nodes[block.node];
        placed.put(&block.part, block.placed, vec2(spot.x - block.area.x, spot.y - block.area.y));
    }
    placed
}

/// 整张图都按一个方向排，不管子图自己写的方向。
fn layout_one_way(graph: &Graph) -> Placed {
    let mut plan = Plan::new(graph);
    plan.attach();
    for _ in 0..SWAP_ROUNDS {
        if !plan.swap() {
            break;
        }
        plan.attach();
    }
    plan.straighten();
    let mut jogs = plan.jogs();
    for _ in 0..WIDEN_ROUNDS {
        if !plan.widen(&jogs) {
            break;
        }
        jogs = plan.jogs();
    }
    plan.draw(&jogs)
}

/// 从里到外：每一级子图（None 是整张图），以及在那一级里代表这一头的东西。
fn chain(graph: &Graph, end: End) -> Vec<(Option<usize>, End)> {
    let holder = |end: End| match end {
        End::Node(index) => graph.nodes[index].group,
        End::Group(index) => graph.groups[index],
    };
    let mut steps = vec![(holder(end), end)];
    while let Some(&(Some(group), _)) = steps.last() {
        if steps.len() > graph.groups.len() + 1 {
            break;
        }
        steps.push((holder(End::Group(group)), End::Group(group)));
    }
    steps
}

/// 这一头在不在子图里面（子图自己也算）。
fn within(graph: &Graph, end: End, group: usize) -> bool {
    end == End::Group(group) || inside(graph, end, group)
}

/// 这一头在不在子图里面，子图自己不算。
fn inside(graph: &Graph, end: End, group: usize) -> bool {
    end != End::Group(group) && chain(graph, end).iter().any(|(level, _)| *level == Some(group))
}

/// 要单独排的子图：写的方向和外层不一样，也没有线从里面连到外面（连到子图本身的不算，和 Mermaid 一致）。
/// 一个套着一个的只取最外面的，里面的等排到那一层再看。
fn turned_groups(graph: &Graph) -> Vec<(usize, Direction)> {
    let closed = |group: usize| graph.edges.iter().all(|(from, to)| inside(graph, *from, group) == inside(graph, *to, group));
    let turned: Vec<(usize, Direction)> = (0..graph.groups.len())
        .filter_map(|group| Some((group, graph.directions.get(group).copied().flatten()?)))
        .filter(|(group, direction)| *direction != graph.direction && closed(*group))
        .collect();
    let outermost = |group: usize| !turned.iter().any(|(outer, _)| inside(graph, End::Group(group), *outer));
    turned.iter().copied().filter(|(group, _)| outermost(*group)).collect()
}

/// 单独排好的一个子图。
struct Block {
    group: usize,
    /// 在整张图里用它的第一个节点代表这一整块
    node: usize,
    part: Part,
    placed: Placed,
    /// 里面的东西一共占的地方，不含子图的边距
    area: Rect,
}

/// 从图里拿出一部分排成的小图，和里面的东西在原来的图里的编号。
struct Part {
    graph: Graph,
    nodes: Vec<usize>,
    groups: Vec<usize>,
    edges: Vec<usize>,
}

impl Part {
    /// 留下 keep 的部分，和每个 blocks 的代表节点。
    fn new(graph: &Graph, direction: Direction, keep: impl Fn(End) -> bool, blocks: &[Block]) -> Self {
        let block_at = |node: usize| blocks.iter().find(|block| block.node == node);
        let nodes: Vec<usize> = (0..graph.nodes.len()).filter(|node| keep(End::Node(*node)) || block_at(*node).is_some()).collect();
        let groups: Vec<usize> = (0..graph.groups.len()).filter(|group| keep(End::Group(*group))).collect();
        let edges: Vec<usize> = (0..graph.edges.len()).filter(|edge| keep(graph.edges[*edge].0) && keep(graph.edges[*edge].1)).collect();
        let node_at: HashMap<usize, usize> = nodes.iter().enumerate().map(|(at, node)| (*node, at)).collect();
        let group_at: HashMap<usize, usize> = groups.iter().enumerate().map(|(at, group)| (*group, at)).collect();
        let holder = |group: Option<usize>| group.and_then(|group| group_at.get(&group).copied());
        let end = |end: End| match end {
            End::Node(node) => End::Node(node_at[&node]),
            End::Group(group) => End::Group(group_at[&group]),
        };
        let graph = Graph {
            nodes: nodes
                .iter()
                .map(|node| match block_at(*node) {
                    Some(block) => Node { size: vec2(block.area.w, block.area.h), group: holder(Some(block.group)) },
                    None => Node { size: graph.nodes[*node].size, group: holder(graph.nodes[*node].group) },
                })
                .collect(),
            groups: groups.iter().map(|group| holder(graph.groups[*group])).collect(),
            titles: groups.iter().map(|group| graph.titles.get(*group).copied().unwrap_or_default()).collect(),
            directions: groups.iter().map(|group| graph.directions.get(*group).copied().flatten()).collect(),
            edges: edges.iter().map(|edge| (end(graph.edges[*edge].0), end(graph.edges[*edge].1))).collect(),
            peers: edges.iter().map(|edge| graph.peers.get(*edge).copied().unwrap_or(false)).collect(),
            direction,
            margin: graph.margin,
            labels: edges.iter().map(|edge| graph.labels.get(*edge).copied().unwrap_or_default()).collect(),
        };
        Part { graph, nodes, groups, edges }
    }
}

impl Placed {
    /// 全部东西占的地方：节点、子图和它的名称、连线、线上的字。
    fn area(&self, graph: &Graph) -> Rect {
        let titled = self.groups.iter().enumerate().map(|(group, frame)| {
            let title = graph.titles.get(group).copied().unwrap_or_default();
            Rect { x: frame.x, y: frame.y - title.y, w: frame.w.max(title.x), h: frame.h + title.y }
        });
        let words = self.labels.iter().zip(&graph.labels).filter_map(|(at, size)| {
            at.map(|at| Rect { x: at.x - size.x / 2., y: at.y - size.y / 2., w: size.x, h: size.y })
        });
        let corners = self.nodes.iter().copied().chain(titled).chain(words).flat_map(Rect::corners);
        Rect::around(corners.chain(self.edges.iter().flatten().copied())).unwrap_or_default()
    }

    /// 把小图排好的位置挪开 by，放到原来的编号上。
    fn put(&mut self, part: &Part, placed: Placed, by: Vec2) {
        let moved = |rect: Rect| Rect { x: rect.x + by.x, y: rect.y + by.y, ..rect };
        for (node, rect) in part.nodes.iter().zip(placed.nodes) {
            self.nodes[*node] = moved(rect);
        }
        for (group, rect) in part.groups.iter().zip(placed.groups) {
            self.groups[*group] = moved(rect);
        }
        for ((edge, points), label) in part.edges.iter().zip(placed.edges).zip(placed.labels) {
            self.edges[*edge] = points.into_iter().map(|point| point + by).collect();
            self.labels[*edge] = label.map(|at| at + by);
        }
    }
}

/// 交给分层的连线：两头不是一个套着另一个，也不是已经有单向线连进来的平级连线。
fn ranking_edges(graph: &Graph) -> Vec<usize> {
    // 两头第一次分开的那一级里，各由谁代表
    let split: Vec<Option<(End, End)>> = graph
        .edges
        .iter()
        .map(|(from, to)| {
            let to_chain = chain(graph, *to);
            chain(graph, *from).iter().find_map(|(level, from_item)| {
                let (_, to_item) = to_chain.iter().find(|(other, _)| other == level)?;
                Some((*from_item, *to_item))
            })
        })
        .map(|pair| pair.filter(|(from, to)| from != to))
        .collect();
    let peer = |edge: usize| graph.peers.get(edge).copied().unwrap_or(false);
    // 比如两个中心都由入口分出来，中心之间的双向连线不该把一个中心压到另一个下面
    let one_way_in: HashSet<End> =
        split.iter().enumerate().filter(|(edge, _)| !peer(*edge)).filter_map(|(_, pair)| pair.map(|(_, to)| to)).collect();
    split
        .iter()
        .enumerate()
        .filter(|(edge, pair)| pair.is_some_and(|(_, to)| !(peer(*edge) && one_way_in.contains(&to))))
        .map(|(edge, _)| edge)
        .collect()
}

/// 连到整个子图的线，分层时用子图里的一个节点代表：连进来的找没有上游的，连出去的找没有下游的。
fn stand_in(graph: &Graph, group: usize, into: bool) -> Option<usize> {
    let members: Vec<usize> = (0..graph.nodes.len()).filter(|node| within(graph, End::Node(*node), group)).collect();
    let linked = |node: usize| {
        graph.edges.iter().any(|(from, to)| {
            let (near, far) = if into { (to, from) } else { (from, to) };
            *near == End::Node(node) && matches!(far, End::Node(other) if *other != node && members.contains(other))
        })
    };
    members.iter().copied().find(|node| !linked(*node)).or(members.first().copied())
}

impl<'a> Plan<'a> {
    fn new(graph: &'a Graph) -> Self {
        let margin = TRACK_MARGIN.max(graph.margin);
        let upright = matches!(graph.direction, Direction::Down | Direction::Up);
        let turned = |size: Vec2| if upright { (f64::from(size.x), f64::from(size.y)) } else { (f64::from(size.y), f64::from(size.x)) };
        let title = |group: usize| graph.titles.get(group).copied().unwrap_or_default();
        let bands: Vec<[f32; 3]> = (0..graph.groups.len())
            .map(|group| match graph.direction {
                Direction::Down => [title(group).y, 0., 0.],
                Direction::Up => [0., title(group).y, 0.],
                Direction::Right | Direction::Left => [0., 0., title(group).y],
            })
            .collect();
        let clusters = (0..graph.groups.len())
            .map(|group| {
                let pad = |band: f32| f64::from(GROUP_PADDING + band);
                let wide = f64::from(title(group).x);
                sugiyama::Cluster {
                    parent: graph.groups[group],
                    nodes: (0..graph.nodes.len()).filter(|node| graph.nodes[*node].group == Some(group)).map(|node| node as u32).collect(),
                    pad: [pad(bands[group][0]), pad(bands[group][1]), pad(bands[group][2]), pad(0.)],
                    min: if upright { (wide, 0.) } else { (0., wide) },
                    ..Default::default()
                }
            })
            .collect();
        let mut input = sugiyama::Graph {
            nodes: (0..graph.nodes.len() as u32).collect(),
            node_size: graph.nodes.iter().enumerate().map(|(index, node)| (index as u32, turned(node.size))).collect(),
            clusters,
            ..Default::default()
        };
        let mut linked = Vec::new();
        for edge in ranking_edges(graph) {
            let (from, to) = graph.edges[edge];
            let node = |end: End, into: bool| match end {
                End::Node(node) => Some(node),
                End::Group(group) => stand_in(graph, group, into),
            };
            let (Some(source), Some(target)) = (node(from, false), node(to, true)) else {
                continue;
            };
            let slot = input.edges.len();
            input.edges.push((source as u32, target as u32));
            let cut = |end: End| if let End::Group(group) = end { Some(group) } else { None };
            if cut(from).is_some() || cut(to).is_some() {
                input.cluster_ends.insert(slot, [cut(from), cut(to)]);
            }
            if let Some(size) = graph.labels.get(edge).filter(|size| size.x > 0. && size.y > 0.) {
                input.edge_label.insert(slot, turned(*size));
            }
            linked.push(edge);
        }
        let config = sugiyama::LayoutConfig {
            layer_gap: f64::from(RANK_GAP.max(margin * 2. + LABEL_MARGIN * 2.)),
            node_gap: f64::from(NODE_GAP),
            pull_sources: true,
            transpose: true,
            frame_sides: true,
            straight_chains: true,
            ..Default::default()
        };
        // 只有节点重复、缺尺寸时才会失败，这里不会出现
        let found = sugiyama::layout_with(&input, &config).unwrap_or_default();

        let nodes = (0..graph.nodes.len())
            .map(|node| {
                let (c, m) = found.node_pos.get(&(node as u32)).copied().unwrap_or_default();
                let (cw, mh) = turned(graph.nodes[node].size);
                Span { c: (c - cw / 2.) as f32, m: (m - mh / 2.) as f32, cw: cw as f32, mh: mh as f32 }
            })
            .collect();
        let groups = (0..graph.groups.len())
            .map(|group| match found.cluster_box.get(group).copied().flatten() {
                Some([left, top, right, bottom]) => Span { c: left as f32, m: top as f32, cw: (right - left) as f32, mh: (bottom - top) as f32 },
                None => Span::default(),
            })
            .collect();
        let mut plan = Plan { graph, margin, nodes, groups, bands, wires: Vec::new() };
        for (slot, edge) in linked.into_iter().enumerate() {
            let label = found.edge_labels.get(slot).copied().flatten().map(|label| label.at);
            let size = input.edge_label.get(&slot).copied().unwrap_or_default();
            let points = found.edge_polylines.get(slot).map_or(&[][..], Vec::as_slice);
            if let Some(wire) = plan.wire(edge, points, label, (size.0 as f32, size.1 as f32)) {
                plan.wires.push(wire);
            }
        }
        plan
    }

    /// 把布局给的折点理成从上到下的一串位置。两头不是一上一下（线连到旁边的子图）的不要。
    fn wire(&self, edge: usize, points: &[(f64, f64)], label: Option<usize>, size: (f32, f32)) -> Option<Wire> {
        let (first, last) = (points.first()?, points.last()?);
        let reversed = first.1 > last.1;
        let (from, to) = self.graph.edges[edge];
        let (upper, lower) = if reversed { (to, from) } else { (from, to) };
        let (start, end) = (self.span(upper).bottom(), self.span(lower).m);
        if start >= end {
            return None;
        }
        // 两头是节点的中心，字的前后各多给了一个点
        let mut stops: Vec<(Stop, bool)> = points
            .iter()
            .enumerate()
            .skip(1)
            .take(points.len().saturating_sub(2))
            .filter(|(index, _)| label.is_none_or(|label| index.abs_diff(label) != 1))
            .map(|(index, (c, m))| {
                let word = label == Some(index);
                let (wide, tall) = if word { size } else { (0., 0.) };
                (Stop { c: *c as f32, top: *m as f32 - tall / 2., bottom: *m as f32 + tall / 2., wide }, word)
            })
            .filter(|(stop, _)| stop.top > start && stop.bottom < end)
            .collect();
        if reversed {
            stops.reverse();
        }
        let port = |c: f32, m: f32| (Stop { c, top: m, bottom: m, wide: 0. }, false);
        stops.insert(0, port(self.span(upper).center(), start));
        stops.push(port(self.span(lower).center(), end));
        let label = stops.iter().position(|(_, word)| *word);
        Some(Wire { edge, reversed, upper, lower, stops: stops.into_iter().map(|(stop, _)| stop).collect(), label })
    }

    /// 节点，或者子图的边框（不含名称）。
    fn span(&self, end: End) -> Span {
        match end {
            End::Node(node) => self.nodes[node],
            End::Group(group) => {
                let (span, band) = (self.groups[group], self.bands[group]);
                Span { c: span.c + band[2], m: span.m + band[0], cw: span.cw - band[2], mh: span.mh - band[0] - band[1] }
            }
        }
    }

    /// 把同一侧的多条连线的接入点排开，按对面的位置排序，线之间不交叉。
    fn attach(&mut self) {
        let mut sides: Vec<(End, bool)> = Vec::new();
        for wire in &self.wires {
            for side in [(wire.upper, true), (wire.lower, false)] {
                if !sides.contains(&side) {
                    sides.push(side);
                }
            }
        }
        for (end, upper) in sides {
            let span = self.span(end);
            let wires = &self.wires;
            let mut attached: Vec<usize> =
                (0..wires.len()).filter(|index| if upper { wires[*index].upper == end } else { wires[*index].lower == end }).collect();
            let facing = |index: usize| {
                let stops = &wires[index].stops;
                if upper { stops[1].c } else { stops[stops.len() - 2].c }
            };
            attached.sort_by(|a, b| facing(*a).total_cmp(&facing(*b)).then(a.cmp(b)));
            let count = attached.len() as f32;
            let ports: Vec<f32> = if let End::Group(_) = end {
                // 子图的边很长：对着那头接，接入点互相隔开就行
                let inset = GROUP_PADDING.min(span.cw / 2.);
                let (low, high) = (span.c + inset, span.right() - inset);
                let step = PORT_STEP.min((high - low) / count);
                let mut ports: Vec<f32> = Vec::new();
                for (position, index) in attached.iter().enumerate() {
                    let left = ports.last().map_or(low, |last| last + step);
                    let right = high - step * (count - 1. - position as f32);
                    ports.push(facing(*index).max(left).min(right));
                }
                ports
            } else {
                // 同样两个节点之间并排的几条线（来回两条、并排的关系）上有字：接入点隔开两段字宽的一半，
                // 节点这一侧放得下的话，这几条就都是直线
                let same_ends = |a: usize, b: usize| wires[a].upper == wires[b].upper && wires[a].lower == wires[b].lower;
                let wide = |index: usize| wires[index].label.map_or(0., |label| wires[index].stops[label].wide);
                let need = attached
                    .windows(2)
                    .filter(|pair| same_ends(pair[0], pair[1]))
                    .map(|pair| (wide(pair[0]), wide(pair[1])))
                    .filter(|(a, b)| *a > 0. || *b > 0.)
                    .map(|(a, b)| (a + b) / 2. + LABEL_GAP)
                    .fold(0., f32::max);
                let room = span.cw * PORT_SPREAD / count;
                let room = if need > 0. && count > 1. { room.max((span.cw - PORT_EDGE * 2.) / (count - 1.)) } else { room };
                // 两头要放标记、数量的图（ER 图、类图）接入点也拉开一些，标记和字不挤在一起
                let step = PORT_STEP.max(self.graph.margin).max(need).min(room);
                (0..attached.len()).map(|position| span.center() + (position as f32 - (count - 1.) / 2.) * step).collect()
            };
            for (index, port) in attached.into_iter().zip(ports) {
                let stops = &mut self.wires[index].stops;
                let slot = if upper { 0 } else { stops.len() - 1 };
                stops[slot].c = port;
            }
        }
    }

    /// 同一层里紧挨着的两条线换个先后，少绕路就换：分层时只数交叉，交叉一样多时会让一条线先往上再往下。
    /// 换过返回 true。
    fn swap(&mut self) -> bool {
        let mut swapped = false;
        let slots = |wire: &Wire| 1..wire.stops.len() - 1;
        for first in 0..self.wires.len() {
            for second in 0..self.wires.len() {
                let (inner, other) = (slots(&self.wires[first]), slots(&self.wires[second]));
                for (i, j) in inner.flat_map(|i| other.clone().map(move |j| (i, j))) {
                    let (one, two) = (&self.wires[first].stops, &self.wires[second].stops);
                    let (a, b) = (one[i], two[j]);
                    // 两条线从同一层的左右两边到同一层：a 在左，b 在右
                    let level = (a.top + a.bottom - b.top - b.bottom).abs() < 1.;
                    if first == second || a.c >= b.c || !level {
                        continue;
                    }
                    let (low, high) = (a.c - a.wide / 2., b.c + b.wide / 2.);
                    let (to_a, to_b) = (high - a.wide / 2., low + b.wide / 2.);
                    let around = |stops: &[Stop], at: usize, c: f32| (stops[at - 1].c - c).abs() + (stops[at + 1].c - c).abs();
                    let crossed = |a_first: bool| {
                        let order = |x: f32, y: f32| (x - y).abs() > 0.5 && (x < y) != a_first;
                        usize::from(order(one[i - 1].c, two[j - 1].c)) + usize::from(order(one[i + 1].c, two[j + 1].c))
                    };
                    let (now, then) = (around(one, i, a.c) + around(two, j, b.c), around(one, i, to_a) + around(two, j, to_b));
                    if then + STRAIGHTEN < now && crossed(false) <= crossed(true) && self.vacant(&[first, second], (low, high), (a.top.min(b.top), a.bottom.max(b.bottom)), 0.) {
                        self.wires[first].stops[i].c = to_a;
                        self.wires[second].stops[j].c = to_b;
                        swapped = true;
                    }
                }
            }
        }
        swapped
    }

    /// 少拐弯：中间的位置、接入点能挪到和前后对齐，又不碰到别的东西、不和别的线换先后，就挪过去。
    fn straighten(&mut self) {
        for index in 0..self.wires.len() {
            let last = self.wires[index].stops.len() - 1;
            for _ in 0..=last {
                if !self.straighten_once(index) {
                    break;
                }
            }
            let stops = &mut self.wires[index].stops;
            if last == 1 && (stops[0].c - stops[1].c).abs() < STRAIGHTEN {
                let middle = (stops[0].c + stops[1].c) / 2.;
                (stops[0].c, stops[1].c) = (middle, middle);
            }
            // 差不到半个单位的不拐弯，得真的对齐，不然线是斜的
            for slot in 1..=last {
                if (stops[slot].c - stops[slot - 1].c).abs() <= 0.5 {
                    stops[slot].c = stops[slot - 1].c;
                }
            }
        }
    }

    fn straighten_once(&mut self, index: usize) -> bool {
        let stops = &self.wires[index].stops;
        let last = stops.len() - 1;
        let same = |a: usize, b: usize| (stops[a].c - stops[b].c).abs() <= 0.5;
        // 对齐着的几个位置当成一段，整段一起挪
        let mut start = 0;
        while start <= last {
            let mut end = start;
            while end < last && same(end, end + 1) {
                end += 1;
            }
            let before = (start > 0).then(|| stops[start - 1].c);
            let after = (end < last).then(|| stops[end + 1].c);
            let here = stops[start].c;
            let mut wanted: Vec<f32> = before.into_iter().chain(after).collect();
            wanted.sort_by(|a, b| (a - here).abs().total_cmp(&(b - here).abs()));
            let found = wanted.into_iter().find(|c| (start..=end).all(|slot| self.can_move(index, slot, *c)));
            if let Some(c) = found {
                for stop in &mut self.wires[index].stops[start..=end] {
                    stop.c = c;
                }
                return true;
            }
            start = end + 1;
        }
        false
    }

    /// 第 slot 个位置能不能横着挪到 c。
    fn can_move(&self, wire: usize, slot: usize, c: f32) -> bool {
        let stops = &self.wires[wire].stops;
        let stop = stops[slot];
        if slot == 0 || slot + 1 == stops.len() {
            return self.can_slide(wire, slot == 0, c);
        }
        let (left, right) = (stop.c.min(c) - stop.wide / 2., stop.c.max(c) + stop.wide / 2.);
        // 这一层的上下边界不知道，躲节点时按前后两个位置之间算
        let (top, bottom) = (stops[slot - 1].bottom, stops[slot + 1].top);
        let node_hit = self.nodes.iter().any(|node| {
            node.m < bottom - 0.5 && node.bottom() > top + 0.5 && node.c < right + LABEL_GAP && node.right() > left - LABEL_GAP
        });
        !node_hit && self.vacant(&[wire], (left, right), (stop.top, stop.bottom), TRACK_APART)
    }

    /// 接入点能不能挪到 c：还在边的中间一段，和旁边的接入点隔得开、不换先后。子图的边长，随便接在哪。
    fn can_slide(&self, wire: usize, upper: bool, c: f32) -> bool {
        let port = |wire: &Wire| if upper { wire.stops[0].c } else { wire.stops[wire.stops.len() - 1].c };
        let end_of = |wire: &Wire| if upper { wire.upper } else { wire.lower };
        let (end, here) = (end_of(&self.wires[wire]), port(&self.wires[wire]));
        let span = self.span(end);
        let reach = match end {
            End::Node(_) => (span.cw * PORT_SLIDE).min(PORT_REACH),
            End::Group(_) => (span.cw / 2. - GROUP_PADDING).max(0.),
        };
        let away = (c - span.center()).abs();
        let slight = (c - here).abs() < STRAIGHTEN && away < span.cw / 2. - PORT_EDGE / 2.;
        if !slight && away > reach.max((here - span.center()).abs()) {
            return false;
        }
        let others = self.wires.iter().enumerate().filter(|(index, other)| *index != wire && end_of(other) == end);
        others.map(|(_, other)| port(other)).all(|other| {
            let least = (other - here).abs().min(PORT_STEP * PORT_SPREAD);
            (other - c).abs() >= least && (other < here) == (other < c)
        })
    }

    /// 这一块地方（cross、main 方向的起止）有没有子图的边框、别的线和字。
    fn vacant(&self, except: &[usize], (left, right): (f32, f32), (top, bottom): (f32, f32), gap: f32) -> bool {
        let bottom = bottom.max(top + 1.);
        let framed = self.groups.iter().any(|group| {
            let crossed = |edge: f32| edge > left - LABEL_MARGIN && edge < right + LABEL_MARGIN;
            group.m < bottom && group.bottom() > top && (crossed(group.c) || crossed(group.right()))
        });
        let wired = self.wires.iter().enumerate().filter(|(index, _)| !except.contains(index)).any(|(_, other)| {
            other.stops[1..other.stops.len() - 1].iter().any(|other| {
                other.top < bottom
                    && other.bottom.max(other.top + 1.) > top
                    && other.c - other.wide / 2. < right + gap
                    && other.c + other.wide / 2. > left - gap
            })
        });
        !framed && !wired
    }

    /// 全部要拐的弯，和每个弯能放在哪一段。
    fn jogs(&self) -> Vec<Jog> {
        let mut jogs = Vec::new();
        for (index, wire) in self.wires.iter().enumerate() {
            for hop in 0..wire.stops.len() - 1 {
                let (from, to) = (wire.stops[hop].c, wire.stops[hop + 1].c);
                if (from - to).abs() > 0.5 {
                    let (low, high) = self.room(index, hop);
                    jogs.push(Jog { wire: index, hop, from, to, low, high });
                }
            }
        }
        jogs
    }

    /// 第 hop 次拐弯的横段能放在 main 方向的哪一段：离开两头的节点和字，躲开路上的节点、别的线上的字，
    /// 还有地方的话也不贴着子图的边框走。
    fn room(&self, index: usize, hop: usize) -> (f32, f32) {
        let wire = &self.wires[index];
        let (above, below) = (wire.stops[hop], wire.stops[hop + 1]);
        let keep = |slot: usize| {
            if slot == 0 || slot + 1 == wire.stops.len() {
                self.margin
            } else if wire.stops[slot].wide > 0. {
                LABEL_MARGIN
            } else {
                0.
            }
        };
        let limits = (above.bottom + keep(hop), below.top - keep(hop + 1));
        let (left, right) = (above.c.min(below.c), above.c.max(below.c));
        let near = |low: f32, high: f32| low < right + TRACK_APART && high > left - TRACK_APART;

        let mut hard: Vec<(f32, f32)> = Vec::new();
        for (node, span) in self.nodes.iter().enumerate() {
            let own = wire.upper == End::Node(node) || wire.lower == End::Node(node);
            if !own && near(span.c, span.right()) {
                hard.push((span.m - PASSING_MARGIN, span.bottom() + PASSING_MARGIN));
            }
        }
        for (other, wire) in self.wires.iter().enumerate() {
            if let (true, Some(label)) = (other != index, wire.label) {
                let stop = wire.stops[label];
                if near(stop.c - stop.wide / 2., stop.c + stop.wide / 2.) {
                    hard.push((stop.top - LABEL_MARGIN, stop.bottom + LABEL_MARGIN));
                }
            }
        }
        // 只套着一头的子图：线在框外面拐弯，从框边到节点走直线
        let (mut outside, mut soft) = (hard.clone(), hard.clone());
        for (group, outer) in self.groups.iter().enumerate() {
            if !near(outer.c, outer.right()) {
                continue;
            }
            let frame = self.span(End::Group(group));
            let whole = (outer.m - FRAME_MARGIN, outer.bottom() + FRAME_MARGIN);
            let borders = [(whole.0, frame.m + FRAME_MARGIN), (frame.bottom() - FRAME_MARGIN, whole.1)];
            match (within(self.graph, wire.upper, group), within(self.graph, wire.lower, group)) {
                (false, false) => {
                    outside.push(whole);
                    soft.push(whole);
                }
                (true, true) => {
                    outside.extend(borders);
                    soft.extend(borders);
                }
                _ => {
                    outside.push(whole);
                    soft.extend(borders);
                }
            }
        }
        // 都放不下时挑差得最少的一处，之后加宽层间距
        [(outside, 0.), (soft, 0.), (hard, PASSING_MARGIN)]
            .into_iter()
            .find_map(|(taken, lacking)| widest_gap(limits, taken, lacking))
            .unwrap_or(limits)
    }

    /// 挤在一起的弯放不下时，把下面的东西往下推。推过返回 true。
    fn widen(&mut self, jogs: &[Jog]) -> bool {
        // (能用的那一段, 还差多少)
        let mut short: Vec<((f32, f32), f32)> = Vec::new();
        for bundle in bundles(jogs) {
            for (index, _) in &bundle.members {
                let room = bundle.room(&jogs[*index]);
                let missing = TRACK_STEP * bundle.last as f32 - (room.1 - room.0);
                if missing > 0.5 {
                    short.push((room, missing));
                }
            }
        }
        // 同一个层间距里的几处只推一次，按差得最多的推
        short.sort_by(|a, b| a.0.1.total_cmp(&b.0.1));
        let mut pushes: Vec<(f32, f32)> = Vec::new();
        for ((low, high), missing) in short {
            match pushes.last_mut() {
                Some((at, push)) if low <= *at + 0.5 => *push = push.max(missing),
                _ => pushes.push((high, missing)),
            }
        }
        for (at, push) in pushes.iter().rev() {
            let shift = |m: f32| if m >= at - 0.01 { *push } else { 0. };
            for node in &mut self.nodes {
                node.m += shift(node.m);
            }
            for group in &mut self.groups {
                let bottom = group.bottom() + shift(group.bottom());
                group.m += shift(group.m);
                group.mh = bottom - group.m;
            }
            for index in 0..self.wires.len() {
                let (start, end) = (self.span(self.wires[index].upper).bottom(), self.span(self.wires[index].lower).m);
                let stops = &mut self.wires[index].stops;
                for stop in stops.iter_mut() {
                    let push = shift(stop.top);
                    (stop.top, stop.bottom) = (stop.top + push, stop.bottom + push);
                }
                let last = stops.len() - 1;
                (stops[0].top, stops[0].bottom) = (start, start);
                (stops[last].top, stops[last].bottom) = (end, end);
            }
        }
        !pushes.is_empty()
    }

    /// 每个弯定下走哪条道，换成图的方向。
    fn draw(&self, jogs: &[Jog]) -> Placed {
        let mut tracks = vec![0f32; jogs.len()];
        for bundle in bundles(jogs) {
            for (index, lane) in &bundle.members {
                let (low, high) = bundle.room(&jogs[*index]);
                let last = bundle.last as f32;
                let step = if last > 0. { TRACK_STEP.min((high - low).max(0.) / last) } else { 0. };
                tracks[*index] = (low + high) / 2. + (*lane as f32 - last / 2.) * step;
            }
        }

        let everything = || self.nodes.iter().chain(&self.groups);
        let least = |of: fn(&Span) -> f32| everything().map(of).reduce(f32::min).unwrap_or(0.);
        let (left, top) = (least(|span| span.c), least(|span| span.m));
        let total = everything().map(Span::bottom).reduce(f32::max).unwrap_or(0.) - top;
        let to_point = |c: f32, m: f32| {
            let (c, m) = (c - left, m - top);
            match self.graph.direction {
                Direction::Down => vec2(c, m),
                Direction::Up => vec2(c, total - m),
                Direction::Right => vec2(m, c),
                Direction::Left => vec2(total - m, c),
            }
        };
        let to_rect = |span: Span| Rect::from_corners(to_point(span.c, span.m), to_point(span.right(), span.bottom()));
        let mut placed = Placed {
            nodes: self.nodes.iter().map(|span| to_rect(*span)).collect(),
            groups: (0..self.groups.len()).map(|group| to_rect(self.span(End::Group(group)))).collect(),
            edges: vec![Vec::new(); self.graph.edges.len()],
            labels: vec![None; self.graph.edges.len()],
        };
        for (index, wire) in self.wires.iter().enumerate() {
            let last = wire.stops.len() - 1;
            let mut points = vec![to_point(wire.stops[0].c, wire.stops[0].bottom)];
            for (jog, track) in jogs.iter().zip(&tracks).filter(|(jog, _)| jog.wire == index) {
                points.push(to_point(wire.stops[jog.hop].c, *track));
                points.push(to_point(wire.stops[jog.hop + 1].c, *track));
            }
            points.push(to_point(wire.stops[last].c, wire.stops[last].top));
            // 极少数时候让不开路上的节点（比如线停在子图边上、子图旁边还有节点）：不画，让调用的人绕开
            let ends = [wire.upper, wire.lower];
            let others: Vec<Rect> = (0..self.nodes.len())
                .filter(|node| !ends.iter().any(|end| *end == End::Node(*node) || matches!(end, End::Group(group) if within(self.graph, End::Node(*node), *group))))
                .map(|node| placed.nodes[node])
                .collect();
            if route::blocked(&points, &others) {
                continue;
            }
            if wire.reversed {
                points.reverse();
            }
            placed.edges[wire.edge] = points;
            placed.labels[wire.edge] = wire.label.map(|label| {
                let stop = wire.stops[label];
                to_point(stop.c, (stop.top + stop.bottom) / 2.)
            });
        }
        // 自己连自己：在右边绕一个小圈
        for (index, (from, to)) in self.graph.edges.iter().enumerate() {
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
}

/// 从 limits 里去掉 taken，剩下的最宽的一段。放不下但差得不到 lacking 的也算，这时头比尾大。
fn widest_gap(limits: (f32, f32), mut taken: Vec<(f32, f32)>, lacking: f32) -> Option<(f32, f32)> {
    taken.sort_by(|a, b| a.0.total_cmp(&b.0));
    taken.push((limits.1, f32::MAX));
    let mut best: Option<(f32, f32)> = None;
    let mut cursor = limits.0;
    for (low, high) in taken {
        let end = low.min(limits.1);
        if end >= cursor - lacking && best.is_none_or(|(a, b)| end - cursor > b - a) {
            best = Some((cursor, end));
        }
        cursor = cursor.max(high);
    }
    best
}

/// 把互相挤着的弯归到一起，各排一条道：按交叉最少排先后，不挨着的可以共用一条。
fn bundles(jogs: &[Jog]) -> Vec<Bundle> {
    let mut seen = vec![false; jogs.len()];
    let mut found = Vec::new();
    for start in 0..jogs.len() {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let mut waiting = vec![start];
        let mut next = 0;
        while next < waiting.len() {
            for other in 0..jogs.len() {
                if !seen[other] && jogs[waiting[next]].meets(&jogs[other]) {
                    seen[other] = true;
                    waiting.push(other);
                }
            }
            next += 1;
        }
        let low = waiting.iter().map(|index| jogs[*index].low).fold(f32::MIN, f32::max);
        let high = waiting.iter().map(|index| jogs[*index].high).fold(f32::MAX, f32::min);

        let mut members: Vec<(usize, usize)> = Vec::new();
        // 放在剩下的全部上面，多出来的交叉最少的先放
        let cost = |index: usize, waiting: &[usize]| -> i64 {
            let jog = &jogs[index];
            waiting
                .iter()
                .filter(|other| **other != index && jog.meets(&jogs[**other]))
                .map(|other| jog.cost_above(&jogs[*other]) - jogs[*other].cost_above(jog))
                .sum()
        };
        while let Some(pick) = waiting.iter().copied().min_by_key(|index| (cost(*index, &waiting), *index)) {
            waiting.retain(|index| *index != pick);
            let lane = members.iter().filter(|(other, _)| jogs[*other].meets(&jogs[pick])).map(|(_, lane)| lane + 1).max().unwrap_or(0);
            members.push((pick, lane));
        }
        let last = members.iter().map(|(_, lane)| *lane).max().unwrap_or(0);
        found.push(Bundle { members, last, shared: (high >= low).then_some((low, high)) });
    }
    found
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
            titles: Vec::new(),
            directions: Vec::new(),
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
            titles: Vec::new(),
            directions: Vec::new(),
            labels: Vec::new(),
        }
    }

    #[test]
    fn labelled_links_side_by_side_leave_room_for_their_words() {
        // 两个节点之间来回两条线，线上的字 60 宽：两条线隔得开，字不叠
        let mut labelled = graph(2, &[(0, 1), (1, 0)]);
        labelled.labels = vec![vec2(60., 20.); 2];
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
        fan.labels = vec![vec2(60., 20.); 2];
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

    /// 0 连到子图，子图里 1 → 2 → 3，子图连到 4。
    fn framed(direction: Direction, own: Option<Direction>) -> Graph {
        let mut flow = graph(5, &[(1, 2), (2, 3)]);
        flow.direction = direction;
        flow.groups = vec![None];
        flow.titles = vec![vec2(60., 24.)];
        flow.directions = vec![own];
        for node in &mut flow.nodes[1..=3] {
            node.group = Some(0);
        }
        flow.edges.extend([(End::Node(0), End::Group(0)), (End::Group(0), End::Node(4))]);
        flow
    }

    /// b 是不是在 a 的那个方向上，两个是对齐的。
    fn follows(a: Rect, b: Rect, direction: Direction) -> bool {
        let (level, upright) = ((a.center().y - b.center().y).abs() < 0.1, (a.center().x - b.center().x).abs() < 0.1);
        match direction {
            Direction::Down => upright && a.bottom() < b.y,
            Direction::Up => upright && b.bottom() < a.y,
            Direction::Right => level && a.right() < b.x,
            Direction::Left => level && b.right() < a.x,
        }
    }

    fn same(a: &Placed, b: &Placed) -> bool {
        a.nodes == b.nodes && a.groups == b.groups && a.edges == b.edges && a.labels == b.labels
    }

    #[test]
    fn groups_run_in_their_own_direction() {
        for direction in SIDES {
            for own in SIDES {
                let placed = layout(&framed(direction, Some(own)));
                let (nodes, frame) = (&placed.nodes, placed.groups[0]);
                assert!(follows(nodes[1], nodes[2], own) && follows(nodes[2], nodes[3], own), "{direction:?} {own:?}: {nodes:?}");
                assert!(nodes[1..=3].iter().all(|node| frame.contains_rect(*node)));
                // 外面的照旧，连到子图的线停在边框上
                assert!(follows(nodes[0], frame, direction) && follows(frame, nodes[4], direction), "{direction:?} {own:?}: {nodes:?}");
                assert!(placed.edges.iter().all(|edge| edge.len() == 2 && orthogonal(edge)), "{:?}", placed.edges);
                let (enter, leave) = (placed.edges[2][1], placed.edges[3][0]);
                assert!([enter, leave].iter().all(|at| frame.expanded(0.1).contains(*at) && !frame.expanded(-0.1).contains(*at)));
            }
            // 写的和外层一样，等于没写
            assert!(same(&layout(&framed(direction, Some(direction))), &layout(&framed(direction, None))));
        }
    }

    #[test]
    fn a_link_from_inside_to_outside_cancels_the_direction() {
        for link in [(End::Node(0), End::Node(2)), (End::Node(3), End::Node(4)), (End::Group(0), End::Node(2))] {
            let (mut own, mut plain) = (framed(Direction::Down, Some(Direction::Right)), framed(Direction::Down, None));
            own.edges.push(link);
            plain.edges.push(link);
            assert!(same(&layout(&own), &layout(&plain)), "{link:?}");
        }
    }

    #[test]
    fn nested_groups_follow_the_group_around_them() {
        // 外层子图 0 横着排，里面的子图 1 装着 1、2，子图 1 连到旁边的 3
        let nested = |own: Option<Direction>, link: End| {
            let mut flow = graph(5, &[(1, 2)]);
            flow.groups = vec![None, Some(0)];
            flow.directions = vec![Some(Direction::Right), own];
            (flow.nodes[1].group, flow.nodes[2].group, flow.nodes[3].group) = (Some(1), Some(1), Some(0));
            flow.edges.extend([(link, End::Node(3)), (End::Node(0), End::Group(0)), (End::Group(0), End::Node(4))]);
            layout(&flow)
        };
        // 没写的、写了但连到框外的，跟着外层子图，不是跟着整张图
        for placed in [nested(None, End::Group(1)), nested(Some(Direction::Down), End::Node(2))] {
            assert!(follows(placed.nodes[1], placed.nodes[2], Direction::Right), "{:?}", placed.nodes);
            assert!(follows(placed.groups[1], placed.nodes[3], Direction::Right));
        }
        let placed = nested(Some(Direction::Down), End::Group(1));
        assert!(follows(placed.nodes[1], placed.nodes[2], Direction::Down), "{:?}", placed.nodes);
        assert!(follows(placed.groups[1], placed.nodes[3], Direction::Right));
        assert!(follows(placed.nodes[0], placed.groups[0], Direction::Down) && follows(placed.groups[0], placed.nodes[4], Direction::Down));
        assert!(placed.groups[0].contains_rect(placed.groups[1]));
    }

    const SIDES: [Direction; 4] = [Direction::Down, Direction::Right, Direction::Up, Direction::Left];

    /// 一串看起来随机、每次都一样的数。
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as usize % sides
        }
    }

    /// 随便连出来的图：有环、有并排的线、有嵌套的子图、有长短不一的字，也有连到子图的线。
    fn scrambled(seed: u64) -> Graph {
        let mut dice = Dice(seed);
        let count = 3 + dice.roll(12);
        let groups: Vec<Option<usize>> = (0..dice.roll(4)).map(|group| (group > 0 && dice.roll(3) == 0).then(|| dice.roll(group))).collect();
        let nodes: Vec<Node> = (0..count)
            .map(|_| Node {
                size: vec2(60. + dice.roll(180) as f32, 36. + dice.roll(70) as f32),
                group: (!groups.is_empty() && dice.roll(3) > 0).then(|| dice.roll(groups.len())),
            })
            .collect();
        // 没有节点的子图不会交给排版
        let used = (0..groups.len()).all(|group| nodes.iter().any(|node| node.group == Some(group)));
        let mut edges = Vec::new();
        for _ in 0..count + dice.roll(count) {
            let target = if used && !groups.is_empty() && dice.roll(12) == 0 { End::Group(dice.roll(groups.len())) } else { End::Node(dice.roll(count)) };
            edges.push((End::Node(dice.roll(count)), target));
        }
        let labels = edges.iter().map(|_| if dice.roll(3) == 0 { vec2(20. + dice.roll(160) as f32, 18. * (1 + dice.roll(2)) as f32) } else { vec2(0., 0.) }).collect();
        Graph {
            titles: groups.iter().map(|_| vec2(40. + dice.roll(200) as f32, 24.)).collect(),
            nodes,
            groups,
            peers: edges.iter().map(|_| dice.roll(8) == 0).collect(),
            labels,
            edges,
            direction: SIDES[dice.roll(4)],
            margin: if dice.roll(4) == 0 { 40. } else { 0. },
            directions: Vec::new(),
        }
    }

    /// 给子图写上方向，跨过这些子图边框的线大多去掉，不然都得跟着外层排。
    fn write_directions(graph: &mut Graph, seed: u64) {
        let mut dice = Dice(seed);
        graph.directions = graph.groups.iter().map(|_| (dice.roll(4) > 0).then(|| SIDES[dice.roll(4)])).collect();
        let crossing = |(from, to): (End, End)| {
            (0..graph.groups.len()).any(|group| graph.directions[group].is_some() && inside(graph, from, group) != inside(graph, to, group))
        };
        let kept: Vec<usize> = (0..graph.edges.len()).filter(|edge| !crossing(graph.edges[*edge]) || dice.roll(12) == 0).collect();
        graph.edges = kept.iter().map(|edge| graph.edges[*edge]).collect();
        graph.peers = kept.iter().map(|edge| graph.peers[*edge]).collect();
        graph.labels = kept.iter().map(|edge| graph.labels[*edge]).collect();
    }

    #[test]
    fn scrambled_graphs_keep_everything_apart() {
        let (mut lines, mut words, mut missing, mut turned) = (0, 0, 0, 0);
        // 后一半的子图写了自己的方向
        for seed in 0..1200 {
            let mut graph = scrambled(seed % 600);
            if seed >= 600 {
                write_directions(&mut graph, seed);
                turned += turned_groups(&graph).len();
            }
            let placed = layout(&graph);
            for first in 0..placed.nodes.len() {
                for second in first + 1..placed.nodes.len() {
                    assert!(!overlap(placed.nodes[first], placed.nodes[second]), "{seed}: {first} {second}");
                }
                for (group, frame) in placed.groups.iter().enumerate() {
                    if frame.w > 0. {
                        assert_eq!(within(&graph, End::Node(first), group), frame.contains_rect(placed.nodes[first]), "{seed}: {first} in {group}");
                    }
                }
            }
            for (edge, points) in placed.edges.iter().enumerate() {
                let (from, to) = graph.edges[edge];
                let nested = matches!(to, End::Group(group) if within(&graph, from, group));
                if from == to || nested {
                    continue;
                }
                lines += 1;
                if points.is_empty() {
                    missing += usize::from(!graph.peers[edge]);
                    continue;
                }
                assert!(orthogonal(points), "{seed}: {points:?}");
                let others: Vec<Rect> =
                    (0..placed.nodes.len()).filter(|node| ![from, to].contains(&End::Node(*node))).map(|node| placed.nodes[node]).collect();
                assert!(!route::blocked(points, &others), "{seed}: {from:?} {to:?} {points:?}");
                if let Some(at) = placed.labels[edge] {
                    words += 1;
                    let size = graph.labels[edge];
                    let area = |at: Vec2, size: Vec2| Rect { x: at.x - size.x / 2., y: at.y - size.y / 2., w: size.x, h: size.y };
                    let word = area(at, size);
                    let hit = placed.nodes.iter().any(|node| overlap(*node, word))
                        || (0..edge).any(|other| placed.labels[other].is_some_and(|at| overlap(area(at, graph.labels[other]), word)));
                    assert!(!hit, "{seed}: {from:?} {to:?} {word:?}");
                }
            }
        }
        assert!(lines > 3000 && words > 1000 && turned > 200, "{lines} {words} {turned}");
        // 留给调用的人找路的只能是零星几条
        assert!(missing * 50 < lines, "{missing} / {lines}");
    }
}
