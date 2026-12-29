//! Deal with bytes, chars, and kinds.

use crate::util::unicode::PUNCTUATION;
use alloc::{format, string::String};
use core::str;

/// Character kinds.
#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    /// Whitespace.
    ///
    /// ## Example
    ///
    /// ```markdown
    /// > | **a_b_ c**.
    ///    ^      ^    ^
    /// ```
    Whitespace,
    /// Punctuation.
    ///
    /// ## Example
    ///
    /// ```markdown
    /// > | **a_b_ c**.
    ///     ^^ ^ ^    ^
    /// ```
    Punctuation,
    /// Everything else.
    ///
    /// ## Example
    ///
    /// ```markdown
    /// > | **a_b_ c**.
    ///       ^ ^  ^
    /// ```
    Other,
}

/// Get a [`char`][] right before `index` in bytes (`&[u8]`).
///
/// In most cases, markdown operates on ASCII bytes.
/// In a few cases, it is unicode aware, so we need to find an actual char.
pub fn before_index(bytes: &[u8], index: usize) -> Option<char> {
    let start = if index < 4 { 0 } else { index - 4 };
    String::from_utf8_lossy(&bytes[start..index]).chars().last()
}

/// Get a [`char`][] right at `index` in bytes (`&[u8]`).
///
/// In most cases, markdown operates on ASCII bytes.
/// In a few cases, it is unicode aware, so we need to find an actual char.
pub fn after_index(bytes: &[u8], index: usize) -> Option<char> {
    let end = if index + 4 > bytes.len() {
        bytes.len()
    } else {
        index + 4
    };
    String::from_utf8_lossy(&bytes[index..end]).chars().next()
}

/// Classify a char at `index` in bytes (`&[u8]`).
pub fn kind_after_index(bytes: &[u8], index: usize) -> Kind {
    if index == bytes.len() {
        Kind::Whitespace
    } else {
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            Kind::Whitespace
        } else if byte.is_ascii_punctuation() {
            Kind::Punctuation
        } else if byte.is_ascii_alphanumeric() {
            Kind::Other
        } else {
            // Otherwise: seems to be an ASCII control, so it seems to be a
            // non-ASCII `char`.
            classify_opt(after_index(bytes, index))
        }
    }
}

/// Classify whether a `char` represents whitespace, punctuation, or something
/// else.
///
/// Used for attention (emphasis, strong), whose sequences can open or close
/// based on the class of surrounding characters.
///
/// ## References
///
/// * [`micromark-util-classify-character` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark-util-classify-character/dev/index.js)
pub fn classify(char: char) -> Kind {
    // Unicode whitespace.
    if char.is_whitespace() {
        Kind::Whitespace
    }
    // Unicode punctuation.
    else if char.is_ascii_punctuation() || PUNCTUATION.contains(&char) {
        Kind::Punctuation
    }
    // Everything else.
    else {
        Kind::Other
    }
}

/// Character kinds for attention (emphasis, strong, GFM strikethrough) flanking
/// checks following the `markdown-cjk-friendly` extension to `CommonMark`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttentionKind {
    /// Unicode whitespace, or start/end of input.
    Whitespace,
    /// Non-CJK Unicode punctuation (General Categories `P*` / `S*`).
    NonCjkPunctuation,
    /// CJK Unicode punctuation (fullwidth/halfwidth CJK punctuation, or
    /// ambiguous CJK quotes followed by `U+FE01`).
    CjkPunctuation,
    /// CJK non-punctuation characters (Han, Kana, Hangul, Bopomofo, fullwidth
    /// alphanumerics, or Ideographic Variation Selectors).
    CjkOther,
    /// Everything else (Latin, digits, Cyrillic, emoji, etc.).
    NonCjkOther,
}

impl AttentionKind {
    /// Whether this character class is Unicode punctuation (either CJK or non-CJK).
    pub fn is_punctuation(self) -> bool {
        matches!(self, Self::NonCjkPunctuation | Self::CjkPunctuation)
    }
}

/// Whether `char` is a CJK character per the `markdown-cjk-friendly` spec
/// (`UAX #11` East Asian Width `W` / `F` / `H` excluding default-emoji
/// presentation characters, plus `UAX #24` `Script=Hangul`).
fn is_cjk(char: char) -> bool {
    matches!(
        char as u32,
        // Hangul Jamo (includes medial vowels & trailing consonants)
        0x1100..=0x11FF
            // Left/Right-Pointing Angle Bracket (EAW=W)
            | 0x2329..=0x232A
            // CJK Radicals Supplement, Kangxi Radicals, Ideographic Description Characters
            | 0x2E80..=0x2FFF
            // CJK Symbols and Punctuation (excluding U+3000 space and U+303F half fill space)
            | 0x3001..=0x303E
            // Hiragana, Katakana, Bopomofo, Hangul Compatibility Jamo, Kanbun,
            // Bopomofo Extended, CJK Strokes, Katakana Phonetic Extensions,
            // Enclosed CJK Letters and Months, CJK Compatibility,
            // CJK Unified Ideographs Extension A
            | 0x3040..=0x4DBF
            // CJK Unified Ideographs (skips U+4DC0..=U+4DFF Yijing Hexagram Symbols, EAW=N)
            | 0x4E00..=0x9FFF
            // Yi Syllables & Yi Radicals
            | 0xA000..=0xA4CF
            // Hangul Jamo Extended-A
            | 0xA960..=0xA97F
            // Hangul Syllables
            | 0xAC00..=0xD7A3
            // Hangul Jamo Extended-B
            | 0xD7B0..=0xD7FF
            // CJK Compatibility Ideographs
            | 0xF900..=0xFAFF
            // Vertical Forms
            | 0xFE10..=0xFE1F
            // CJK Compatibility Forms & Small Form Variants
            | 0xFE30..=0xFE6F
            // Fullwidth ASCII Variants & Brackets (EAW=F),
            // Halfwidth CJK Punctuation, Halfwidth Katakana & Hangul (EAW=H)
            | 0xFF01..=0xFFDC
            // Fullwidth Symbol Variants (EAW=F)
            | 0xFFE0..=0xFFE6
            // Halfwidth Symbol Variants (EAW=H)
            | 0xFFE8..=0xFFEE
            // Ideographic Symbols and Punctuation
            | 0x16FE0..=0x16FFF
            // Tangut, Tangut Components, Khitan Small Script, Tangut Supplement
            | 0x17000..=0x18D7F
            // Kana Extended-B, Kana Supplement, Kana Extended-A, Small Kana Extension, Nushu
            | 0x1AFF0..=0x1B2FF
            // Enclosed Ideographic Supplement (non-default-emoji characters)
            | 0x1F200
            | 0x1F202
            | 0x1F210..=0x1F219
            | 0x1F21B..=0x1F22E
            | 0x1F230..=0x1F231
            | 0x1F237
            | 0x1F23B
            | 0x1F240..=0x1F248
            // SIP: CJK Unified Ideographs Extensions B-F & Compatibility Supplement
            | 0x20000..=0x2FFFD
            // TIP: CJK Unified Ideographs Extensions G-I
            | 0x30000..=0x3FFFD
    )
}

/// Whether `char` is a CJK-ambiguous quotation mark that has a standardized
/// fullwidth form with `U+FE01` in `StandardizedVariants.txt`.
fn is_cjk_ambiguous_quote(char: char) -> bool {
    matches!(char, '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}')
}

/// Classify a single `char` for CJK-friendly attention flanking checks.
pub fn classify_attention(char: char) -> AttentionKind {
    if char.is_whitespace() {
        AttentionKind::Whitespace
    } else if char.is_ascii_punctuation() {
        AttentionKind::NonCjkPunctuation
    } else if char.is_ascii() {
        AttentionKind::NonCjkOther
    } else if PUNCTUATION.binary_search(&char).is_ok() {
        if is_cjk(char) {
            AttentionKind::CjkPunctuation
        } else {
            AttentionKind::NonCjkPunctuation
        }
    } else if is_cjk(char) {
        AttentionKind::CjkOther
    } else {
        AttentionKind::NonCjkOther
    }
}

/// Inspect the character (or variation sequence) immediately before `index`
/// for CJK-friendly attention flanking checks.
pub fn attention_before_index(bytes: &[u8], index: usize) -> (Option<char>, AttentionKind) {
    let Some(char) = before_index(bytes, index) else {
        return (None, AttentionKind::Whitespace);
    };
    // Ideographic Variation Selectors (U+E0100..=U+E01EF) always follow CJK ideographs.
    if matches!(char, '\u{E0100}'..='\u{E01EF}') {
        return (Some(char), AttentionKind::CjkOther);
    }
    // General-use Variation Selectors (U+FE00..=U+FE0F).
    if matches!(char, '\u{FE00}'..='\u{FE0F}') {
        if char == '\u{FE0F}' {
            // VS16 requests emoji presentation.
            return (Some(char), AttentionKind::NonCjkOther);
        }
        let prev_index = index.saturating_sub(char.len_utf8());
        if let Some(base) = before_index(bytes, prev_index) {
            if char == '\u{FE01}' && is_cjk_ambiguous_quote(base) {
                return (Some(char), AttentionKind::CjkPunctuation);
            }
            return (Some(char), classify_attention(base));
        }
        return (Some(char), AttentionKind::NonCjkOther);
    }
    (Some(char), classify_attention(char))
}

/// Inspect the character (or variation sequence) immediately at `index`
/// for CJK-friendly attention flanking checks.
pub fn attention_after_index(bytes: &[u8], index: usize) -> (Option<char>, AttentionKind) {
    let Some(char) = after_index(bytes, index) else {
        return (None, AttentionKind::Whitespace);
    };
    if char.is_ascii() {
        return (Some(char), classify_attention(char));
    }
    if is_cjk_ambiguous_quote(char) {
        let next = after_index(bytes, index + char.len_utf8());
        if next == Some('\u{FE01}') {
            return (Some(char), AttentionKind::CjkPunctuation);
        }
    } else if matches!(char, '\u{3030}' | '\u{303D}' | '\u{3297}' | '\u{3299}') {
        // Text-default emoji in CJK blocks switch to emoji presentation with VS16.
        let next = after_index(bytes, index + char.len_utf8());
        if next == Some('\u{FE0F}') {
            return (Some(char), AttentionKind::NonCjkOther);
        }
    }
    (Some(char), classify_attention(char))
}

/// Like [`classify`], but supports eof as whitespace.
pub fn classify_opt(char_opt: Option<char>) -> Kind {
    char_opt.map_or(Kind::Whitespace, classify)
}

/// Format an optional `char` (`none` means eof).
pub fn format_opt(char: Option<char>) -> String {
    char.map_or("end of file".into(), |char| {
        format!("character {}", format(char))
    })
}

/// Format an optional `byte` (`none` means eof).
#[cfg(feature = "log")]
pub fn format_byte_opt(byte: Option<u8>) -> String {
    byte.map_or("end of file".into(), |byte| {
        format!("byte {}", format_byte(byte))
    })
}

/// Format a `char`.
pub fn format(char: char) -> String {
    let representation = format!("U+{:>04X}", char as u32);
    let printable = match char {
        '`' => Some("`` ` ``".into()),
        '!'..='~' => Some(format!("`{}`", char)),
        _ => None,
    };

    if let Some(char) = printable {
        format!("{} ({})", char, representation)
    } else {
        representation
    }
}

/// Format a byte (`u8`).
pub fn format_byte(byte: u8) -> String {
    let representation = format!("U+{:>04X}", byte);
    let printable = match byte {
        b'`' => Some("`` ` ``".into()),
        b'!'..=b'~' => Some(format!("`{}`", str::from_utf8(&[byte]).unwrap())),
        _ => None,
    };

    if let Some(char) = printable {
        format!("{} ({})", char, representation)
    } else {
        representation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn test_classify() {
        assert_eq!(
            classify(' '),
            Kind::Whitespace,
            "should classify whitespace"
        );

        assert_eq!(
            classify('.'),
            Kind::Punctuation,
            "should classify punctuation"
        );

        assert_eq!(classify('a'), Kind::Other, "should classify other");
    }

    #[test]
    fn test_format_opt() {
        assert_eq!(
            format_opt(None),
            "end of file".to_string(),
            "should format an optional char: none -> eof"
        );

        assert_eq!(
            format_opt(Some('!')),
            "character `!` (U+0021)".to_string(),
            "should format an optional char: char -> pretty"
        );
    }

    #[test]
    #[cfg(feature = "log")]
    fn test_format_byte_opt() {
        assert_eq!(
            format_byte_opt(None),
            "end of file".to_string(),
            "should format an optional byte: none -> eof"
        );

        assert_eq!(
            format_byte_opt(Some(b'!')),
            "byte `!` (U+0021)".to_string(),
            "should format an optional byte: char -> pretty"
        );
    }

    #[test]
    fn test_format() {
        assert_eq!(
            format('`'),
            "`` ` `` (U+0060)".to_string(),
            "should format a char: grave accent"
        );

        assert_eq!(
            format('!'),
            "`!` (U+0021)".to_string(),
            "should format a char: regular"
        );

        assert_eq!(
            format(' '),
            "U+0020".to_string(),
            "should format a char: unprintable"
        );
    }

    #[test]
    fn test_format_byte() {
        assert_eq!(
            format_byte(b'`'),
            "`` ` `` (U+0060)".to_string(),
            "should format a byte: grave accent"
        );

        assert_eq!(
            format_byte(b'!'),
            "`!` (U+0021)".to_string(),
            "should format a byte: regular"
        );

        assert_eq!(
            format_byte(b' '),
            "U+0020".to_string(),
            "should format a byte: unprintable"
        );
    }

    #[test]
    fn test_classify_attention() {
        assert!(
            PUNCTUATION.windows(2).all(|w| w[0] < w[1]),
            "PUNCTUATION table must stay strictly sorted for binary_search"
        );
        assert_eq!(classify_attention(' '), AttentionKind::Whitespace);
        assert_eq!(classify_attention('\u{3000}'), AttentionKind::Whitespace);
        assert_eq!(classify_attention('a'), AttentionKind::NonCjkOther);
        assert_eq!(classify_attention('"'), AttentionKind::NonCjkPunctuation);
        assert_eq!(classify_attention('“'), AttentionKind::NonCjkPunctuation);
        assert_eq!(classify_attention('中'), AttentionKind::CjkOther);
        assert_eq!(classify_attention('あ'), AttentionKind::CjkOther);
        assert_eq!(classify_attention('한'), AttentionKind::CjkOther);
        assert_eq!(classify_attention('（'), AttentionKind::CjkPunctuation);
        assert_eq!(classify_attention('。'), AttentionKind::CjkPunctuation);
        assert_eq!(classify_attention('《'), AttentionKind::CjkPunctuation);

        // Fullwidth standardized variant of ambiguous CJK quote (`“\u{FE01}`).
        let fw_quote = "“\u{FE01}*";
        assert_eq!(
            attention_before_index(fw_quote.as_bytes(), "“\u{FE01}".len()).1,
            AttentionKind::CjkPunctuation
        );
        assert_eq!(
            attention_after_index(fw_quote.as_bytes(), 0).1,
            AttentionKind::CjkPunctuation
        );

        // Ideographic Variation Selector counts as CJK.
        let ivs = "葛\u{E0100}*";
        assert_eq!(
            attention_before_index(ivs.as_bytes(), "葛\u{E0100}".len()).1,
            AttentionKind::CjkOther
        );
    }
}
