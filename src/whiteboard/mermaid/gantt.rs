//! Mermaid 甘特图：自己解析、自己排，转成能编辑的图形。
//!
//! 布局库的甘特图不够用：一个任务只认一种状态（crit, active 只剩一个），结束写成日期时当成 3 天，
//! 不认 excludes、vert、todayMarker，排出来的条长短都不对，所以和 ER 图一样自己来。
//! 左边一栏写分组名，右边是时间轴：每个任务一行一根条，名字放得下就写在条里，放不下写在条旁边；
//! 里程碑是菱形，vert 是竖的虚线，排除的日子是灰色的底，今天是一根红线。
//! 配色参考 mermaid-to-excalidraw（MIT），都是 Excalidraw 调色板里的颜色。

use std::collections::HashMap;

use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::{ArrowKind, Color, Element, FillStyle, Kind, StrokeStyle, Style, vec2};

const TITLE_SIZE: f32 = 20.;
const TEXT_SIZE: f32 = 14.;
/// 一行的高、条的高
const ROW: f32 = 30.;
const BAR: f32 = 22.;
/// 时间轴多宽；跨好几年时一天最少占多宽（按小时排的图一天可以很宽）
const CHART_WIDTH: f32 = 900.;
const DAY_MIN: f32 = 0.5;
/// 左边分组名那一栏的边距，最窄多宽
const SIDE_PADDING: f32 = 12.;
const SIDE_MIN: f32 = 80.;
/// 名字写在条里时左右留的空，写在条外时离条多远
const LABEL_PADDING: f32 = 6.;
const GAP: f32 = 16.;
/// 刻度最多几个
const MAX_TICKS: f64 = 12.;
/// 画排除的日子最多画这么多段，太多（几年的周末）就不画了
const MAX_EXCLUDED: usize = 400;
/// 排除的日子最多往后查多少天：年份写错时跨度可能有几十亿天
const MAX_EXCLUDED_SPAN: i64 = 100_000;

const SECTION_FILL: Color = Color(0xf1, 0xf3, 0xf5);
const EXCLUDED_FILL: Color = Color(0xde, 0xe2, 0xe6);
const GRID_COLOR: Color = Color(0xad, 0xb5, 0xbd);
const MUTED: Color = Color(0x86, 0x8e, 0x96);
const TODAY_COLOR: Color = Color(0xe0, 0x31, 0x31);
/// 条的描边和填充：普通、进行中、完成；关键任务一套红的
const TASK_COLORS: [(Color, Color); 3] = [
    (Color(0x19, 0x71, 0xc2), Color(0xa5, 0xd8, 0xff)),
    (Color(0x19, 0x71, 0xc2), Color(0xe7, 0xf5, 0xff)),
    (Color(0x86, 0x8e, 0x96), Color(0xe9, 0xec, 0xef)),
];
const CRIT_COLORS: [(Color, Color); 3] = [
    (Color(0xe0, 0x31, 0x31), Color(0xff, 0xc9, 0xc9)),
    (Color(0xe0, 0x31, 0x31), Color(0xff, 0xf5, 0xf5)),
    (Color(0xe0, 0x31, 0x31), Color(0xe9, 0xec, 0xef)),
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Task {
    pub label: String,
    pub id: Option<String>,
    pub section: Option<usize>,
    pub done: bool,
    pub active: bool,
    pub crit: bool,
    pub milestone: bool,
    /// vert：不占一行，在这个时间画一根竖线
    pub vert: bool,
    /// 开始、结束，单位是天（1970-01-01 起，可以有小数）
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Gantt {
    pub title: String,
    pub sections: Vec<String>,
    pub tasks: Vec<Task>,
    pub axis_format: Option<String>,
    /// tickInterval 写的刻度间隔（天）
    pub tick: Option<f64>,
    /// 排除的日子，[开始, 结束) 按天
    pub excluded: Vec<(f64, f64)>,
    pub today: bool,
    /// topAxis：日期写在上面
    pub top_axis: bool,
}

/// 第一行有内容的是不是 gantt。
pub fn is_gantt(source: &str) -> bool {
    source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("%%"))
        .is_some_and(|line| line == "gantt" || line.starts_with("gantt "))
}

/// 配置里（%%{init: {'gantt': {...}}}%% 或 front matter）写的 axisFormat、tickInterval、topAxis。
pub fn configure(gantt: &mut Gantt, config: &str) {
    let setting = |key: &str| super::setting(config, key);
    if gantt.axis_format.is_none() {
        gantt.axis_format = setting("axisFormat");
    }
    if gantt.tick.is_none() {
        gantt.tick = setting("tickInterval").and_then(|value| tick_interval(&value));
    }
    if setting("topAxis").is_some_and(|value| value == "true") {
        gantt.top_axis = true;
    }
}

/// tickInterval 的写法：1day、2week、1month，换成天。
fn tick_interval(value: &str) -> Option<f64> {
    let value = value.trim();
    let split = value.find(|character: char| !character.is_ascii_digit()).unwrap_or(value.len());
    let count: f64 = value[..split].parse().ok()?;
    let unit = match &value[split..] {
        "millisecond" => 1. / 86_400_000.,
        "second" => 1. / 86400.,
        "minute" => 1. / 1440.,
        "hour" => 1. / 24.,
        "day" => 1.,
        "week" => 7.,
        "month" => 30.,
        _ => return None,
    };
    Some(count * unit)
}

/// 公历日期到 1970-01-01 起的天数。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

/// 天数到公历日期。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719468;
    let era = if days >= 0 { days } else { days - 146096 } / 146097;
    let day_of_era = days - era * 146097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// 星期几，0 是星期天。
fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

/// 按 dateFormat（YYYY-MM-DD HH:mm 这种写法）读日期，读不出来再按 ISO 试一次。
fn parse_date(text: &str, format: &str) -> Option<f64> {
    parse_with(text.trim(), format).or_else(|| parse_with(text.trim(), "YYYY-MM-DD HH:mm:ss")).or_else(|| parse_with(text.trim(), "YYYY-MM-DD"))
}

fn parse_with(text: &str, format: &str) -> Option<f64> {
    let tokens = ["YYYY", "YY", "MM", "M", "DD", "D", "HH", "H", "hh", "h", "mm", "m", "ss", "s", "SSS", "X", "x"];
    let (mut year, mut month, mut day, mut hour, mut minute, mut second) = (1970_i64, 1_i64, 1_i64, 0_i64, 0_i64, 0_f64);
    let (mut format, mut text) = (format, text);
    while !format.is_empty() {
        if let Some(token) = tokens.iter().find(|token| format.starts_with(**token)) {
            format = &format[token.len()..];
            let digits = text.chars().take_while(|character| character.is_ascii_digit() || (*token == "X" && *character == '.')).count();
            let limit = match *token {
                "YYYY" => 4,
                "YY" | "MM" | "DD" | "HH" | "hh" | "mm" | "ss" => 2,
                "SSS" => 3,
                "X" | "x" => digits,
                _ => digits.min(2),
            };
            let taken = digits.min(limit);
            if taken == 0 {
                return None;
            }
            let value = &text[..taken];
            text = &text[taken..];
            let number: f64 = value.parse().ok()?;
            match *token {
                "YYYY" => year = number as i64,
                "YY" => year = 2000 + number as i64,
                "MM" | "M" => month = number as i64,
                "DD" | "D" => day = number as i64,
                "HH" | "H" | "hh" | "h" => hour = number as i64,
                "mm" | "m" => minute = number as i64,
                "ss" | "s" => second = number,
                "SSS" => second += number / 1000.,
                "X" => return Some(number / 86400.),
                "x" => return Some(number / 86_400_000.),
                _ => {}
            }
        } else {
            let expected = format.chars().next()?;
            format = &format[expected.len_utf8()..];
            // 字面的分隔符要对上；格式里有空格但日期写完了也算
            match text.chars().next() {
                Some(actual) if actual == expected => text = &text[actual.len_utf8()..],
                None if expected == ' ' => break,
                _ => return None,
            }
        }
    }
    if !text.trim().is_empty() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day) as f64 + (hour as f64 * 3600. + minute as f64 * 60. + second) / 86400.)
}

/// 时长：3d、1.5w、12h、30m、10s、200ms，单位换成天。
fn parse_duration(text: &str) -> Option<f64> {
    let text = text.trim();
    let split = text.find(|character: char| !(character.is_ascii_digit() || character == '.'))?;
    let value: f64 = text[..split].parse().ok()?;
    let unit = match &text[split..] {
        "ms" => 1. / 86_400_000.,
        "s" => 1. / 86400.,
        "m" => 1. / 1440.,
        "h" => 1. / 24.,
        "d" => 1.,
        "w" => 7.,
        "M" => 30.,
        "y" => 365.,
        _ => return None,
    };
    Some(value * unit)
}

/// excludes 写的日子：weekends、星期几、具体日期。
#[derive(Default)]
struct Excludes {
    days: Vec<i64>,
    weekdays: Vec<i64>,
}

impl Excludes {
    fn any(&self) -> bool {
        !self.days.is_empty() || !self.weekdays.is_empty()
    }

    fn contains(&self, day: i64) -> bool {
        self.weekdays.contains(&weekday(day)) || self.days.contains(&day)
    }

    /// 从 start 往后算 length 天，跳过排除的日子。
    fn add(&self, start: f64, length: f64) -> f64 {
        if !self.any() || length <= 0. {
            return start + length;
        }
        let (mut cursor, mut left) = (start, length);
        for _ in 0..100_000 {
            if left <= 1e-9 {
                break;
            }
            let day = cursor.floor();
            if self.contains(day as i64) {
                cursor = day + 1.;
                continue;
            }
            let step = left.min(day + 1. - cursor);
            cursor += step;
            left -= step;
        }
        cursor
    }
}

/// 一个任务冒号后面没解析完的开始、结束。
enum Start {
    Date(f64),
    After(Vec<String>),
    Previous,
}

enum End {
    Date(f64),
    Length(f64),
    Until(String),
}

fn today() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0., |since| (since.as_secs() / 86400) as f64)
}

pub fn parse(source: &str) -> Gantt {
    let mut gantt = Gantt { today: true, ..Gantt::default() };
    let mut format = "YYYY-MM-DD".to_string();
    let mut excludes = Excludes::default();
    let mut inclusive = false;
    let mut pending: Vec<(Start, End)> = Vec::new();
    let mut section = None;
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") || line == "gantt" {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let rest = |word: &str| line[word.len()..].trim().to_string();
        if lower.starts_with("title ") {
            gantt.title = rest("title");
        } else if lower.starts_with("dateformat ") {
            format = rest("dateFormat");
        } else if lower.starts_with("axisformat ") {
            gantt.axis_format = Some(rest("axisFormat"));
        } else if lower.starts_with("tickinterval ") {
            gantt.tick = tick_interval(&rest("tickInterval"));
        } else if lower.starts_with("topaxis") {
            gantt.top_axis = true;
        } else if lower.starts_with("excludes ") {
            for item in rest("excludes").split([',', ' ']).map(str::trim).filter(|item| !item.is_empty()) {
                let names = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
                match item.to_ascii_lowercase().as_str() {
                    "weekends" => excludes.weekdays.extend([0, 6]),
                    name => match names.iter().position(|day| *day == name) {
                        Some(day) => excludes.weekdays.push(day as i64),
                        None => excludes.days.extend(parse_date(item, &format).map(|day| day.floor() as i64)),
                    },
                }
            }
        } else if lower.starts_with("inclusiveenddates") {
            inclusive = true;
        } else if lower.starts_with("todaymarker") {
            gantt.today = !lower.contains("off");
        } else if lower.starts_with("section ") {
            gantt.sections.push(rest("section"));
            section = Some(gantt.sections.len() - 1);
        } else if ["acctitle", "accdescr", "click ", "weekday ", "weekend ", "displaymode", "includes "].iter().any(|word| lower.starts_with(word)) {
        } else if let Some((label, meta)) = line.split_once(':') {
            let mut task = Task { label: label.trim().to_string(), section, ..Task::default() };
            let mut items: Vec<&str> = meta.split(',').map(str::trim).filter(|item| !item.is_empty()).collect();
            // 前面是状态，可以有好几个
            while let Some(first) = items.first() {
                match first.to_ascii_lowercase().as_str() {
                    "done" => task.done = true,
                    "active" => task.active = true,
                    "crit" => task.crit = true,
                    "milestone" => task.milestone = true,
                    "vert" => task.vert = true,
                    _ => break,
                }
                items.remove(0);
            }
            let end_of = |text: &str| -> End {
                if let Some(id) = text.strip_prefix("until ") {
                    return End::Until(id.trim().to_string());
                }
                match parse_date(text, &format) {
                    Some(day) => End::Date(if inclusive { day + 1. } else { day }),
                    None => End::Length(parse_duration(text).unwrap_or(1.)),
                }
            };
            let start_of = |text: &str| -> Start {
                match text.strip_prefix("after ") {
                    Some(ids) => Start::After(ids.split_whitespace().map(str::to_string).collect()),
                    None => parse_date(text, &format).map_or(Start::Previous, Start::Date),
                }
            };
            let (start, end) = match items.as_slice() {
                [] => (Start::Previous, End::Length(1.)),
                [end] => (Start::Previous, end_of(end)),
                [start, end] => (start_of(start), end_of(end)),
                [id, start, end, ..] => {
                    task.id = Some(id.to_string());
                    (start_of(start), end_of(end))
                }
            };
            pending.push((start, end));
            gantt.tasks.push(task);
        }
    }

    // 开始、结束可能引用后面的任务：一遍遍解析到没有新的进展，剩下的按前一个任务接着排
    let mut known: HashMap<String, usize> = HashMap::new();
    for (index, task) in gantt.tasks.iter().enumerate() {
        if let Some(id) = &task.id {
            known.insert(id.clone(), index);
        }
    }
    let mut starts: Vec<Option<f64>> = vec![None; pending.len()];
    let mut ends: Vec<Option<f64>> = vec![None; pending.len()];
    let fallback = today();
    for round in 0..=pending.len() {
        let mut progress = false;
        for index in 0..pending.len() {
            if ends[index].is_some() {
                continue;
            }
            let last = round == pending.len();
            let previous = (0..index).rev().filter(|before| !gantt.tasks[*before].vert).find_map(|before| ends[before]);
            let start = starts[index].or_else(|| match &pending[index].0 {
                Start::Date(day) => Some(*day),
                Start::After(ids) => {
                    let found: Vec<Option<f64>> = ids.iter().map(|id| known.get(id).and_then(|other| ends[*other])).collect();
                    if found.iter().all(Option::is_some) && !found.is_empty() {
                        found.into_iter().flatten().reduce(f64::max)
                    } else if last {
                        Some(previous.unwrap_or(fallback))
                    } else {
                        None
                    }
                }
                Start::Previous if index == 0 => Some(fallback),
                Start::Previous => previous.or(last.then_some(fallback)),
            });
            let Some(start) = start else {
                continue;
            };
            starts[index] = Some(start);
            let end = match &pending[index].1 {
                End::Date(day) => Some(*day),
                End::Length(length) => Some(excludes.add(start, *length)),
                End::Until(id) => match known.get(id).and_then(|other| starts[*other]) {
                    Some(day) => Some(day),
                    None if last => Some(start + 1.),
                    None => None,
                },
            };
            if let Some(end) = end {
                ends[index] = Some(end.max(start));
                progress = true;
            }
        }
        if !progress && ends.iter().all(Option::is_some) {
            break;
        }
    }
    for (index, task) in gantt.tasks.iter_mut().enumerate() {
        task.start = starts[index].unwrap_or(fallback);
        task.end = ends[index].unwrap_or(task.start + 1.);
    }

    // 排除的日子画出来：连着的几天并成一段
    if excludes.any() && !gantt.tasks.is_empty() {
        let low = gantt.tasks.iter().map(|task| task.start).fold(f64::MAX, f64::min).floor() as i64;
        let high = gantt.tasks.iter().map(|task| task.end).fold(f64::MIN, f64::max).ceil() as i64;
        let high = high.min(low.saturating_add(MAX_EXCLUDED_SPAN));
        let mut day = low;
        while day < high && gantt.excluded.len() < MAX_EXCLUDED {
            if excludes.contains(day) {
                let begin = day;
                while day < high && excludes.contains(day) {
                    day += 1;
                }
                gantt.excluded.push((begin as f64, day as f64));
            } else {
                day += 1;
            }
        }
    }
    gantt
}

/// 按 axisFormat（%Y-%m-%d 这种写法）写日期。
fn format_date(day: f64, format: &str) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let whole = day.floor() as i64;
    let (year, month, date) = civil_from_days(whole);
    let seconds = ((day - whole as f64) * 86400.).round() as i64;
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let mut result = String::new();
    let mut characters = format.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            result.push(character);
            continue;
        }
        let month_name = MONTHS[(month - 1) as usize];
        let day_name = DAYS[weekday(whole) as usize];
        match characters.next() {
            Some('Y') => result.push_str(&year.to_string()),
            Some('y') => result.push_str(&format!("{:02}", year % 100)),
            Some('m') => result.push_str(&format!("{month:02}")),
            Some('d') => result.push_str(&format!("{date:02}")),
            Some('e') => result.push_str(&date.to_string()),
            Some('b') => result.push_str(&month_name[..3]),
            Some('B') => result.push_str(month_name),
            Some('a') => result.push_str(&day_name[..3]),
            Some('A') => result.push_str(day_name),
            Some('H') => result.push_str(&format!("{hour:02}")),
            Some('I') => result.push_str(&format!("{:02}", (hour + 11) % 12 + 1)),
            Some('p') => result.push_str(if hour < 12 { "AM" } else { "PM" }),
            Some('M') => result.push_str(&format!("{minute:02}")),
            Some('S') => result.push_str(&format!("{second:02}")),
            Some('j') => result.push_str(&format!("{:03}", whole - days_from_civil(year, 1, 1) + 1)),
            Some('%') => result.push('%'),
            Some(other) => {
                result.push('%');
                result.push(other);
            }
            None => result.push('%'),
        }
    }
    result
}

/// 刻度：间隔按跨度挑（小时、天、周、月、年），月和年对齐到每月一号、每年一月一号。
/// narrowest 是两个刻度至少隔几天，免得日期挤在一起。
fn ticks(start: f64, end: f64, chosen: Option<f64>, narrowest: f64) -> Vec<f64> {
    let span = (end - start).max(1. / 24.);
    let steps = [1. / 24., 3. / 24., 6. / 24., 12. / 24., 1., 2., 7., 14., 30., 91., 365.];
    let step = chosen.filter(|step| *step > 0. && span / step <= 200.).unwrap_or_else(|| {
        steps.iter().copied().find(|step| span / step <= MAX_TICKS && *step >= narrowest).unwrap_or(365.)
    });
    let mut result = Vec::new();
    if step >= 28. {
        // 按月走
        let months = if step >= 365. { 12 } else { (step / 30.).round().max(1.) as i64 };
        let (mut year, mut month, _) = civil_from_days(start.floor() as i64);
        if months == 12 {
            month = 1;
        }
        for _ in 0..200 {
            let day = days_from_civil(year, month, 1) as f64;
            if day > end {
                break;
            }
            if day >= start.floor() {
                result.push(day);
            }
            month += months;
            while month > 12 {
                month -= 12;
                year += 1;
            }
        }
    } else {
        // 一周的刻度对齐到星期一，按天的对齐到零点
        let mut day = if step >= 1. { start.floor() } else { (start / step).floor() * step };
        if step == 7. || step == 14. {
            while weekday(day as i64) != 1 {
                day -= 1.;
            }
        }
        while day <= end + 1e-9 && result.len() < 200 {
            if day >= start - 1e-9 {
                result.push(day);
            }
            day += step;
        }
    }
    if result.is_empty() {
        result.push(start);
    }
    result
}

pub fn elements(gantt: &Gantt, style: Style, measure: Measure) -> Vec<Element> {
    let style = Style { background: None, stroke_style: StrokeStyle::Solid, opacity: 100, round: false, ..style };
    let font = style.font;
    let line_height = |size: f32| measure("Ag", size, font).1;
    let width_of = |text: &str, size: f32| text.lines().map(|line| measure(line, size, font).0).fold(0., f32::max);
    let mut seed = 1;
    let mut next = |kind: Kind, id: String| {
        seed += 1;
        Element::new(kind, id, seed, style, vec2(0., 0.))
    };
    let text = |next: &mut dyn FnMut(Kind, String) -> Element, id: String, content: &str, size: f32, x: f32, y: f32, color: Color| {
        let mut element = next(Kind::Text, id);
        element.text = content.to_string();
        element.style.font_size = size;
        element.style.stroke = color;
        (element.x, element.y, element.width, element.height) = (x, y, width_of(content, size), line_height(size) * content.lines().count().max(1) as f32);
        element
    };
    let rows: Vec<usize> = (0..gantt.tasks.len()).filter(|index| !gantt.tasks[*index].vert).collect();
    if gantt.tasks.is_empty() {
        return Vec::new();
    }
    let start = gantt.tasks.iter().map(|task| task.start).fold(f64::MAX, f64::min);
    let end = gantt.tasks.iter().map(|task| task.end).fold(f64::MIN, f64::max).max(start + 1. / 24.);
    let span = (end - start) as f32;
    let per_day = (CHART_WIDTH / span).max(DAY_MIN);
    let side = if gantt.sections.is_empty() {
        0.
    } else {
        (gantt.sections.iter().map(|section| width_of(section, TEXT_SIZE)).fold(0., f32::max) + SIDE_PADDING * 2.).max(SIDE_MIN)
    };
    let chart_left = side;
    let x_of = |day: f64| chart_left + (day - start) as f32 * per_day;
    let chart_right = x_of(end);
    let title_height = if gantt.title.is_empty() { 0. } else { line_height(TITLE_SIZE) + GAP };
    let axis_height = line_height(TEXT_SIZE) + LABEL_PADDING * 2.;
    let top = title_height + if gantt.top_axis { axis_height } else { 0. };
    let bottom = top + rows.len() as f32 * ROW;
    let ink = style.stroke;
    let mut elements = Vec::new();

    if !gantt.title.is_empty() {
        let width = width_of(&gantt.title, TITLE_SIZE);
        elements.push(text(&mut next, "gantt-title".into(), &gantt.title, TITLE_SIZE, (chart_left + chart_right) / 2. - width / 2., 0., ink));
    }
    // 分组：一条浅灰的底（隔一个画一个），名字写在左边
    let mut labels = Vec::new();
    for (index, name) in gantt.sections.iter().enumerate() {
        let members: Vec<usize> = rows.iter().enumerate().filter(|(_, task)| gantt.tasks[**task].section == Some(index)).map(|(row, _)| row).collect();
        let (Some(&first), Some(&last)) = (members.first(), members.last()) else {
            continue;
        };
        let (y, height) = (top + first as f32 * ROW, (last - first + 1) as f32 * ROW);
        if index % 2 == 0 {
            let mut band = next(Kind::Rectangle, format!("section-{index}"));
            (band.x, band.y, band.width, band.height) = (0., y, chart_right, height);
            band.style.background = Some(SECTION_FILL);
            band.style.fill = FillStyle::Solid;
            band.style.stroke = SECTION_FILL;
            elements.push(band);
        }
        let label_height = line_height(TEXT_SIZE) * name.lines().count().max(1) as f32;
        labels.push(text(&mut next, format!("section-{index}-label"), name, TEXT_SIZE, SIDE_PADDING, y + height / 2. - label_height / 2., ink));
    }
    // 排除的日子
    for (index, (from, to)) in gantt.excluded.iter().enumerate() {
        let mut band = next(Kind::Rectangle, format!("excluded-{index}"));
        (band.x, band.y, band.width, band.height) = (x_of(*from), top, (to - from) as f32 * per_day, bottom - top);
        band.style.background = Some(EXCLUDED_FILL);
        band.style.fill = FillStyle::Solid;
        band.style.stroke = EXCLUDED_FILL;
        elements.push(band);
    }
    // 刻度：点线和下面的日期
    let format = gantt.axis_format.clone().unwrap_or_else(|| if span < 2. { "%H:%M".into() } else { "%Y-%m-%d".into() });
    // 刻度之间至少放得下一个日期
    let narrowest = f64::from((width_of(&format_date(start, &format), TEXT_SIZE) + GAP) / per_day);
    for (index, day) in ticks(start, end, gantt.tick, narrowest).into_iter().enumerate() {
        let x = x_of(day);
        let mut grid = next(Kind::Line, format!("tick-{index}"));
        grid.set_absolute_points(&[vec2(x, top), vec2(x, bottom)]);
        grid.style.stroke = GRID_COLOR;
        grid.style.stroke_style = StrokeStyle::Dotted;
        grid.style.stroke_width = 1.;
        grid.style.arrow = ArrowKind::Straight;
        elements.push(grid);
        let label = format_date(day, &format);
        let width = width_of(&label, TEXT_SIZE);
        let y = if gantt.top_axis { top - axis_height + LABEL_PADDING } else { bottom + LABEL_PADDING };
        labels.push(text(&mut next, format!("tick-{index}-label"), &label, TEXT_SIZE, x - width / 2., y, MUTED));
    }
    let mut axis = next(Kind::Line, "axis".into());
    let axis_y = if gantt.top_axis { top } else { bottom };
    axis.set_absolute_points(&[vec2(chart_left, axis_y), vec2(chart_right, axis_y)]);
    axis.style.stroke = MUTED;
    axis.style.stroke_width = 1.;
    axis.style.arrow = ArrowKind::Straight;
    elements.push(axis);

    // 任务：一行一根条，名字放得下写在条里，放不下写在条右边（右边没地方就写在左边），和条一组
    for (row, &index) in rows.iter().enumerate() {
        let task = &gantt.tasks[index];
        let colors = if task.crit { CRIT_COLORS } else { TASK_COLORS };
        let (stroke, fill) = colors[if task.done { 2 } else if task.active { 1 } else { 0 }];
        let middle = top + row as f32 * ROW + ROW / 2.;
        let label_width = width_of(&task.label, TEXT_SIZE);
        let group = vec![format!("task-{index}-group")];
        let mut bar = if task.milestone {
            let mut diamond = next(Kind::Diamond, format!("task-{index}"));
            let center = x_of((task.start + task.end) / 2.);
            (diamond.x, diamond.y, diamond.width, diamond.height) = (center - BAR / 2., middle - BAR / 2., BAR, BAR);
            diamond
        } else {
            let mut rectangle = next(Kind::Rectangle, format!("task-{index}"));
            let (left, right) = (x_of(task.start), x_of(task.end));
            (rectangle.x, rectangle.y, rectangle.width, rectangle.height) = (left, middle - BAR / 2., (right - left).max(2.), BAR);
            rectangle.style.round = true;
            rectangle
        };
        bar.style.stroke = stroke;
        bar.style.background = Some(fill);
        bar.style.fill = FillStyle::Solid;
        bar.style.stroke_width = 1.;
        let inside = !task.milestone && label_width + LABEL_PADDING * 2. + crate::whiteboard::core::layout::PADDING <= bar.width;
        if inside {
            bar.text = task.label.clone();
            // 条里的字是正文的颜色，不跟着条的描边
            bar.text_color = Some(ink);
            bar.style.font_size = TEXT_SIZE;
            elements.push(bar);
            continue;
        }
        let right = bar.x + bar.width + LABEL_PADDING;
        let x = if right + label_width <= chart_right + GAP * 4. { right } else { bar.x - LABEL_PADDING - label_width };
        let color = if task.done { MUTED } else { ink };
        let label_height = line_height(TEXT_SIZE) * task.label.lines().count().max(1) as f32;
        let mut words = text(&mut next, format!("task-{index}-label"), &task.label, TEXT_SIZE, x, middle - label_height / 2., color);
        bar.groups = group.clone();
        words.groups = group;
        elements.push(bar);
        elements.push(words);
    }

    // vert：竖的虚线，名字写在轴下面
    for (index, task) in gantt.tasks.iter().enumerate().filter(|(_, task)| task.vert) {
        let x = x_of(task.start);
        let group = vec![format!("vert-{index}-group")];
        let mut line = next(Kind::Line, format!("vert-{index}"));
        line.set_absolute_points(&[vec2(x, top), vec2(x, bottom)]);
        line.style.stroke_style = StrokeStyle::Dashed;
        line.style.arrow = ArrowKind::Straight;
        line.groups = group.clone();
        elements.push(line);
        let width = width_of(&task.label, TEXT_SIZE);
        let mut words = text(&mut next, format!("vert-{index}-label"), &task.label, TEXT_SIZE, x - width / 2., bottom + LABEL_PADDING + if gantt.top_axis { 0. } else { line_height(TEXT_SIZE) + LABEL_PADDING }, ink);
        words.groups = group;
        elements.push(words);
    }
    // 今天：在时间范围里才画
    let now = today();
    if gantt.today && (start..=end).contains(&now) {
        let mut line = next(Kind::Line, "today".into());
        line.set_absolute_points(&[vec2(x_of(now), top), vec2(x_of(now), bottom)]);
        line.style.stroke = TODAY_COLOR;
        line.style.arrow = ArrowKind::Straight;
        elements.push(line);
    }
    elements.extend(labels);
    elements
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;

    const SAMPLE: &str = "gantt
    title Plan
    dateFormat YYYY-MM-DD
    axisFormat %b %d
    excludes weekends
    section Planning
    Kickoff          :done, p1, 2024-01-01, 2024-01-05
    Interviews       :crit, active, p2, after p1, 3d
    section Build
    Backend          :b1, after p2, 2w
    Review           :milestone, m1, after b1, 0d
    Release          :vert, v1, 2024-01-20, 0d
    Polish           :until m1
";

    #[test]
    fn dates_durations_dependencies_and_states_are_read() {
        assert!(is_gantt(SAMPLE));
        let gantt = parse(SAMPLE);
        assert_eq!(gantt.title, "Plan");
        assert_eq!(gantt.sections, vec!["Planning".to_string(), "Build".to_string()]);
        let day = |year, month, date| days_from_civil(year, month, date) as f64;
        let kickoff = &gantt.tasks[0];
        assert!(kickoff.done && (kickoff.start, kickoff.end) == (day(2024, 1, 1), day(2024, 1, 5)));
        // crit 和 active 都留着；after p1 从 1 月 5 日（星期五）开始，3 个工作日跳过周末到 1 月 10 日
        let interviews = &gantt.tasks[1];
        assert!(interviews.crit && interviews.active);
        assert_eq!((interviews.start, interviews.end), (day(2024, 1, 5), day(2024, 1, 10)));
        // 两周是 14 个工作日
        assert_eq!(gantt.tasks[2].end, day(2024, 1, 30));
        assert!(gantt.tasks[3].milestone && gantt.tasks[3].start == day(2024, 1, 30));
        assert!(gantt.tasks[4].vert && gantt.tasks[4].start == day(2024, 1, 20));
        // until：接着前一个任务排，到里程碑开始
        assert_eq!((gantt.tasks[5].start, gantt.tasks[5].end), (day(2024, 1, 30), day(2024, 1, 30)));
        // 周末画成灰底
        assert!(gantt.excluded.contains(&(day(2024, 1, 6), day(2024, 1, 8))));
        // 配置里的写法
        let mut configured = parse("gantt\n  A :a, 2024-01-01, 60d\n");
        configure(&mut configured, "%%{init: {\n  'gantt': {\n    'topAxis': true,\n    'axisFormat': '%b %Y',\n    'tickInterval': '1month'\n  }\n}}%%\n");
        assert_eq!((configured.axis_format.as_deref(), configured.tick, configured.top_axis), (Some("%b %Y"), Some(30.), true));
        assert_eq!(format_date(day(2024, 3, 9), "%b %d %Y"), "Mar 09 2024");
        assert_eq!(parse_date("2024-02-03 10:30", "YYYY-MM-DD HH:mm"), Some(day(2024, 2, 3) + 10.5 / 24.));
        assert_eq!(parse_date("17/03/2024", "DD/MM/YYYY"), Some(day(2024, 3, 17)));
        assert_eq!(civil_from_days(days_from_civil(1999, 12, 31)), (1999, 12, 31));
    }

    #[test]
    fn tasks_become_bars_on_a_time_axis() {
        let gantt = parse(SAMPLE);
        let elements = elements(&gantt, Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
        // 条按时间排：后开始的在右边、在下面一行
        let (kickoff, backend) = (find("task-0"), find("task-2"));
        assert!(backend.x > kickoff.x && backend.y > kickoff.y);
        // 两周的条比四天的长，名字写在里面
        assert!(backend.width > kickoff.width && backend.text == "Backend");
        // 关键任务是红的，完成的是灰的
        assert_eq!(find("task-1").style.stroke, Color(0xe0, 0x31, 0x31));
        assert_eq!(kickoff.style.stroke, Color(0x86, 0x8e, 0x96));
        // 里程碑是菱形，名字在旁边和它一组
        let review = find("task-3");
        assert_eq!(review.kind, Kind::Diamond);
        assert_eq!(find("task-3-label").groups, review.groups);
        // vert 是虚线，不占一行
        assert_eq!(find("vert-4").style.stroke_style, StrokeStyle::Dashed);
        let rows: Vec<f32> = elements.iter().filter(|element| element.id.starts_with("task-") && !element.id.contains("label")).map(|element| element.y).collect();
        assert_eq!(rows.len(), 5);
        // 分组名、刻度、标题都在
        assert_eq!(find("section-1-label").text, "Build");
        assert!(find("tick-0-label").text.contains("Jan") || find("tick-0-label").text.contains("Dec"));
        assert_eq!(find("gantt-title").text, "Plan");
        assert!(elements.iter().any(|element| element.id.starts_with("excluded-")));
    }
}
