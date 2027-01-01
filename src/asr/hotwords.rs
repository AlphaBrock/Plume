//! 热词来源的中文切词。`tinyasr` 只按空格取词，中文正文没有空格，需要先切开。

/// 单独成段时不算词，也不和旁边的字合并。
const FUNCTION_CHARS: &str = "的了着过地得和与及或而且但并在是有为对把被从到让向以于由给跟比按将会能可要想应需请使用做去来看说讲听写读查找\
     也都就还又再才很更最只不没无未这那此该其之所每各某个些种次条项点块位名套家台年月日天我你他她它们咱您谁什么怎几多少\
     上下中里前后时等即若如则因当吗呢吧啊嗯哦一二三四五六七八九十百千万两";

fn is_han(c: char) -> bool {
    matches!(c, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}')
}

fn is_chinese_punct(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{303F}' | '\u{FF00}'..='\u{FFEF}' | '“' | '”' | '‘' | '…' | '—' | '·') && !c.is_alphanumeric()
}

/// 把文字里的中文切成词，用空格隔开；其他文字原样保留。
pub fn spaced(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let han = is_han(c);
        let end = rest.find(|c| is_han(c) != han).unwrap_or(rest.len());
        let (run, tail) = rest.split_at(end);
        if han {
            out.push(' ');
            out.push_str(&words(run).join(" "));
            out.push(' ');
        } else {
            // 中文标点会粘在英文词前面，让「：API」整个被丢掉
            out.extend(run.chars().map(|c| if is_chinese_punct(c) { ' ' } else { c }));
        }
        rest = tail;
    }
    out
}

/// 一段连续的中文里值得当热词的词。
fn words(run: &str) -> Vec<String> {
    #[cfg(windows)]
    let parts = crate::platform::word_break::split_words(run);
    #[cfg(not(windows))]
    let parts: Option<Vec<String>> = None;
    // 系统不带词典时整段当一个词，只有较短的标题和术语能用上
    parts.map_or_else(|| vec![run.to_string()], merge_singles)
}

/// 术语多半不在词典里，会散成单字，如「网｜关」「登机｜牌」。相连的单字两两成词；多出一个时并给前面的词
/// （「登机牌」），前面没有词就并给后面的（「跨系统」）。
fn merge_singles(parts: Vec<String>) -> Vec<String> {
    let single = |s: &str| s.chars().count() == 1;
    let mut out: Vec<String> = Vec::new();
    // 上一个词是否紧挨着现在的位置
    let mut attached = false;
    let mut singles = String::new();
    let mut lead = String::new();
    for part in parts.iter().map(String::as_str).chain([""]) {
        let function = single(part) && FUNCTION_CHARS.contains(part);
        if single(part) && !function {
            singles.push_str(part);
            continue;
        }
        let mut chars: Vec<char> = std::mem::take(&mut singles).chars().collect();
        if chars.len() % 2 == 1 {
            if let Some(last) = out.last_mut().filter(|_| attached) {
                last.push(chars.remove(0));
            } else if part.is_empty() || function {
                // 两边都没有词可并：三个字以上合成一个词，单独一个字丢掉
                if chars.len() >= 3 {
                    out.push(chars.drain(..3).collect());
                } else {
                    chars.clear();
                }
            } else {
                lead.extend(chars.pop());
            }
        }
        out.extend(chars.chunks(2).map(|pair| pair.iter().collect::<String>()));
        attached = !function && !part.is_empty();
        if attached {
            out.push(std::mem::take(&mut lead) + part);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merged(parts: &str) -> String {
        merge_singles(parts.split('|').map(String::from).collect()).join(" ")
    }

    #[test]
    fn single_characters_join_into_terms() {
        assert_eq!(merged("开放|平台|的|网|关|系统"), "开放 平台 网关 系统");
        assert_eq!(merged("登机|牌"), "登机牌");
        assert_eq!(merged("云|盘|目录"), "云盘 目录");
        assert_eq!(merged("跨|平台|文件|同步"), "跨平台 文件 同步");
        assert_eq!(merged("登机|牌|值|机"), "登机牌 值机");
        assert_eq!(merged("高|铁|车票|机票|预订"), "高铁 车票 机票 预订");
        assert_eq!(merged("运|维|人员|的|钱"), "运维 人员");
        assert_eq!(merged("王|小|明|在|家"), "王小明");
        assert_eq!(merged(""), "");
    }

    #[test]
    fn latin_text_is_kept_and_separated() {
        assert_eq!(spaced("Plume doesn’t use é."), "Plume doesn’t use é.");
        #[cfg(windows)]
        assert_eq!(
            spaced("用API看天气预报：GPS，12个城市").split_whitespace().collect::<Vec<_>>(),
            ["API", "天气", "预报", "GPS", "12", "城市"]
        );
    }
}
