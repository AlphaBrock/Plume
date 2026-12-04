//! Emoji 短码查询与分类表情目录（基于 `emojis` crate，数据源 Unicode / gemoji）。
//!
//! 自动解析 Windows 系统 `Segoe UI Emoji`（`seguiemj.ttf`）的 OpenType `cmap` 表，
//! 过滤掉当前系统字体尚未包含字形的新版 Unicode 表情（如 Emoji 16/17/18 的 `cracking face` 等），
//! 彻底杜绝选择器或最近列表中出现空白方框（豆腐块 `▯`）。

use std::sync::OnceLock;

/// 每行展示的 Emoji 数量
pub const PER_LINE: usize = 10;

/// 初始「最近使用」列表（首次打开即呈现丰富常用表情）
pub const DEFAULT_RECENT: &[&str] = &[
    "👍", "😀", "😘", "😍", "😆", "😜", "😅", "😂", "😱", "😞", "🥰", "💡", "🔥", "✅", "🚀",
];

/// 随机抽取按钮与自定义高亮块的默认候选池（均为积极清晰的高可读表情）
const PLEASANT_POOL: &[&str] = &[
    "💡", "🔥", "✨", "🚀", "📌", "📝", "🎯", "⚡", "🌟", "🎉", "👍", "💎", "🧭", "📚", "🛠️",
    "🧩", "🔔", "🌱", "☀️", "🌈", "🍀", "🎨", "🧠", "💬", "🔍", "📦", "🛡️", "🏆", "☕", "🎵",
];

// ============================================================================
// 系统 Emoji 字体字形覆盖检测（纯 Rust 解析 OpenType cmap Format 4 / Format 12）
// ============================================================================

struct FontEmojiSupport {
    /// 已排序的不相交 Unicode 码位闭区间 `(start, end)`，每个码位均在字体中存在非零字形。
    ranges: Vec<(u32, u32)>,
    /// 推算出的字体最高已发布 Emoji 主版本，用于拦截系统 GSUB 未合字的 ZWJ 组合表情。
    max_zwj_version: emojis::EmojiVersion,
    /// 是否成功读取到系统彩色 Emoji 字体；读取失败时回退到保守的 Unicode 14.0 阈值。
    has_cmap: bool,
}

impl FontEmojiSupport {
    fn has_codepoint(&self, cp: u32) -> bool {
        if !self.has_cmap {
            return true;
        }
        self.ranges
            .binary_search_by(|&(start, end)| {
                if cp < start {
                    std::cmp::Ordering::Greater
                } else if cp > end {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }
}

fn read_u16_be(data: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_u32_be(data: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

/// 仅按 TTF 目录定位并读取 `cmap` 表字节（约几十 KB），避免启动时把整份 5–10MB 的 `seguiemj.ttf` 读进内存。
fn read_ttf_cmap_table(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};

    let mut f = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 12];
    f.read_exact(&mut header).ok()?;
    let num_tables = read_u16_be(&header, 4)? as usize;
    if num_tables == 0 || num_tables > 256 {
        return None;
    }
    let mut dir = vec![0u8; num_tables * 16];
    f.read_exact(&mut dir).ok()?;
    for i in 0..num_tables {
        let rec = i * 16;
        if &dir[rec..rec + 4] == b"cmap" {
            let offset = u64::from(read_u32_be(&dir, rec + 8)?);
            let length = read_u32_be(&dir, rec + 12)? as usize;
            if length == 0 || length > 8 * 1024 * 1024 {
                return None;
            }
            f.seek(SeekFrom::Start(offset)).ok()?;
            let mut cmap = vec![0u8; length];
            f.read_exact(&mut cmap).ok()?;
            return Some(cmap);
        }
    }
    None
}

/// 从 `cmap` 表字节流中解析有效码位闭区间列表（优先 Format 12，兼容 Format 4）。
fn parse_cmap_ranges(cmap: &[u8]) -> Option<Vec<(u32, u32)>> {
    let num_subtables = read_u16_be(cmap, 2)? as usize;

    let mut fmt12_off: Option<usize> = None;
    let mut fmt4_off: Option<usize> = None;
    for i in 0..num_subtables {
        let rec = 4 + i * 8;
        let platform = read_u16_be(cmap, rec)?;
        let encoding = read_u16_be(cmap, rec + 2)?;
        let sub_off = read_u32_be(cmap, rec + 4)? as usize;
        let format = read_u16_be(cmap, sub_off)?;
        if format == 12 && ((platform == 3 && encoding == 10) || (platform == 0 && encoding == 4)) {
            fmt12_off = Some(sub_off);
        } else if format == 4 && ((platform == 3 && encoding == 1) || platform == 0) {
            fmt4_off.get_or_insert(sub_off);
        }
    }

    let mut raw: Vec<(u32, u32)> = Vec::new();
    if let Some(off) = fmt12_off {
        let num_groups = read_u32_be(cmap, off + 12)? as usize;
        for g in 0..num_groups {
            let entry = off + 16 + g * 12;
            let start = read_u32_be(cmap, entry)?;
            let end = read_u32_be(cmap, entry + 4)?;
            let start_gid = read_u32_be(cmap, entry + 8)?;
            if start <= end && (start_gid > 0 || end > start) {
                let adj_start = if start_gid == 0 { start + 1 } else { start };
                if adj_start <= end {
                    raw.push((adj_start, end));
                }
            }
        }
    } else if let Some(off) = fmt4_off {
        let seg_count = (read_u16_be(cmap, off + 6)? / 2) as usize;
        let end_codes_off = off + 14;
        let start_codes_off = end_codes_off + seg_count * 2 + 2;
        let id_delta_off = start_codes_off + seg_count * 2;
        let id_range_off = id_delta_off + seg_count * 2;
        for s in 0..seg_count {
            let start = u32::from(read_u16_be(cmap, start_codes_off + s * 2)?);
            let end = u32::from(read_u16_be(cmap, end_codes_off + s * 2)?);
            if start == 0xFFFF && end == 0xFFFF {
                break;
            }
            let delta = read_u16_be(cmap, id_delta_off + s * 2)? as i16;
            let range_offset = read_u16_be(cmap, id_range_off + s * 2)?;
            if range_offset == 0 {
                if delta != 0 || start > 0 {
                    raw.push((start, end));
                }
            } else {
                for cp in start..=end {
                    let glyph_pos =
                        id_range_off + s * 2 + usize::from(range_offset) + ((cp - start) as usize) * 2;
                    if let Some(gid) = read_u16_be(cmap, glyph_pos) {
                        if gid != 0 {
                            raw.push((cp, cp));
                        }
                    }
                }
            }
        }
    } else {
        return None;
    }

    raw.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        if let Some(last) = merged.last_mut() {
            if s <= last.1.saturating_add(1) {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    Some(merged)
}

fn load_system_emoji_support() -> FontEmojiSupport {
    let mut candidates = Vec::new();
    if let Some(windir) = std::env::var_os("WINDIR") {
        candidates.push(std::path::PathBuf::from(windir).join("Fonts").join("seguiemj.ttf"));
    }
    candidates.push(std::path::PathBuf::from(r"C:\Windows\Fonts\seguiemj.ttf"));

    for path in candidates {
        if let Some(cmap) = read_ttf_cmap_table(&path) {
            if let Some(ranges) = parse_cmap_ranges(&cmap) {
                let mut sup = FontEmojiSupport {
                    ranges,
                    max_zwj_version: emojis::EmojiVersion::new(12, 0),
                    has_cmap: true,
                };
                // 通过各 Unicode 里程碑单码位探测当前系统 seguiemj.ttf 的真实 Emoji 版本，
                // 防止系统 GSUB 未包含更新版本 ZWJ 合字时渲染拆裂成两个表情。
                sup.max_zwj_version = if sup.has_codepoint(0x1FAEB) {
                    emojis::EmojiVersion::new(18, 0)
                } else if sup.has_codepoint(0x1FAEA) {
                    emojis::EmojiVersion::new(17, 0)
                } else if sup.has_codepoint(0x1FAE9) {
                    emojis::EmojiVersion::new(16, 0)
                } else if sup.has_codepoint(0x1FA77) {
                    emojis::EmojiVersion::new(15, 0)
                } else if sup.has_codepoint(0x1FAE0) {
                    emojis::EmojiVersion::new(14, 0)
                } else if sup.has_codepoint(0x1F972) {
                    emojis::EmojiVersion::new(13, 0)
                } else {
                    emojis::EmojiVersion::new(12, 0)
                };
                return sup;
            }
        }
    }

    // 非 Windows 或无法读取系统字体时，使用跨平台稳妥阈值 Emoji 14.0
    FontEmojiSupport {
        ranges: Vec::new(),
        max_zwj_version: emojis::EmojiVersion::new(14, 0),
        has_cmap: false,
    }
}

fn system_support() -> &'static FontEmojiSupport {
    static SUPPORT: OnceLock<FontEmojiSupport> = OnceLock::new();
    SUPPORT.get_or_init(load_system_emoji_support)
}

/// 判断给定 Emoji 能否在当前系统字体中完整、无缺字地渲染（零豆腐块 `▯`、无拆裂 ZWJ）。
pub fn is_supported_emoji(e: &emojis::Emoji) -> bool {
    let s = e.as_str();
    if s.len() > 12 {
        return false;
    }
    let sup = system_support();
    let zwj_count = s.chars().filter(|&c| c == '\u{200D}').count();
    if zwj_count > 1 {
        return false;
    }
    if zwj_count > 0 && e.emoji_version() > sup.max_zwj_version {
        return false;
    }
    if !sup.has_cmap && e.emoji_version() > sup.max_zwj_version {
        return false;
    }
    for ch in s.chars() {
        // 变体选择符与零宽连接符由排版引擎控制，不要求单独占 cmap 槽位
        if matches!(ch, '\u{FE0E}' | '\u{FE0F}' | '\u{200D}') {
            continue;
        }
        // 跳过容易在 Windows 字体里显示成两个字母而不是国旗的区域指示符
        if ('\u{1F1E6}'..='\u{1F1FF}').contains(&ch) {
            return false;
        }
        if !sup.has_codepoint(ch as u32) {
            return false;
        }
    }
    true
}

/// 判断任意表情字符串是否受当前系统字体支持（用于过滤持久化的「最近使用」列表）。
pub fn is_renderable_glyph(s: &str) -> bool {
    let trimmed = s.trim();
    emojis::get(trimmed).is_some_and(is_supported_emoji)
}

pub struct EmojiCategorySpec {
    pub locale_key: &'static str,
    pub icon: &'static str,
    pub emojis: Vec<&'static emojis::Emoji>,
}

/// 7 大核心分类（自动剔除当前系统字体不支持的新版缺字条目）
pub fn categories() -> &'static [EmojiCategorySpec] {
    static CATS: OnceLock<Vec<EmojiCategorySpec>> = OnceLock::new();
    CATS.get_or_init(|| {
        let collect = |groups: &[emojis::Group]| -> Vec<&'static emojis::Emoji> {
            let mut out = Vec::new();
            for &g in groups {
                for e in g.emojis() {
                    if is_supported_emoji(e) {
                        out.push(e);
                    }
                }
            }
            out
        };
        vec![
            EmojiCategorySpec {
                locale_key: "emoji_cat_smileys",
                icon: "icons/face-slightly-smiling-plus.svg",
                emojis: collect(&[
                    emojis::Group::SmileysAndEmotion,
                    emojis::Group::PeopleAndBody,
                ]),
            },
            EmojiCategorySpec {
                locale_key: "emoji_cat_animals",
                icon: "icons/cat.svg",
                emojis: collect(&[emojis::Group::AnimalsAndNature]),
            },
            EmojiCategorySpec {
                locale_key: "emoji_cat_food",
                icon: "icons/apple.svg",
                emojis: collect(&[emojis::Group::FoodAndDrink]),
            },
            EmojiCategorySpec {
                locale_key: "emoji_cat_activities",
                icon: "icons/dumbbell.svg",
                emojis: collect(&[emojis::Group::Activities]),
            },
            EmojiCategorySpec {
                locale_key: "emoji_cat_places",
                icon: "icons/car.svg",
                emojis: collect(&[emojis::Group::TravelAndPlaces]),
            },
            EmojiCategorySpec {
                locale_key: "emoji_cat_objects",
                icon: "icons/lightbulb.svg",
                emojis: collect(&[emojis::Group::Objects]),
            },
            EmojiCategorySpec {
                locale_key: "emoji_cat_symbols",
                icon: "icons/hash.svg",
                emojis: collect(&[emojis::Group::Symbols]),
            },
        ]
    })
}

/// `:smile:` 这类表情短码查询。
pub fn lookup(name: &str) -> Option<&'static str> {
    emojis::get_by_shortcode(name)
        .filter(|e| is_supported_emoji(e))
        .map(|e| e.as_str())
}

/// 判断文本本身是否就是单个标准 Emoji。
pub fn is_single_emoji(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty() && emojis::get(trimmed).is_some()
}

/// 按伪随机种子选取一个清爽美观的表情（用于随机按钮与新建表情高亮块）。
pub fn random_emoji(seed: u64) -> &'static str {
    let idx = (seed as usize) % PLEASANT_POOL.len();
    PLEASANT_POOL[idx]
}

/// 常用中文搜索词到英文/短码关键词的映射，让中文用户搜索“火 / 笑 / 赞 / 灯泡 / 警告”也能精准命中。
fn zh_aliases(query: &str) -> &'static [&'static str] {
    match query {
        "笑" | "开心" | "微笑" | "高兴" => &["smile", "grin", "laugh", "joy", "happy"],
        "哭" | "难过" | "伤心" => &["cry", "sob", "sad", "tear", "disappointed"],
        "爱" | "心" | "爱心" | "喜欢" => &["heart", "love", "kiss"],
        "赞" | "点赞" | "好" | "棒" => &["+1", "thumbs", "clap", "ok", "100"],
        "火" | "热" | "爆" => &["fire", "flame", "hot"],
        "灯泡" | "提示" | "想法" | "灵感" => &["bulb", "idea", "light"],
        "警告" | "注意" | "危险" => &["warning", "alert", "exclamation", "stop", "prohibited"],
        "对" | "勾" | "完成" | "正确" => &["check", "white_check_mark", "heavy_check_mark"],
        "错" | "叉" | "取消" => &["cross", "x", "no_entry"],
        "星" | "星星" | "闪" | "收藏" => &["star", "sparkles", "glow"],
        "火箭" | "发布" | "起飞" => &["rocket", "airplane"],
        "庆祝" | "派对" | "礼花" => &["tada", "party", "confetti", "balloon"],
        "猫" => &["cat"],
        "狗" => &["dog"],
        "咖啡" | "茶" | "喝" => &["coffee", "tea", "cup"],
        "书" | "笔记" | "文档" => &["book", "memo", "page", "notebook", "pencil"],
        "电脑" | "代码" | "开发" => &["computer", "laptop", "keyboard", "gear", "wrench"],
        "时间" | "钟" | "提醒" => &["clock", "alarm", "hourglass", "bell", "calendar"],
        "目标" | "重点" | "置顶" => &["dart", "pushpin", "pin", "bookmark", "trophy"],
        "花" | "植物" | "树" => &["flower", "rose", "blossom", "tree", "leaf", "seedling"],
        "太阳" | "晴" | "天气" => &["sun", "cloud", "rain", "rainbow", "moon"],
        "问号" | "问题" => &["question", "thinking"],
        "感叹" | "重要" => &["exclamation", "bangbang"],
        "钱" | "币" => &["money", "dollar", "gem", "coin"],
        "锁" | "安全" => &["lock", "key", "shield"],
        "音乐" | "歌" => &["music", "notes", "headphones"],
        _ => &[],
    }
}

/// 按英文名称、GitHub 短码或中文常用词搜索表情（自动过滤当前系统不支持的缺字条目），最多返回 80 个匹配结果。
pub fn search(query: &str) -> Vec<&'static emojis::Emoji> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let aliases = zh_aliases(&q);
    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for e in emojis::iter() {
        if !is_supported_emoji(e) {
            continue;
        }
        let name = e.name().to_lowercase();
        let is_direct_hit = e.as_str() == q
            || e.shortcodes().any(|sc| sc == q)
            || name.starts_with(&q)
            || aliases
                .iter()
                .any(|a| e.shortcodes().any(|sc| sc == *a) || name.starts_with(a));
        if is_direct_hit {
            exact.push(e);
        } else if name.contains(&q)
            || e.shortcodes().any(|sc| sc.contains(&q))
            || aliases
                .iter()
                .any(|a| name.contains(a) || e.shortcodes().any(|sc| sc.contains(a)))
        {
            partial.push(e);
        }
        if exact.len() + partial.len() >= 100 {
            break;
        }
    }
    exact.extend(partial);
    exact.truncate(80);
    exact
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_catalog_and_bilingual_search_work() {
        assert_eq!(categories().len(), 7);
        assert!(categories().iter().all(|c| !c.emojis.is_empty()));
        assert!(is_single_emoji("🔥"));
        assert!(!is_single_emoji("hello"));
        assert!(search("rocket").iter().any(|e| e.as_str() == "🚀"));
        assert!(search("thumbsup").iter().any(|e| e.as_str() == "👍"));
        assert!(search("火").iter().any(|e| e.as_str() == "🔥"));
        assert!(search("赞").iter().any(|e| e.as_str() == "👍"));
    }

    #[test]
    fn unsupported_future_unicode_emojis_like_cracking_face_are_filtered_out() {
        // Unicode 18.0 `cracking face` (🫫) 在当前 Windows Segoe UI Emoji 中无字形，必须自动过滤
        assert!(!is_renderable_glyph("🫫"));
        assert!(search("cracking").is_empty());
        for cat in categories() {
            for &e in &cat.emojis {
                assert!(is_supported_emoji(e));
                assert_ne!(e.name(), "cracking face");
            }
        }
        for &g in DEFAULT_RECENT {
            assert!(is_renderable_glyph(g), "DEFAULT_RECENT glyph {g} must be renderable");
        }
        for &g in PLEASANT_POOL {
            assert!(is_renderable_glyph(g), "PLEASANT_POOL glyph {g} must be renderable");
        }
    }
}
