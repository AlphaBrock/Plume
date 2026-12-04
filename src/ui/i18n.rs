//! 界面文案。文案在 locales/<语言>.json 里，编译内嵌进可执行文件。

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::LazyLock;

type Table = HashMap<String, String>;

static CHINESE: LazyLock<Table> = LazyLock::new(|| parse(include_str!("../../locales/zh_CN.json")));
static ENGLISH: LazyLock<Table> = LazyLock::new(|| parse(include_str!("../../locales/en_US.json")));

fn parse(source: &str) -> Table {
    serde_json::from_str(source).expect("locale file must be a JSON object of strings")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locale {
    Chinese,
    English,
}

impl Locale {
    pub fn from_host(locale: &str) -> Self {
        if locale.starts_with("zh") {
            Self::Chinese
        } else {
            Self::English
        }
    }

    fn table(self) -> &'static Table {
        match self {
            Self::Chinese => &CHINESE,
            Self::English => &ENGLISH,
        }
    }

    /// 当前语言没有这个键时用英文，英文也没有时显示键名。
    pub fn text(self, key: &'static str) -> &'static str {
        self.table()
            .get(key)
            .or_else(|| ENGLISH.get(key))
            .map_or(key, String::as_str)
    }

    /// 取文案并把其中的 {name} 换成 value。
    pub fn format(self, key: &'static str, name: &str, value: &dyn Display) -> String {
        self.text(key).replace(&format!("{{{name}}}"), &value.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    #[test]
    fn chinese_variants_use_chinese() {
        assert_eq!(Locale::from_host("zh_CN"), Locale::Chinese);
        assert_eq!(Locale::from_host("zh_TW"), Locale::Chinese);
    }

    #[test]
    fn other_languages_fall_back_to_english() {
        assert_eq!(Locale::from_host("ja_JP"), Locale::English);
        assert_eq!(Locale::from_host(""), Locale::English);
    }

    fn placeholders(text: &str) -> BTreeSet<&str> {
        text.split('{')
            .skip(1)
            .filter_map(|part| part.split_once('}'))
            .map(|(name, _)| name)
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .collect()
    }

    #[test]
    fn locales_have_the_same_keys_and_placeholders() {
        let chinese: BTreeSet<_> = CHINESE.keys().collect();
        let english: BTreeSet<_> = ENGLISH.keys().collect();
        assert_eq!(chinese, english);
        for (key, text) in CHINESE.iter() {
            assert!(!text.is_empty() && !ENGLISH[key].is_empty(), "{key} is empty");
            assert_eq!(placeholders(text), placeholders(&ENGLISH[key]), "{key}");
        }
    }

    fn keys_in(source: &str) -> Vec<String> {
        let mut keys = Vec::new();
        for marker in [".text(\"", "t(\"", ".format(\""] {
            for (index, _) in source.match_indices(marker) {
                let before = source[..index].chars().next_back();
                if marker == "t(\"" && before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                    continue;
                }
                let rest = &source[index + marker.len()..];
                if let Some(end) = rest.find('"') {
                    keys.push(rest[..end].to_string());
                }
            }
        }
        keys
    }

    fn visit(directory: &Path, keys: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, keys);
            } else if path.extension().is_some_and(|extension| extension == "rs") && !path.ends_with("i18n.rs") {
                keys.extend(keys_in(&std::fs::read_to_string(&path).unwrap()));
            }
        }
    }

    #[test]
    fn every_key_used_in_the_source_is_translated_and_none_is_left_over() {
        let mut used = BTreeSet::new();
        visit(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut used);
        let known: BTreeSet<String> = ENGLISH.keys().cloned().collect();
        assert_eq!(used, known);
    }
}
