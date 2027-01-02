//! 提交记录旁边的分支连线。每条竖线是一条“车道”，记着它在等哪个提交；从新到旧一个个提交往下排。
//! 只需要记住车道的状态，所以可以分批接着算。

/// 最多画几条，多出来的并到最右边一条
pub const MAX_LANES: usize = 6;

/// 一行里要画的线，每一位代表一条车道
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// 圆点在哪条车道
    pub node: u8,
    /// 从上边连到圆点的车道
    pub into: u8,
    /// 从圆点连到下边的车道
    pub out: u8,
    /// 直接穿过这一行的车道
    pub pass: u8,
}

impl Row {
    /// 这一行占到几条车道
    pub fn width(self) -> usize {
        (u8::BITS - (1 << self.node | self.into | self.out | self.pass).leading_zeros()) as usize
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Step {
    node: usize,
    into: Vec<usize>,
    out: Vec<usize>,
    pass: Vec<usize>,
}

/// 各条车道在等哪个提交；空位可以重新用
#[derive(Clone, Debug, Default)]
pub struct Lanes(Vec<Option<String>>);

impl Lanes {
    /// 排下一个提交。父提交必须排在子提交后面
    pub fn next(&mut self, id: &str, parents: &[String]) -> Row {
        let step = self.step(id, parents);
        let lane = |l: usize| l.min(MAX_LANES - 1);
        let bits = |lanes: &[usize]| lanes.iter().fold(0, |bits, &l| bits | 1u8 << lane(l));
        Row { node: lane(step.node) as u8, into: bits(&step.into), out: bits(&step.out), pass: bits(&step.pass) }
    }

    fn step(&mut self, id: &str, parents: &[String]) -> Step {
        let lanes = &mut self.0;
        let into: Vec<usize> = (0..lanes.len()).filter(|&l| lanes[l].as_deref() == Some(id)).collect();
        into.iter().for_each(|&l| lanes[l] = None);
        let pass = (0..lanes.len()).filter(|&l| lanes[l].is_some()).collect();
        let node = into.first().copied().unwrap_or_else(|| Self::free(lanes));
        let mut out = Vec::new();
        for (ix, parent) in parents.iter().enumerate() {
            let waiting = lanes.iter().position(|l| l.as_ref() == Some(parent)).filter(|_| ix > 0);
            let lane = waiting.unwrap_or_else(|| if ix == 0 { node } else { Self::free(lanes) });
            lanes[lane] = Some(parent.clone());
            out.push(lane);
        }
        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        Step { node, into, out, pass }
    }

    /// 最左边的空位，没有就在右边加一条
    fn free(lanes: &mut Vec<Option<String>>) -> usize {
        lanes.iter().position(Option::is_none).unwrap_or_else(|| {
            lanes.push(None);
            lanes.len() - 1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(commits: &[(&str, &[&str])]) -> Vec<Row> {
        let mut lanes = Lanes::default();
        commits.iter().map(|(id, parents)| lanes.next(id, &parents.iter().map(|p| p.to_string()).collect::<Vec<_>>())).collect()
    }

    #[test]
    fn straight_lines_forks_and_merges() {
        let row = |node, into, out, pass| Row { node, into, out, pass };
        assert_eq!(rows(&[("b", &["a"]), ("a", &[])]), [row(0, 0, 1, 0), row(0, 1, 0, 0)]);
        // 分开再合并
        let forked = rows(&[("m", &["l", "r"]), ("r", &["a"]), ("l", &["a"]), ("a", &[])]);
        assert_eq!(forked, [row(0, 0, 0b11, 0), row(1, 0b10, 0b10, 0b01), row(0, 0b01, 0b01, 0b10), row(0, 0b11, 0, 0)]);
        assert_eq!(forked.iter().map(|r| r.width()).collect::<Vec<_>>(), [2, 2, 2, 2]);
        // 一次合并三条；两段没有共同起点的历史，后一段接着用空出来的第一条
        assert_eq!(rows(&[("m", &["x", "y", "z"])]), [row(0, 0, 0b111, 0)]);
        assert_eq!(rows(&[("b", &[]), ("a", &[])]), [row(0, 0, 0, 0), row(0, 0, 0, 0)]);
    }

    #[test]
    fn many_lanes_share_the_last_one() {
        let parents: Vec<String> = (0..20).map(|n| format!("p{n}")).collect();
        let mut lanes = Lanes::default();
        assert_eq!(lanes.next("m", &parents), Row { node: 0, into: 0, out: 0b11_1111, pass: 0 });
        assert_eq!(lanes.next("p19", &[]), Row { node: 5, into: 0b10_0000, out: 0, pass: 0b11_1111 });
    }

    /// 顺着线往下走，每个提交都正好连到它的每个父提交
    #[test]
    fn every_line_ends_at_the_right_parent() {
        let mut seed = 7u64;
        let mut random = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % n
        };
        for _ in 0..300 {
            let count = 2 + random(40);
            let history: Vec<Vec<usize>> = (0..count)
                .map(|ix| {
                    let mut parents: Vec<usize> = Vec::new();
                    for _ in 0..[0, 1, 1, 1, 1, 2, 2, 3][random(8)] {
                        let parent = ix + 1 + random(6);
                        if parent < count && !parents.contains(&parent) {
                            parents.push(parent);
                        }
                    }
                    parents
                })
                .collect();
            let mut lanes = Lanes::default();
            let steps: Vec<Step> = history
                .iter()
                .enumerate()
                .map(|(ix, parents)| {
                    // 分批接着算
                    lanes = lanes.clone();
                    lanes.step(&ix.to_string(), &parents.iter().map(usize::to_string).collect::<Vec<_>>())
                })
                .collect();
            for (ix, parents) in history.iter().enumerate() {
                let reached: Vec<usize> = steps[ix]
                    .out
                    .iter()
                    .map(|lane| {
                        (ix + 1..count)
                            .find(|&below| {
                                let here = steps[below].into.contains(lane);
                                assert!(here != steps[below].pass.contains(lane), "{history:?}");
                                here
                            })
                            .unwrap()
                    })
                    .collect();
                assert_eq!(&reached, parents, "{history:?}");
            }
        }
    }
}
