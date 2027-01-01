//! 时序图逐步播放：从 Mermaid 语法树算出有哪些步骤、有哪几种情况、每种情况依次走哪些步骤
//! （方案见 `docs/design/SEQUENCE_PLAYBACK_DESIGN.md`）。
//!
//! 播放规则只在这里实现一份。步骤、参与者的序号和引擎图里的 `plume-step-N`、`plume-actor-N` 一致
//! （`mermaid_svg::Theme::step_ids`），两边都按源码顺序从 0 数。

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use mermaid_svg::ast::{AltBranch, ArrowKind, SequenceDiagram, SequenceItem};
use mermaid_svg::{Diagram, plain_label};
use serde_json::{Value, json};

use crate::ui::i18n::Locale;

/// 情况不超过这么多种就全部列出来；再多就按分支框一个一个选
const MAX_FLAT_CASES: usize = 6;

/// 一张能逐步播放的时序图
#[derive(Debug, PartialEq)]
pub struct Playback {
    pub title: Option<String>,
    /// 参与者的显示名
    pub actors: Vec<String>,
    pub steps: Vec<Step>,
    /// 要选走哪一支的分支框，外层在前
    pub forks: Vec<Fork>,
}

/// 一条消息或一条注释
#[derive(Debug, PartialEq)]
pub struct Step {
    pub text: String,
    /// 消息的发送方，或注释所在的参与者
    pub from: Vec<usize>,
    /// 消息的接收方；注释没有
    pub to: Option<usize>,
    /// 丢失的消息（`-x`、`--x`）
    pub failed: bool,
    /// 在哪些分支里，外层在前
    within: Vec<(usize, usize)>,
    pub hint: Option<Hint>,
    pub change: Option<Change>,
}

/// 步骤在循环或并行框里：只走一遍，靠这个说明
#[derive(Debug, Clone, PartialEq)]
pub enum Hint {
    Loop(String),
    Parallel(String),
}

/// 注释里写的「名称 旧值 → 新值」
#[derive(Debug, PartialEq)]
pub struct Change {
    /// 不同参与者有同名数据时，前面带上参与者
    pub name: String,
    pub old: String,
    pub new: String,
}

#[derive(Debug, PartialEq)]
pub struct Fork {
    /// 可以选的走法，第一个是默认的
    options: Vec<Pick>,
    within: Vec<(usize, usize)>,
    /// 框里第一步的序号
    start: usize,
    /// `break`：走进去以后，从这一步起都不走了
    stop: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
enum Pick {
    /// 走第几支，以及它的标签
    Branch(usize, String),
    /// 不走：`opt`，或没有 `else` 的 `alt`
    Skip(String),
    /// 没有意外：`critical` 不进 `option`，`break` 没触发
    Normal,
}

impl Pick {
    fn branch(&self) -> Option<usize> {
        match self {
            Self::Branch(n, _) => Some(*n),
            _ => None,
        }
    }

    fn name(&self, locale: Locale) -> String {
        match self {
            Self::Branch(n, label) if label.is_empty() => locale.format("playback_case_n", "n", &(n + 1)),
            Self::Branch(_, label) => label.clone(),
            Self::Skip(label) if label.is_empty() => locale.text("playback_skip").to_string(),
            Self::Skip(label) => locale.format("playback_skip_named", "name", label),
            Self::Normal => locale.text("playback_normal").to_string(),
        }
    }
}

/// 一种情况：经过的分支，以及依次走哪些步骤
#[derive(Debug, PartialEq)]
struct Case {
    picks: Vec<Pick>,
    route: Vec<usize>,
}

impl Playback {
    /// 不是时序图、写错了、或者不到两步的返回 `None`
    pub fn from_source(source: &str) -> Option<Self> {
        let source = source.trim().to_string();
        // 解析器遇到不支持的写法会 panic，和出图时一样兜住
        let diagram = catch_unwind(AssertUnwindSafe(move || mermaid_svg::parse(&source).ok())).ok()??;
        match diagram {
            Diagram::Sequence(d) if !d.zenuml => Self::from_diagram(&d),
            _ => None,
        }
    }

    fn from_diagram(d: &SequenceDiagram) -> Option<Self> {
        let mut walk = Walk {
            index: d.participants.iter().enumerate().map(|(i, p)| (p.id.as_str(), i)).collect(),
            steps: Vec::new(),
            forks: Vec::new(),
            within: Vec::new(),
            hints: Vec::new(),
        };
        walk.items(&d.items);
        let (mut steps, forks) = (walk.steps, walk.forks);
        if steps.len() < 2 {
            return None;
        }
        let actors: Vec<String> = d.participants.iter().map(|p| plain_label(&p.display)).collect();
        name_data_by_owner(&mut steps, &actors);
        let title = d.title.as_deref().map(plain_label).filter(|t| !t.is_empty());
        Some(Self { title, actors, steps, forks })
    }

    /// 全部情况；超过 [`MAX_FLAT_CASES`] 种返回 `None`
    fn cases(&self) -> Option<Vec<Case>> {
        let mut out = Vec::new();
        self.expand(0, &mut Vec::new(), &mut Vec::new(), None, &mut out).then_some(out)
    }

    /// 从第 `i` 个分支框起逐个试每种走法；走不到的框不占一种情况。太多了返回 `false`
    fn expand(
        &self,
        i: usize,
        chosen: &mut Vec<Option<usize>>,
        picks: &mut Vec<Pick>,
        stop: Option<usize>,
        out: &mut Vec<Case>,
    ) -> bool {
        let Some(fork) = self.forks.get(i) else {
            if out.len() == MAX_FLAT_CASES {
                return false;
            }
            let end = stop.unwrap_or(self.steps.len());
            let route = (0..end).filter(|&s| passes(&self.steps[s].within, chosen)).collect();
            out.push(Case { picks: picks.clone(), route });
            return true;
        };
        if stop.is_some_and(|s| fork.start >= s) || !passes(&fork.within, chosen) {
            chosen.push(None);
            let ok = self.expand(i + 1, chosen, picks, stop, out);
            chosen.pop();
            return ok;
        }
        fork.options.iter().all(|pick| {
            let stop = match pick.branch() {
                Some(_) => fork.stop.or(stop),
                None => stop,
            };
            chosen.push(pick.branch());
            picks.push(pick.clone());
            let ok = self.expand(i + 1, chosen, picks, stop, out);
            picks.pop();
            chosen.pop();
            ok
        })
    }

    /// 给导出的网页用，字段说明见 `export/playback.js`
    pub fn to_json(&self, locale: Locale) -> Value {
        let cases = self.cases();
        let steps: Vec<Value> = self
            .steps
            .iter()
            .map(|s| {
                let mut step = json!({ "text": s.text, "from": s.from });
                if let Some(to) = s.to {
                    step["to"] = json!(to);
                }
                if s.failed {
                    step["bad"] = json!(true);
                }
                if let Some(hint) = &s.hint {
                    step["hint"] = json!(hint.text(locale));
                }
                if let Some(c) = &s.change {
                    step["data"] = json!([c.name, c.old, c.new]);
                }
                if cases.is_none() {
                    step["in"] = json!(s.within);
                }
                step
            })
            .collect();
        let mut out = json!({ "actors": self.actors, "steps": steps });
        if let Some(title) = &self.title {
            out["title"] = json!(title);
        }
        match cases {
            Some(cases) => {
                let list = cases.iter().map(|c| json!({ "name": case_name(&c.picks, locale), "route": c.route }));
                out["cases"] = list.collect();
            }
            None => {
                let forks = self.forks.iter().map(|f| {
                    let options = f.options.iter().map(|p| json!({ "name": p.name(locale), "branch": p.branch() }));
                    json!({ "options": options.collect::<Vec<_>>(), "in": f.within, "start": f.start, "stop": f.stop })
                });
                out["forks"] = forks.collect();
            }
        }
        out
    }
}

/// 外层分支是不是都选中了
fn passes(within: &[(usize, usize)], chosen: &[Option<usize>]) -> bool {
    within.iter().all(|&(fork, branch)| chosen.get(fork).copied().flatten() == Some(branch))
}

/// 「有货，付款失败」；没有意外的分支不写，除非整条路都没有意外
fn case_name(picks: &[Pick], locale: Locale) -> String {
    let named: Vec<String> = picks.iter().filter(|p| **p != Pick::Normal).map(|p| p.name(locale)).collect();
    if named.is_empty() {
        return Pick::Normal.name(locale);
    }
    named.join(locale.text("playback_case_join"))
}

impl Hint {
    fn text(&self, locale: Locale) -> String {
        match self {
            Self::Loop(label) if label.is_empty() => locale.text("playback_loop").to_string(),
            Self::Loop(label) => locale.format("playback_loop_named", "name", label),
            Self::Parallel(label) if label.is_empty() => locale.text("playback_parallel").to_string(),
            Self::Parallel(label) => locale.format("playback_parallel_named", "name", label),
        }
    }
}

struct Walk<'a> {
    index: HashMap<&'a str, usize>,
    steps: Vec<Step>,
    forks: Vec<Fork>,
    within: Vec<(usize, usize)>,
    hints: Vec<Hint>,
}

impl Walk<'_> {
    fn items(&mut self, items: &[SequenceItem]) {
        for item in items {
            match item {
                SequenceItem::Message(m) => {
                    let (from, to) = (self.actor(&m.from), self.actor(&m.to));
                    let failed = matches!(m.arrow, ArrowKind::Cross | ArrowKind::DashedCross);
                    self.step(&m.text, from, to.first().copied(), failed);
                }
                SequenceItem::Note(n) => {
                    let on = n.participants.iter().flat_map(|id| self.actor(id)).collect();
                    self.step(&n.text, on, None, false);
                }
                SequenceItem::Alt(branches) => {
                    let mut options = branch_picks(branches);
                    if let [only] = branches.as_slice() {
                        options.push(Pick::Skip(plain_label(&only.label)));
                    }
                    let fork = self.open_fork(options);
                    for (n, b) in branches.iter().enumerate() {
                        self.branch(fork, n, &b.items);
                    }
                }
                SequenceItem::Opt(b) => {
                    let label = plain_label(&b.label);
                    let fork = self.open_fork(vec![Pick::Branch(0, label.clone()), Pick::Skip(label)]);
                    self.branch(fork, 0, &b.items);
                }
                SequenceItem::Break(b) => {
                    let fork = self.open_fork(vec![Pick::Normal, Pick::Branch(0, plain_label(&b.label))]);
                    self.branch(fork, 0, &b.items);
                    self.forks[fork].stop = Some(self.steps.len());
                }
                // 正常步骤一定走；每个 option 是多出来的一种情况
                SequenceItem::Critical(branches) => {
                    let Some((body, options)) = branches.split_first() else { continue };
                    self.items(&body.items);
                    if !options.is_empty() {
                        let mut picks = vec![Pick::Normal];
                        picks.extend(branch_picks(options));
                        let fork = self.open_fork(picks);
                        for (n, b) in options.iter().enumerate() {
                            self.branch(fork, n, &b.items);
                        }
                    }
                }
                SequenceItem::Loop(b) => self.hinted(Hint::Loop(plain_label(&b.label)), &b.items),
                SequenceItem::Par(branches) => {
                    for b in branches {
                        self.hinted(Hint::Parallel(plain_label(&b.label)), &b.items);
                    }
                }
                SequenceItem::Rect(r) => self.items(&r.items),
                _ => {}
            }
        }
    }

    fn actor(&self, id: &str) -> Vec<usize> {
        self.index.get(id).copied().into_iter().collect()
    }

    fn step(&mut self, text: &str, from: Vec<usize>, to: Option<usize>, failed: bool) {
        let text = plain_label(text);
        let change = if to.is_none() { parse_change(&text) } else { None };
        let (within, hint) = (self.within.clone(), self.hints.last().cloned());
        self.steps.push(Step { text, from, to, failed, within, hint, change });
    }

    fn open_fork(&mut self, options: Vec<Pick>) -> usize {
        self.forks.push(Fork { options, within: self.within.clone(), start: self.steps.len(), stop: None });
        self.forks.len() - 1
    }

    fn branch(&mut self, fork: usize, n: usize, items: &[SequenceItem]) {
        self.within.push((fork, n));
        self.items(items);
        self.within.pop();
    }

    fn hinted(&mut self, hint: Hint, items: &[SequenceItem]) {
        self.hints.push(hint);
        self.items(items);
        self.hints.pop();
    }
}

fn branch_picks(branches: &[AltBranch]) -> Vec<Pick> {
    branches.iter().enumerate().map(|(n, b)| Pick::Branch(n, plain_label(&b.label))).collect()
}

/// 整条注释写成「名称 旧值 → 新值」才算数据变化；新旧值里不能有空格，免得把普通句子认成数据
fn parse_change(text: &str) -> Option<Change> {
    let (left, new) = ["→", "->", "=>"].iter().find_map(|arrow| text.split_once(arrow))?;
    let (name, old) = left.trim_end().rsplit_once(char::is_whitespace)?;
    let (name, new) = (name.trim(), new.trim());
    if name.is_empty() || new.is_empty() || new.contains(char::is_whitespace) || new.contains('→') {
        return None;
    }
    Some(Change { name: name.to_string(), old: old.to_string(), new: new.to_string() })
}

/// 同一个名称出现在不同参与者上时是几份不同的数据，名字前加上参与者区分开
fn name_data_by_owner(steps: &mut [Step], actors: &[String]) {
    let mut owners: HashMap<String, Vec<Vec<usize>>> = HashMap::new();
    for s in steps.iter() {
        if let Some(c) = &s.change {
            let list = owners.entry(c.name.clone()).or_default();
            if !list.contains(&s.from) {
                list.push(s.from.clone());
            }
        }
    }
    for s in steps {
        if let Some(c) = &mut s.change
            && owners.get(&c.name).is_some_and(|o| o.len() > 1)
        {
            let who: Vec<&str> = s.from.iter().filter_map(|&i| actors.get(i)).map(String::as_str).collect();
            c.name = format!("{} · {}", who.join("、"), c.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(body: &str) -> Playback {
        Playback::from_source(&format!("sequenceDiagram\n{body}")).expect("playable")
    }

    /// 每种情况：名称，以及走过的步骤文字
    fn cases(p: &Playback) -> Vec<(String, String)> {
        let cases = p.cases().expect("few enough cases");
        let text = |c: &Case| c.route.iter().map(|&i| p.steps[i].text.as_str()).collect::<Vec<_>>().join(" ");
        cases.iter().map(|c| (case_name(&c.picks, Locale::Chinese), text(c))).collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn nested_alternatives_become_named_cases() {
        let p = play("A->>B: 1\nalt 有货\nB->>A: 2\nalt 付款成功\nA->>B: 3\nelse 付款失败\nB--xA: 4\nend\nelse 缺货\nB-xA: 5\nend\nA->>B: 6\n");
        assert_eq!(cases(&p), pairs(&[("有货，付款成功", "1 2 3 6"), ("有货，付款失败", "1 2 4 6"), ("缺货", "1 5 6")]));
        assert_eq!(p.steps.iter().map(|s| s.failed).collect::<Vec<_>>(), [false, false, false, true, true, false]);
    }

    #[test]
    fn optional_parts_can_be_skipped_and_unnamed_branches_get_numbers() {
        let p = play("A->>B: 1\nopt 记住我\nA->>B: 2\nend\n");
        assert_eq!(cases(&p), pairs(&[("记住我", "1 2"), ("跳过：记住我", "1")]));
        let p = play("A->>B: 1\nalt 有优惠券\nA->>B: 2\nend\n");
        assert_eq!(cases(&p), pairs(&[("有优惠券", "1 2"), ("跳过：有优惠券", "1")]));
        let p = play("A->>B: 1\nalt\nA->>B: 2\nelse\nA->>B: 3\nend\n");
        assert_eq!(cases(&p), pairs(&[("情况 1", "1 2"), ("情况 2", "1 3")]));
    }

    #[test]
    fn a_break_ends_the_flow_and_hides_later_branches() {
        let p = play("A->>B: 1\nbreak 超时\nB--xA: 2\nend\nA->>B: 3\nalt 甲\nA->>B: 4\nelse 乙\nA->>B: 5\nend\n");
        assert_eq!(cases(&p), pairs(&[("甲", "1 3 4"), ("乙", "1 3 5"), ("超时", "1 2")]));
        // 分支里的 break 只在走进那个分支时有效
        let p = play("alt 甲\nA->>B: 1\nbreak 出错\nA->>B: 2\nend\nelse 乙\nA->>B: 3\nend\nA->>B: 4\n");
        assert_eq!(cases(&p), pairs(&[("甲", "1 4"), ("甲，出错", "1 2"), ("乙", "3 4")]));
    }

    #[test]
    fn critical_always_runs_and_each_option_is_extra() {
        let p = play("critical 连接\nA->>B: 1\noption 超时\nA->>B: 2\noption 拒绝\nA->>B: 3\nend\nA->>B: 4\n");
        assert_eq!(cases(&p), pairs(&[("正常", "1 4"), ("超时", "1 2 4"), ("拒绝", "1 3 4")]));
        let p = play("critical 连接\nA->>B: 1\nend\nA->>B: 2\n");
        assert_eq!(cases(&p), pairs(&[("正常", "1 2")]));
    }

    #[test]
    fn loops_and_parallel_parts_run_once_with_a_hint() {
        let p = play("loop 每 5 秒\nA->>B: 1\nend\npar_over\nA->>B: 2\nand 邮件\nA->>B: 3\nend\nrect rgb(1,2,3)\nA->>B: 4\nend\n");
        assert_eq!(cases(&p), pairs(&[("正常", "1 2 3 4")]));
        let hints: Vec<Option<String>> = p.steps.iter().map(|s| s.hint.as_ref().map(|h| h.text(Locale::Chinese))).collect();
        assert_eq!(hints, [Some("循环：每 5 秒".into()), Some("同时进行".into()), Some("同时进行：邮件".into()), None]);
    }

    #[test]
    fn notes_written_as_old_to_new_are_data() {
        let change = |t: &str| parse_change(t).map(|c| (c.name, c.old, c.new));
        let got = |n: &str, a: &str, b: &str| Some((n.to_string(), a.to_string(), b.to_string()));
        assert_eq!(change("可售库存 5 → 4"), got("可售库存", "5", "4"));
        assert_eq!(change("order status paid->shipped"), got("order status", "paid", "shipped"));
        assert_eq!(change("余额 ¥99 => ¥0"), got("余额", "¥99", "¥0"));
        for plain in ["普通注释", "5 → 4", "先查库存 → 再扣款 然后发货", "状态 a → b → c", "库存 5 →"] {
            assert_eq!(change(plain), None, "{plain}");
        }
        // 消息里这样写不算
        let p = play("participant A as 甲\nparticipant B as 乙\nA->>B: x 1 → 2\nNote over A: 余额 9 → 0\nNote over B: 余额 0 → 9\nNote over B: 单号 无 → 7\n");
        let names: Vec<Option<&str>> = p.steps.iter().map(|s| s.change.as_ref().map(|c| c.name.as_str())).collect();
        assert_eq!(names, [None, Some("甲 · 余额"), Some("乙 · 余额"), Some("单号")]);
    }

    #[test]
    fn many_cases_are_chosen_fork_by_fork() {
        let body: String = (0..3).map(|i| format!("alt 甲{i}\nA->>B: a{i}\nelse 乙{i}\nA->>B: b{i}\nend\n")).collect();
        let p = play(&body);
        assert!(p.cases().is_none());
        let json = p.to_json(Locale::Chinese);
        assert!(json.get("cases").is_none());
        assert_eq!(json["forks"].as_array().map(Vec::len), Some(3));
        assert_eq!(json["forks"][1]["options"][1], json!({ "name": "乙1", "branch": 1 }));
        assert_eq!(json["steps"][3]["in"], json!([[1, 1]]));
        // 很多分支也马上能判断出来，不会真的全展开
        let body: String = (0..40).map(|i| format!("opt {i}\nA->>B: {i}\nend\n")).collect();
        assert!(play(&body).cases().is_none());
    }

    #[test]
    fn text_is_what_the_reader_sees() {
        let p = play("participant A as 前端<br/>页面\nA->>B: <b>提交</b><br/>订单 #35;1\nB-->>A: a < b & \"c\"\n");
        assert_eq!(p.actors, ["前端 页面", "B"]);
        assert_eq!(p.steps[0].text, "提交 订单 #1");
        assert_eq!(p.steps[1].text, "a < b & \"c\"");
    }

    #[test]
    fn only_sequence_diagrams_with_something_to_step_through() {
        for src in ["", "flowchart LR\nA-->B", "sequenceDiagram\nA->>B: 1", "sequenceDiagram\nalt", "zenuml\nA.b()\nA.c()"] {
            assert_eq!(Playback::from_source(src), None, "{src}");
        }
        let p = Playback::from_source("---\ntitle: 下单\n---\n%% 说明\nsequenceDiagram\nA->>B: 1\nB->>A: 2").unwrap();
        assert_eq!(p.title.as_deref(), Some("下单"));
    }

    /// 语法树数出来的步骤、参与者和图里的编号一一对应；不要编号时图和以前一样
    #[test]
    fn numbers_match_the_drawing_for_every_engine_sample() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/mermaid-svg-0.8.0/samples/sequence");
        let mut theme = mermaid_svg::Theme::default_theme();
        let mut seen = 0;
        for file in std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "mmd")) {
            let src = std::fs::read_to_string(&file).unwrap();
            theme.step_ids = false;
            let plain = mermaid_svg::render_with(&src, &theme).unwrap();
            theme.step_ids = true;
            let marked = mermaid_svg::render_with(&src, &theme).unwrap();
            let p = Playback::from_source(&src).unwrap_or_else(|| panic!("{}", file.display()));
            for (kind, n) in [("step", p.steps.len()), ("actor", p.actors.len())] {
                let found: Vec<usize> = marked
                    .split(&format!("<g id=\"plume-{kind}-"))
                    .skip(1)
                    .map(|rest| rest[..rest.find('"').unwrap()].parse().unwrap())
                    .collect();
                assert_eq!(found, (0..n).collect::<Vec<_>>(), "{} {kind}", file.display());
            }
            assert!(!plain.contains("plume-"));
            let mut stripped = marked;
            while let Some(at) = stripped.find("<g id=\"plume-") {
                let open = at + stripped[at..].find('>').unwrap() + 1;
                let (mut depth, mut close) = (1, open);
                while depth > 0 {
                    let next = &stripped[close..];
                    let end = next.find("</g>").unwrap();
                    if let Some(g) = next.find("<g").filter(|g| *g < end) {
                        depth += 1;
                        close += g + 2;
                    } else {
                        depth -= 1;
                        close += end + 4;
                    }
                }
                stripped = [&stripped[..at], &stripped[open..close - 4], &stripped[close..]].concat();
            }
            assert_eq!(stripped, plain, "{}", file.display());
            seen += 1;
        }
        assert!(seen >= 10);
    }
}
