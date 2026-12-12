//! 把记下来的时间（2026-11-12 14:02）写成好读的样子：刚刚、5 分钟前、今天 14:02、昨天 14:02、11-10 14:02。

/// 界面语言里的几个词。minutes_ago 里的 {count} 换成分钟数。
pub struct Words<'a> {
    pub just_now: &'a str,
    pub minutes_ago: &'a str,
    pub today: &'a str,
    pub yesterday: &'a str,
}

struct Stamp {
    year: i64,
    month: i64,
    day: i64,
    /// 一天里的第几分钟。只有日期没有时间时是 None
    minute: Option<i64>,
}

fn parse(stamp: &str) -> Option<Stamp> {
    let (date, time) = match stamp.trim().split_once(' ') {
        Some((date, time)) => (date, Some(time)),
        None => (stamp.trim(), None),
    };
    let mut parts = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let minute = match time {
        Some(time) => {
            let (hour, minute) = time.split_once(':')?;
            let (hour, minute) = (hour.parse::<i64>().ok()?, minute.get(..2)?.parse::<i64>().ok()?);
            Some(hour * 60 + minute)
        }
        None => None,
    };
    Some(Stamp { year, month, day, minute })
}

/// 从公元纪年算起的第几天，只用来算两个日期差几天。
fn day_number(stamp: &Stamp) -> i64 {
    let year = if stamp.month <= 2 { stamp.year - 1 } else { stamp.year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = (stamp.month + 9) % 12;
    let day_of_year = (153 * month + 2) / 5 + stamp.day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year
}

/// stamp 是记下来的时间，now 是现在，两个都是本地时间。认不出来的原样返回。
pub fn friendly(stamp: &str, now: &str, words: &Words) -> String {
    let (Some(then), Some(current)) = (parse(stamp), parse(now)) else {
        return stamp.to_string();
    };
    let days = day_number(&current) - day_number(&then);
    let clock = then.minute.map(|minute| format!("{:02}:{:02}", minute / 60, minute % 60));
    let with_clock = |label: String| match &clock {
        Some(clock) => format!("{label} {clock}"),
        None => label,
    };
    if days == 0 {
        if let (Some(then), Some(current)) = (then.minute, current.minute) {
            let elapsed = current - then;
            if (0..1).contains(&elapsed) {
                return words.just_now.to_string();
            }
            if (1..60).contains(&elapsed) {
                return words.minutes_ago.replace("{count}", &elapsed.to_string());
            }
        }
        return with_clock(words.today.to_string());
    }
    if days == 1 {
        return with_clock(words.yesterday.to_string());
    }
    if then.year == current.year {
        return with_clock(format!("{:02}-{:02}", then.month, then.day));
    }
    format!("{:04}-{:02}-{:02}", then.year, then.month, then.day)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORDS: Words = Words {
        just_now: "刚刚",
        minutes_ago: "{count} 分钟前",
        today: "今天",
        yesterday: "昨天",
    };

    #[test]
    fn recent_times_are_relative() {
        let now = "2026-11-12 14:30";
        assert_eq!(friendly("2026-11-12 14:30", now, &WORDS), "刚刚");
        assert_eq!(friendly("2026-11-12 14:05", now, &WORDS), "25 分钟前");
        assert_eq!(friendly("2026-11-12 09:02", now, &WORDS), "今天 09:02");
        assert_eq!(friendly("2026-11-11 23:59", now, &WORDS), "昨天 23:59");
        assert_eq!(friendly("2026-11-01 08:00", now, &WORDS), "11-01 08:00");
        assert_eq!(friendly("2025-12-31 08:00", now, &WORDS), "2025-12-31");
    }

    #[test]
    fn yesterday_crosses_months_and_years() {
        assert_eq!(friendly("2026-02-28 10:00", "2026-03-01 09:00", &WORDS), "昨天 10:00");
        assert_eq!(friendly("2024-02-29 10:00", "2024-03-01 09:00", &WORDS), "昨天 10:00");
        assert_eq!(friendly("2025-12-31 10:00", "2026-01-01 09:00", &WORDS), "昨天 10:00");
    }

    #[test]
    fn dates_without_a_time_and_odd_input_still_read_well() {
        // 旧版本的评论只记了日期
        assert_eq!(friendly("2026-11-12", "2026-11-12 14:30", &WORDS), "今天");
        assert_eq!(friendly("2026-11-10", "2026-11-12 14:30", &WORDS), "11-10");
        assert_eq!(friendly("", "2026-11-12 14:30", &WORDS), "");
        assert_eq!(friendly("上周", "2026-11-12 14:30", &WORDS), "上周");
        // 时钟往回拨了，不说“负几分钟前”
        assert_eq!(friendly("2026-11-12 15:00", "2026-11-12 14:30", &WORDS), "今天 15:00");
    }
}
