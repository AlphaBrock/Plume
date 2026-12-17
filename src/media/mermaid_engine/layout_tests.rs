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
