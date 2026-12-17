//! 流程图排版不重叠：渲染出 SVG 后按填充色认出节点框、子图框和边标签底，再逐对检查。
//! 节点按整段文字（多行用空格连起来）认，子图按标题认；同名节点（如两个子图各有一个「Trash 1」）按个数核对。

use std::collections::HashMap;

use resvg::usvg::roxmltree;

use super::mermaid_svg_for_export;

/// 允许的误差：描边、取整带来的半个像素。
const EPS: f64 = 0.5;

#[derive(Clone, Copy, Debug)]
struct Rect {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Rect {
    fn overlaps(&self, o: &Rect) -> bool {
        self.x0 < o.x1 - EPS && o.x0 < self.x1 - EPS && self.y0 < o.y1 - EPS && o.y0 < self.y1 - EPS
    }

    fn contains(&self, o: &Rect) -> bool {
        o.x0 >= self.x0 - EPS && o.x1 <= self.x1 + EPS && o.y0 >= self.y0 - EPS && o.y1 <= self.y1 + EPS
    }

    fn contains_point(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

struct Text {
    at: (f64, f64),
    lines: Vec<String>,
}

struct Shapes {
    /// (整段文字, 框)
    nodes: Vec<(String, Rect)>,
    /// (标题, 框)
    clusters: Vec<(String, Rect)>,
    /// (行数, 底框)
    labels: Vec<(usize, Rect)>,
}

fn attr(n: &roxmltree::Node, name: &str) -> f64 {
    n.attribute(name).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

fn shapes(source: &str) -> Shapes {
    let svg = mermaid_svg_for_export(source, false).expect("diagram renders");
    let theme = mermaid_svg::Theme::default_theme();
    let doc = roxmltree::Document::parse(&svg).expect("valid svg");
    let mut texts = Vec::new();
    let mut rects = Vec::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "rect" => {
                let (x, y) = (attr(&n, "x"), attr(&n, "y"));
                let r = Rect { x0: x, y0: y, x1: x + attr(&n, "width"), y1: y + attr(&n, "height") };
                rects.push((n.attribute("fill").unwrap_or("").to_string(), r));
            }
            "text" => {
                let tspans: Vec<String> = n
                    .children()
                    .filter(|c| c.tag_name().name() == "tspan" && c.attribute("x").is_some())
                    .map(|c| c.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>().trim().to_string())
                    .collect();
                let lines = if tspans.is_empty() {
                    vec![n.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>().trim().to_string()]
                } else {
                    tspans
                };
                texts.push(Text { at: (attr(&n, "x"), attr(&n, "y")), lines });
            }
            _ => {}
        }
    }
    let text_in = |r: &Rect, near_top: bool| {
        texts
            .iter()
            .filter(|t| r.contains_point(t.at) && (!near_top || t.at.1 - r.y0 < 30.0))
            .min_by(|a, b| a.at.1.total_cmp(&b.at.1))
    };
    let mut out = Shapes { nodes: Vec::new(), clusters: Vec::new(), labels: Vec::new() };
    for (fill, r) in rects {
        if fill == theme.flow_node_fill.as_ref() {
            let name = text_in(&r, false).map(|t| t.lines.join(" ")).unwrap_or_default();
            out.nodes.push((name, r));
        } else if fill == theme.flow_cluster_fill.as_ref() {
            let title = text_in(&r, true).map(|t| t.lines.join(" ")).unwrap_or_default();
            out.clusters.push((title, r));
        } else if fill == theme.flow_label_bg.as_ref() {
            let lines = texts
                .iter()
                .filter(|t| r.contains_point(t.at))
                .map(|t| t.lines.len())
                .max()
                .unwrap_or(1);
            out.labels.push((lines, r));
        }
    }
    out
}

/// 一条 SVG 路径 `d` 采样成折线（只认 mermaid-svg 会用到的 M / L / C / Q / Z，绝对坐标）。
fn path_samples(d: &str) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let mut cur = (0.0, 0.0);
    let mut start = cur;
    let mut cmd = ' ';
    let mut nums: Vec<f64> = Vec::new();
    let flush = |cmd: char, nums: &[f64], cur: &mut (f64, f64), start: &mut (f64, f64), out: &mut Vec<(f64, f64)>| {
        let lerp = |a: (f64, f64), b: (f64, f64), t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        match cmd {
            'M' | 'L' => {
                for (i, &[px, py]) in nums.as_chunks::<2>().0.iter().enumerate() {
                    let p = (px, py);
                    if cmd == 'L' || i > 0 {
                        out.extend((1..=20).map(|k| lerp(*cur, p, k as f64 / 20.0)));
                    } else {
                        *start = p;
                        out.push(p);
                    }
                    *cur = p;
                }
            }
            'C' => {
                for c in nums.as_chunks::<6>().0 {
                    let (p0, p1, p2, p3) = (*cur, (c[0], c[1]), (c[2], c[3]), (c[4], c[5]));
                    out.extend((1..=30).map(|k| {
                        let t = k as f64 / 30.0;
                        let u = 1.0 - t;
                        let f = |a: f64, b: f64, c: f64, d: f64| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
                        (f(p0.0, p1.0, p2.0, p3.0), f(p0.1, p1.1, p2.1, p3.1))
                    }));
                    *cur = p3;
                }
            }
            'Q' => {
                for c in nums.as_chunks::<4>().0 {
                    let (p0, p1, p2) = (*cur, (c[0], c[1]), (c[2], c[3]));
                    out.extend((1..=20).map(|k| {
                        let t = k as f64 / 20.0;
                        lerp(lerp(p0, p1, t), lerp(p1, p2, t), t)
                    }));
                    *cur = p2;
                }
            }
            'Z' | 'z' => {
                out.extend((1..=20).map(|k| lerp(*cur, *start, k as f64 / 20.0)));
                *cur = *start;
            }
            _ => {}
        }
    };
    let mut token = String::new();
    for ch in d.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || ch == '.' || ch == 'e' || (ch == '-' && (token.is_empty() || token.ends_with('e'))) {
            token.push(ch);
            continue;
        }
        if !token.is_empty() {
            nums.push(token.parse().unwrap_or(0.0));
            token.clear();
        }
        if ch == '-' {
            token.push(ch);
        } else if ch.is_ascii_alphabetic() {
            flush(cmd, &nums, &mut cur, &mut start, &mut out);
            nums.clear();
            cmd = ch;
        }
    }
    flush(cmd, &nums, &mut cur, &mut start, &mut out);
    out
}

/// 连线不能穿过节点框（两端的框它只碰到边界，所以框往里收几像素再算），也不能从文字上压过去
/// （边标签有自己的不透明底，不算）。任何图表类型都适用：节点框按主题的节点填充色认，
/// 嵌在别的节点框里的（ER 实体的属性行）只算外框。
fn assert_edges_clear(source: &str) {
    let svg = mermaid_svg_for_export(source, false).expect("diagram renders");
    let theme = mermaid_svg::Theme::default_theme();
    let doc = roxmltree::Document::parse(&svg).expect("valid svg");
    let drawn = |n: &roxmltree::Node| {
        !n.ancestors().any(|a| matches!(a.tag_name().name(), "defs" | "marker"))
    };
    let mut nodes: Vec<Rect> = Vec::new();
    let mut bgs: Vec<Rect> = Vec::new();
    let mut edges: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut texts: Vec<(String, Rect)> = Vec::new();
    for n in doc.descendants().filter(|n| n.is_element() && drawn(n)) {
        match n.tag_name().name() {
            "rect" => {
                let (x, y) = (attr(&n, "x"), attr(&n, "y"));
                let r = Rect { x0: x, y0: y, x1: x + attr(&n, "width"), y1: y + attr(&n, "height") };
                let fill = n.attribute("fill").unwrap_or("");
                if fill.eq_ignore_ascii_case(&theme.flow_node_fill) {
                    nodes.push(r);
                } else if fill.eq_ignore_ascii_case(&theme.flow_label_bg) {
                    bgs.push(r);
                }
            }
            "path" if n.attribute("fill") == Some("none") && n.attribute("stroke").is_some_and(|s| s != "none") => {
                edges.push(path_samples(n.attribute("d").unwrap_or("")));
            }
            "text" => {
                let size = n.attribute("font-size").and_then(|v| v.parse().ok()).unwrap_or(14.0);
                let tspans: Vec<String> = n
                    .children()
                    .filter(|c| c.tag_name().name() == "tspan" && c.attribute("x").is_some())
                    .map(|c| c.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>())
                    .collect();
                let lines = if tspans.is_empty() {
                    vec![n.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>()]
                } else {
                    tspans
                };
                let (x, y) = (attr(&n, "x"), attr(&n, "y"));
                let step = if lines.len() > 1 { 18.0 * size / 14.0 } else { size };
                for (i, line) in lines.iter().map(|l| l.trim()).enumerate() {
                    if line.is_empty() {
                        continue;
                    }
                    // 估算字宽：半角约半个字号，全角一个字号（与 mermaid-svg 的量法同量级）
                    let w: f64 = line.chars().map(|c| if c as u32 > 0x2E80 { size } else { size * 0.5 }).sum();
                    let x0 = match n.attribute("text-anchor") {
                        Some("middle") => x - w / 2.0,
                        Some("end") => x - w,
                        _ => x,
                    };
                    let base = y - (lines.len() as f64 - 1.0) * step / 2.0 + i as f64 * step;
                    texts.push((line.to_string(), Rect { x0: x0 + 1.0, y0: base - size * 0.72, x1: x0 + w - 1.0, y1: base + size * 0.18 }));
                }
            }
            _ => {}
        }
    }
    let outer: Vec<Rect> = nodes
        .iter()
        .filter(|r| !nodes.iter().any(|o| !std::ptr::eq(*r, o) && o.contains(r) && !r.contains(o)))
        .copied()
        .collect();
    let within = |(x, y): (f64, f64), r: &Rect, inset: f64| {
        x > r.x0 + inset && x < r.x1 - inset && y > r.y0 + inset && y < r.y1 - inset
    };
    for (k, pts) in edges.iter().enumerate() {
        for r in &outer {
            let inside = pts.iter().filter(|p| within(**p, r, 5.0)).count();
            assert!(inside < 2, "edge {k} runs through the node box {r:?}");
        }
        for (t, r) in &texts {
            let centre = ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
            if bgs.iter().any(|b| within(centre, b, 0.0)) {
                continue;
            }
            let over = pts.iter().filter(|p| within(**p, r, 1.0)).count();
            assert!(over < 2, "edge {k} runs over the text {t:?}");
        }
    }
}

/// 连线端点落在节点框的同一面上时至少隔开 `gap`，且都沿法线垂直出框（端点标记才端正）：
/// 从端点沿路径走 12px 仍在法线上。
fn assert_ends_apart(source: &str, gap: f64) {
    let svg = mermaid_svg_for_export(source, false).expect("diagram renders");
    let theme = mermaid_svg::Theme::default_theme();
    let doc = roxmltree::Document::parse(&svg).expect("valid svg");
    let mut nodes: Vec<Rect> = Vec::new();
    let mut ends: Vec<((f64, f64), (f64, f64))> = Vec::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        match n.tag_name().name() {
            "rect" if n.attribute("fill").is_some_and(|f| f.eq_ignore_ascii_case(&theme.flow_node_fill)) => {
                let (x, y) = (attr(&n, "x"), attr(&n, "y"));
                nodes.push(Rect { x0: x, y0: y, x1: x + attr(&n, "width"), y1: y + attr(&n, "height") });
            }
            "path" if n.attribute("fill") == Some("none") && n.attribute("stroke").is_some_and(|s| s != "none") => {
                let pts = path_samples(n.attribute("d").unwrap_or(""));
                if pts.len() < 2 {
                    continue;
                }
                // 沿路径 12px 处的点
                let at = |pts: &[(f64, f64)]| {
                    let mut walked = 0.0;
                    for w in pts.windows(2) {
                        walked += (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
                        if walked >= 12.0 {
                            return w[1];
                        }
                    }
                    pts[pts.len() - 1]
                };
                let rev: Vec<(f64, f64)> = pts.iter().rev().copied().collect();
                ends.push((pts[0], at(&pts)));
                ends.push((rev[0], at(&rev)));
            }
            _ => {}
        }
    }
    let outer: Vec<Rect> = nodes
        .iter()
        .filter(|r| !nodes.iter().any(|o| !std::ptr::eq(*r, o) && o.contains(r) && !r.contains(o)))
        .copied()
        .collect();
    // (节点, 面, 沿面坐标)
    let mut placed: Vec<(usize, usize, f64)> = Vec::new();
    for &(e, next) in &ends {
        for (i, r) in outer.iter().enumerate() {
            let on = |v: f64, line: f64, lo: f64, hi: f64, u: f64| (v - line).abs() < 1.0 && u > lo - 1.0 && u < hi + 1.0;
            let face = if on(e.1, r.y0, r.x0, r.x1, e.0) {
                Some((0, e.0, next.0 - e.0))
            } else if on(e.1, r.y1, r.x0, r.x1, e.0) {
                Some((2, e.0, next.0 - e.0))
            } else if on(e.0, r.x0, r.y0, r.y1, e.1) {
                Some((3, e.1, next.1 - e.1))
            } else if on(e.0, r.x1, r.y0, r.y1, e.1) {
                Some((1, e.1, next.1 - e.1))
            } else {
                None
            };
            if let Some((f, t, drift)) = face {
                assert!(drift.abs() < 1.0, "end {e:?} leaves its face at a slant (drift {drift})");
                placed.push((i, f, t));
            }
        }
    }
    for (k, a) in placed.iter().enumerate() {
        for b in &placed[k + 1..] {
            if a.0 == b.0 && a.1 == b.1 {
                assert!((a.2 - b.2).abs() >= gap - 0.5, "ends {:.1} and {:.1} on one face are too close", a.2, b.2);
            }
        }
    }
}

/// 一串节点（按整段文字认）的中心是否落在同一条线上：`across` 为真比横坐标（上下排的图），否则比纵坐标。
fn assert_lined_up(source: &str, chain: &[&str], across: bool) {
    let s = shapes(source);
    let centre = |name: &str| {
        let (_, r) = s
            .nodes
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("node {name:?} not drawn"));
        if across { (r.x0 + r.x1) / 2.0 } else { (r.y0 + r.y1) / 2.0 }
    };
    let first = centre(chain[0]);
    for name in &chain[1..] {
        let c = centre(name);
        assert!((c - first).abs() <= EPS, "{name:?} at {c} is off the line of {:?} at {first}", chain[0]);
    }
}

/// 检查一张图：`members` 是每个子图（按标题）该框住的全部节点（含嵌套子图里的）。
fn assert_clean(source: &str, members: &[(&str, &[&str])]) {
    let s = shapes(source);
    assert!(!s.nodes.is_empty(), "no nodes found");

    for (i, (na, a)) in s.nodes.iter().enumerate() {
        for (nb, b) in &s.nodes[i + 1..] {
            assert!(!a.overlaps(b), "nodes overlap: {na:?} {a:?} / {nb:?} {b:?}");
        }
    }

    for (li, (lines, l)) in s.labels.iter().enumerate() {
        for (name, n) in &s.nodes {
            assert!(!l.overlaps(n), "edge label {l:?} covers node {name:?}");
        }
        for (_, m) in &s.labels[li + 1..] {
            assert!(!l.overlaps(m), "edge labels overlap: {l:?} / {m:?}");
        }
        // 每行至少 18px 高：多行标签的底框要盖住所有行
        assert!(l.y1 - l.y0 >= 18.0 * *lines as f64 - EPS, "label background too short for {lines} lines: {l:?}");
    }

    assert_eq!(s.clusters.len(), members.len(), "cluster count: {:?}", s.clusters.iter().map(|c| &c.0).collect::<Vec<_>>());
    for (title, expected) in members {
        let (_, frame) = s
            .clusters
            .iter()
            .find(|(t, _)| t == title)
            .unwrap_or_else(|| panic!("cluster {title:?} not drawn: {:?}", s.clusters.iter().map(|c| &c.0).collect::<Vec<_>>()));
        let mut want: HashMap<&str, usize> = HashMap::new();
        for m in *expected {
            *want.entry(m).or_default() += 1;
        }
        for (name, _) in &s.nodes {
            want.entry(name.as_str()).or_default();
        }
        for (name, count) in want {
            let same: Vec<&Rect> = s.nodes.iter().filter(|(n, _)| n == name).map(|(_, r)| r).collect();
            assert!(same.len() >= count, "node {name:?} not drawn");
            let inside = same.iter().filter(|r| frame.contains(r)).count();
            let touching = same.iter().filter(|r| frame.overlaps(r)).count();
            assert_eq!(inside, count, "cluster {title:?} should hold {count} × {name:?}, holds {inside}");
            assert_eq!(touching, count, "{name:?} drawn across the frame of {title:?}");
        }
    }

    // 子图框要么互不相交，要么一个完整套住另一个
    for (i, (ta, a)) in s.clusters.iter().enumerate() {
        for (tb, b) in &s.clusters[i + 1..] {
            assert!(
                !a.overlaps(b) || a.contains(b) || b.contains(a),
                "clusters {ta:?} and {tb:?} overlap without nesting"
            );
        }
    }
}

const ARCHITECTURE: &str = r#"flowchart LR
    subgraph MainPlaybook["Primary Playbook: SO{C}² Heartbeat"]
        A["Cron Scheduler\n(Scheduled Trigger)"] --> B["Generate Body\n(Expression Evaluator\nBuild OCSF Fields)"]
        B --> C["Send Heartbeat\n(HTTP Client Processor\nHTTPS + mTLS POST)"]
        C -->|"HTTP 2xx Success"| D["Notify Team\n(Success Confirmation Email)"]
        D --> E["Trash 1\n(End)"]
    end

    C -->|"HTTPS + mTLS\nTCP 10001 /ingest/http"| SOC2["SO{C}² Alert Ingestion Gateway\n(siem-tip-soc-test.eid.local)"]

    C -.->|"Timeout / mTLS Failure / Non-2xx\nRouted to Error Records"| ERR["Write to Another Pipeline\n(SDC RPC -> localhost:22222\nappId: soc2_error_notify)"]

    subgraph ErrorPlaybook["Error Notification Playbook: SO{C}² Heartbeat ERROR Email Notify"]
        F["SDC RPC\n(Listening on Port 22222)"] --> G["Notify Team\n(Failure Alert Email)"]
        G --> H["Trash 1\n(End)"]
    end

    ERR -->|"Error Record Transfer via RPC"| F
    D -->|"SMTP 587"| SMTP["Mail Relay Server\n(smtp.eid.local)"]
    G -->|"SMTP 587"| SMTP
"#;

#[test]
fn architecture_flowchart_lr_with_two_subgraphs_lays_out_cleanly() {
    assert_clean(
        ARCHITECTURE,
        &[
            (
                "Primary Playbook: SO{C}² Heartbeat",
                &[
                    "Cron Scheduler (Scheduled Trigger)",
                    "Generate Body (Expression Evaluator Build OCSF Fields)",
                    "Send Heartbeat (HTTP Client Processor HTTPS + mTLS POST)",
                    "Notify Team (Success Confirmation Email)",
                    "Trash 1 (End)",
                ],
            ),
            (
                "Error Notification Playbook: SO{C}² Heartbeat ERROR Email Notify",
                &["SDC RPC (Listening on Port 22222)", "Notify Team (Failure Alert Email)", "Trash 1 (End)"],
            ),
        ],
    );
}

#[test]
fn top_down_subgraphs_keep_outside_nodes_out() {
    let src = r#"flowchart TB
    subgraph S1["Ingest"]
        A[Source] -->|raw events\nbatch| B[Parser]
        B --> C[Validator]
    end
    subgraph S2["Store"]
        D[Database] --> E[Index]
    end
    X[External API] -->|push| B
    C -->|valid| D
    C -.->|invalid\nrecords| Y[Dead letter]
    E --> Z[Search UI]
    X --> Z
"#;
    assert_clean(
        src,
        &[("Ingest", &["Source", "Parser", "Validator"]), ("Store", &["Database", "Index"])],
    );    // 一对一的连线拉直：标签→Database→Index 一条竖线，Parser→Validator 一条竖线
    assert_lined_up(src, &["Database", "Index"], true);
    assert_lined_up(src, &["Parser", "Validator"], true);
}

#[test]
fn nested_subgraphs_nest_without_crossing() {
    let src = r#"flowchart LR
    subgraph Outer["Outer system"]
        subgraph Inner1["Inner one"]
            A1[Alpha] --> A2[Beta]
        end
        subgraph Inner2["Inner two"]
            B1[Gamma] --> B2[Delta]
        end
        A2 -->|handoff| B1
        M[Middle] --> A1
    end
    Start[Start] --> M
    B2 -->|done| End[End]
    Start -->|bypass| End
"#;
    assert_clean(
        src,
        &[
            ("Outer system", &["Alpha", "Beta", "Gamma", "Delta", "Middle"]),
            ("Inner one", &["Alpha", "Beta"]),
            ("Inner two", &["Gamma", "Delta"]),
        ],
    );
}

#[test]
fn many_labelled_edges_between_the_same_ranks_get_their_own_room() {
    let src = r#"flowchart TD
    A[Router] -->|GET /users| B[Users]
    A -->|POST /users\ncreate| B
    A -->|GET /orders| C[Orders]
    A -->|DELETE /orders/:id| C
    A -->|GET /health| D[Health]
    A -->|PUT /config| D
    B -->|query| E[DB]
    C -->|query| E
"#;
    assert_clean(src, &[]);
    assert_eq!(shapes(src).labels.len(), 8);
}

#[test]
fn one_to_one_chains_run_straight() {
    assert_lined_up(
        ARCHITECTURE,
        &[
            "Cron Scheduler (Scheduled Trigger)",
            "Generate Body (Expression Evaluator Build OCSF Fields)",
            "Send Heartbeat (HTTP Client Processor HTTPS + mTLS POST)",
        ],
        false,
    );
    // 框外的 Write to Another Pipeline 经标签进错误子图，一路到 Notify Team 都在一条横线上
    assert_lined_up(
        ARCHITECTURE,
        &[
            "Write to Another Pipeline (SDC RPC -> localhost:22222 appId: soc2_error_notify)",
            "SDC RPC (Listening on Port 22222)",
            "Notify Team (Failure Alert Email)",
        ],
        false,
    );
}

const STATE: &str = r#"stateDiagram-v2
    [*] --> Idle
    Idle --> Connecting : connect()\nretry=3
    Connecting --> Connected : handshake ok
    Connecting --> Failed : timeout / TLS error
    Failed --> Idle : reset
    state Connected {
        [*] --> Authenticating
        Authenticating --> Ready : token valid
        Authenticating --> Locked : 3 bad tokens
        Ready --> Busy : request
        Busy --> Ready : response
        state Busy {
            [*] --> Sending
            Sending --> Waiting : sent
            Waiting --> [*] : reply
        }
    }
    Connected --> Closing : close()
    Locked --> Closing : admin unlock
    Closing --> [*]
    note right of Failed : backoff 2^n seconds
"#;

const STATE_CHOICE_FORK: &str = r#"stateDiagram-v2
    [*] --> Draft
    Draft --> Review : submit
    state check <<choice>>
    Review --> check
    check --> Approved : score >= 80
    check --> Rejected : score < 80
    Rejected --> Draft : revise
    state fork1 <<fork>>
    Approved --> fork1
    fork1 --> Publish
    fork1 --> Notify
    state join1 <<join>>
    Publish --> join1
    Notify --> join1
    join1 --> Archived
    state Notify {
        [*] --> Email
        Email --> Slack : sent
        --
        [*] --> Audit
        Audit --> [*] : logged
    }
    Archived --> [*]
"#;

const CLASS: &str = r#"classDiagram
    namespace Domain {
        class Order {
            +String id
            +List~LineItem~ items
            +Money total()
            +void addItem(Product p, int qty)
        }
        class LineItem {
            +int quantity
            +Money price
        }
        class Product {
            +String sku
            +String name
        }
    }
    namespace Infra {
        class OrderRepository {
            <<interface>>
            +save(Order o)
            +findById(String id) Order
        }
        class SqlOrderRepository {
            -Connection conn
            +save(Order o)
        }
    }
    class OrderService {
        +placeOrder(Cart c) Order
    }
    Order "1" *-- "many" LineItem : contains
    LineItem "*" --> "1" Product : refers to
    OrderRepository <|.. SqlOrderRepository : implements
    OrderService --> OrderRepository : persists via
    OrderService ..> Order : creates
    OrderService --> Product : looks up\nprice
"#;

const CLASS_MULTIPLICITY: &str = r#"classDiagram
    class Animal {
        <<abstract>>
        +String name
        +int age
        +makeSound()* void
    }
    class Dog {
        +String breed
        +fetch() void
    }
    class Cat {
        +bool indoor
        +purr() void
    }
    class Owner {
        +String name
        +adopt(Animal a)
    }
    class Vet {
        +treat(Animal a) Report
    }
    class Report
    class Clinic
    Animal <|-- Dog
    Animal <|-- Cat
    Owner "1" --> "0..*" Animal : owns
    Vet "1..*" --> "*" Animal : treats
    Vet ..> Report : writes
    Clinic "1" o-- "1..*" Vet : employs
    Clinic "1" *-- "*" Report : archives
    Owner "*" -- "*" Clinic : visits
    Dog --> Dog : plays with
"#;

const CLASS_NAMESPACES: &str = r#"classDiagram
    namespace Api {
        class Controller
        class Validator
        class Mapper
    }
    namespace Core {
        class Service
        class Policy
        class Entity
    }
    class Logger
    class Cache
    class Metrics
    Controller --> Validator
    Controller --> Service : calls
    Validator --> Policy : checks
    Mapper --> Entity : maps
    Service --> Entity
    Service --> Cache : reads
    Logger <-- Controller
    Logger <-- Service
    Metrics <-- Mapper
    Policy --> Cache
    Cache --> Metrics
"#;

const ER: &str = r#"erDiagram
    CUSTOMER ||--o{ ORDER : "places"
    CUSTOMER ||--o{ ADDRESS : "ships to"
    ORDER ||--|{ LINE_ITEM : "contains"
    PRODUCT ||--o{ LINE_ITEM : "ordered in"
    ORDER }o--|| PAYMENT : "paid by"
    PRODUCT }o--|| CATEGORY : "belongs to"
    CUSTOMER {
        string id PK
        string email UK
        string name
    }
    ORDER {
        string id PK
        string customer_id FK
        date placed_at
        decimal total
    }
    LINE_ITEM {
        string order_id FK
        string product_id FK
        int quantity
    }
    PRODUCT {
        string sku PK
        string name
        decimal price
    }
"#;

const ER_SELF_AND_MANY: &str = r#"erDiagram
    EMPLOYEE ||--o{ EMPLOYEE : "manages"
    EMPLOYEE }|--|| DEPARTMENT : "works in"
    DEPARTMENT ||--o{ PROJECT : "runs"
    EMPLOYEE }o--o{ PROJECT : "assigned to"
    PROJECT ||--|{ TASK : "has"
    TASK }o--|| EMPLOYEE : "owned by"
    TASK }o--o{ TAG : "labelled"
    DEPARTMENT ||--|| BUDGET : "funded by"
    EMPLOYEE {
        int id PK
        string name
        int manager_id FK
        int dept_id FK
    }
    TASK {
        int id PK
        int project_id FK
        string title
        string status
    }
"#;

#[test]
fn edges_keep_off_nodes_and_text_in_every_graph_type() {
    for (name, src) in [
        ("architecture", ARCHITECTURE),
        ("state", STATE),
        ("state with choice and fork", STATE_CHOICE_FORK),
        ("class", CLASS),
        ("class with multiplicities", CLASS_MULTIPLICITY),
        ("class namespaces", CLASS_NAMESPACES),
        ("er", ER),
        ("er with a self relation", ER_SELF_AND_MANY),
    ] {
        eprintln!("checking {name}");
        assert_edges_clear(src);
    }
}

#[test]
fn class_namespaces_hold_only_their_classes() {
    // 命名空间以前排完版才按成员外接矩形补框：Api 与 Core 两框大面积重叠，框外的类落进框里
    assert_clean(
        CLASS_NAMESPACES,
        &[("Api", &["Controller", "Validator", "Mapper"]), ("Core", &["Service", "Policy", "Entity"])],
    );
}

#[test]
fn er_and_class_ends_spread_along_faces_and_leave_square() {
    // 以前几条边从相近方向进同一个实体，端点挤在一起，鱼尾和箭头斜着叠在一起
    for (name, src) in [
        ("er", ER),
        ("er with a self relation", ER_SELF_AND_MANY),
        ("class", CLASS),
        ("class with multiplicities", CLASS_MULTIPLICITY),
        ("class namespaces", CLASS_NAMESPACES),
    ] {
        eprintln!("checking {name}");
        assert_ends_apart(src, 28.0);
    }
}
