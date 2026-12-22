//! CSS / HTML 颜色解析：`#rgb`、`rgb()`、`hsl()` 与颜色名。

/// 将 RGBA 颜色转换为大写 6 位十六进制（如 `[255, 0, 0, 255]` → `"FF0000"`），供 Word OOXML 导出使用。
pub fn rgba_to_hex6(rgba: [u8; 4]) -> String {
    format!("{:02X}{:02X}{:02X}", rgba[0], rgba[1], rgba[2])
}

/// 解析 HTML/CSS 颜色值：支持 `#RGB`、`#RGBA`、`#RRGGBB`、`#RRGGBBAA`、`rgb()`、`rgba()`、
/// `hsl()`、`hsla()` 以及全部 148 个 W3C CSS3 命名色与 `transparent`（`allow_bare_hex` 用于兼容 `<font color="ff0000">`）。
pub fn parse_css_color(raw: &str) -> Option<[u8; 4]> {
    parse_color_impl(raw, false)
}

pub fn parse_html_color(raw: &str) -> Option<[u8; 4]> {
    parse_color_impl(raw, true)
}

fn parse_color_impl(raw: &str, allow_bare_hex: bool) -> Option<[u8; 4]> {
    let s = raw.trim().trim_end_matches("!important").trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some([0, 0, 0, 0]);
    }
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_rgb_func(inner);
    }
    if let Some(inner) = lower
        .strip_prefix("hsla(")
        .or_else(|| lower.strip_prefix("hsl("))
        .and_then(|r| r.strip_suffix(')'))
    {
        return parse_hsl_func(inner);
    }
    if let Some(rgb) = lookup_named_css_color(&lower) {
        return Some([
            ((rgb >> 16) & 0xFF) as u8,
            ((rgb >> 8) & 0xFF) as u8,
            (rgb & 0xFF) as u8,
            255,
        ]);
    }
    if allow_bare_hex && (s.len() == 6 || s.len() == 3) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return parse_hex_color(s);
    }
    None
}

fn parse_hex_color(hex: &str) -> Option<[u8; 4]> {
    let b = hex.as_bytes();
    let h = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let pair = |a: u8, c: u8| -> Option<u8> { Some((h(a)? << 4) | h(c)?) };
    match b.len() {
        3 => Some([pair(b[0], b[0])?, pair(b[1], b[1])?, pair(b[2], b[2])?, 255]),
        4 => Some([
            pair(b[0], b[0])?,
            pair(b[1], b[1])?,
            pair(b[2], b[2])?,
            pair(b[3], b[3])?,
        ]),
        6 => Some([pair(b[0], b[1])?, pair(b[2], b[3])?, pair(b[4], b[5])?, 255]),
        8 => Some([
            pair(b[0], b[1])?,
            pair(b[2], b[3])?,
            pair(b[4], b[5])?,
            pair(b[6], b[7])?,
        ]),
        _ => None,
    }
}

fn parse_rgb_func(inner: &str) -> Option<[u8; 4]> {
    let normalized = inner.replace(['/', ','], " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() < 3 {
        return None;
    }
    let ch = |tok: &str| -> Option<u8> {
        if let Some(pct) = tok.strip_suffix('%') {
            let v = pct.parse::<f32>().ok()?.clamp(0.0, 100.0);
            Some((v * 2.55).round() as u8)
        } else {
            Some(tok.parse::<f32>().ok()?.clamp(0.0, 255.0).round() as u8)
        }
    };
    let a = if let Some(a_tok) = parts.get(3) {
        if let Some(pct) = a_tok.strip_suffix('%') {
            (pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
        } else {
            (a_tok.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    } else {
        255
    };
    Some([ch(parts[0])?, ch(parts[1])?, ch(parts[2])?, a])
}

fn parse_hsl_func(inner: &str) -> Option<[u8; 4]> {
    let normalized = inner.replace(['/', ','], " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() < 3 {
        return None;
    }
    let h_raw = parts[0]
        .strip_suffix("deg")
        .unwrap_or(parts[0])
        .parse::<f32>()
        .ok()?;
    let h = ((h_raw % 360.0) + 360.0) % 360.0 / 360.0;
    let s = parts[1].strip_suffix('%')?.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
    let l = parts[2].strip_suffix('%')?.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
    let a = if let Some(a_tok) = parts.get(3) {
        if let Some(pct) = a_tok.strip_suffix('%') {
            (pct.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8
        } else {
            (a_tok.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8
        }
    } else {
        255
    };
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let hue2rgb = |mut t: f32| -> f32 {
            if t < 0.0 { t += 1.0; }
            if t > 1.0 { t -= 1.0; }
            if t < 1.0 / 6.0 { return p + (q - p) * 6.0 * t; }
            if t < 0.5 { return q; }
            if t < 2.0 / 3.0 { return p + (q - p) * (2.0 / 3.0 - t) * 6.0; }
            p
        };
        (hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
    };
    Some([
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
        a,
    ])
}

/// 全部 148 个标准 W3C CSS3 命名色（严格按字母升序排列，供二分查找 O(log N)）。
const CSS_NAMED_COLORS: &[(&str, u32)] = &[
    ("aliceblue", 0xF0F8FF), ("antiquewhite", 0xFAEBD7), ("aqua", 0x00FFFF),
    ("aquamarine", 0x7FFFD4), ("azure", 0xF0FFFF), ("beige", 0xF5F5DC),
    ("bisque", 0xFFE4C4), ("black", 0x000000), ("blanchedalmond", 0xFFEBCD),
    ("blue", 0x0000FF), ("blueviolet", 0x8A2BE2), ("brown", 0xA52A2A),
    ("burlywood", 0xDEB887), ("cadetblue", 0x5F9EA0), ("chartreuse", 0x7FFF00),
    ("chocolate", 0xD2691E), ("coral", 0xFF7F50), ("cornflowerblue", 0x6495ED),
    ("cornsilk", 0xFFF8DC), ("crimson", 0xDC143C), ("cyan", 0x00FFFF),
    ("darkblue", 0x00008B), ("darkcyan", 0x008B8B), ("darkgoldenrod", 0xB8860B),
    ("darkgray", 0xA9A9A9), ("darkgreen", 0x006400), ("darkgrey", 0xA9A9A9),
    ("darkkhaki", 0xBDB76B), ("darkmagenta", 0x8B008B), ("darkolivegreen", 0x556B2F),
    ("darkorange", 0xFF8C00), ("darkorchid", 0x9932CC), ("darkred", 0x8B0000),
    ("darksalmon", 0xE9967A), ("darkseagreen", 0x8FBC8F), ("darkslateblue", 0x483D8B),
    ("darkslategray", 0x2F4F4F), ("darkslategrey", 0x2F4F4F), ("darkturquoise", 0x00CED1),
    ("darkviolet", 0x9400D3), ("deeppink", 0xFF1493), ("deepskyblue", 0x00BFFF),
    ("dimgray", 0x696969), ("dimgrey", 0x696969), ("dodgerblue", 0x1E90FF),
    ("firebrick", 0xB22222), ("floralwhite", 0xFFFAF0), ("forestgreen", 0x228B22),
    ("fuchsia", 0xFF00FF), ("gainsboro", 0xDCDCDC), ("ghostwhite", 0xF8F8FF),
    ("gold", 0xFFD700), ("goldenrod", 0xDAA520), ("gray", 0x808080),
    ("green", 0x008000), ("greenyellow", 0xADFF2F), ("grey", 0x808080),
    ("honeydew", 0xF0FFF0), ("hotpink", 0xFF69B4), ("indianred", 0xCD5C5C),
    ("indigo", 0x4B0082), ("ivory", 0xFFFFF0), ("khaki", 0xF0E68C),
    ("lavender", 0xE6E6FA), ("lavenderblush", 0xFFF0F5), ("lawngreen", 0x7CFC00),
    ("lemonchiffon", 0xFFFACD), ("lightblue", 0xADD8E6), ("lightcoral", 0xF08080),
    ("lightcyan", 0xE0FFFF), ("lightgoldenrodyellow", 0xFAFAD2), ("lightgray", 0xD3D3D3),
    ("lightgreen", 0x90EE90), ("lightgrey", 0xD3D3D3), ("lightpink", 0xFFB6C1),
    ("lightsalmon", 0xFFA07A), ("lightseagreen", 0x20B2AA), ("lightskyblue", 0x87CEFA),
    ("lightslategray", 0x778899), ("lightslategrey", 0x778899), ("lightsteelblue", 0xB0C4DE),
    ("lightyellow", 0xFFFFE0), ("lime", 0x00FF00), ("limegreen", 0x32CD32),
    ("linen", 0xFAF0E6), ("magenta", 0xFF00FF), ("maroon", 0x800000),
    ("mediumaquamarine", 0x66CDAA), ("mediumblue", 0x0000CD), ("mediumorchid", 0xBA55D3),
    ("mediumpurple", 0x9370DB), ("mediumseagreen", 0x3CB371), ("mediumslateblue", 0x7B68EE),
    ("mediumspringgreen", 0x00FA9A), ("mediumturquoise", 0x48D1CC), ("mediumvioletred", 0xC71585),
    ("midnightblue", 0x191970), ("mintcream", 0xF5FFFA), ("mistyrose", 0xFFE4E1),
    ("moccasin", 0xFFE4B5), ("navajowhite", 0xFFDEAD), ("navy", 0x000080),
    ("oldlace", 0xFDF5E6), ("olive", 0x808000), ("olivedrab", 0x6B8E23),
    ("orange", 0xFFA500), ("orangered", 0xFF4500), ("orchid", 0xDA70D6),
    ("palegoldenrod", 0xEEE8AA), ("palegreen", 0x98FB98), ("paleturquoise", 0xAFEEEE),
    ("palevioletred", 0xDB7093), ("papayawhip", 0xFFEFD5), ("peachpuff", 0xFFDAB9),
    ("peru", 0xCD853F), ("pink", 0xFFC0CB), ("plum", 0xDDA0DD),
    ("powderblue", 0xB0E0E6), ("purple", 0x800080), ("rebeccapurple", 0x663399),
    ("red", 0xFF0000), ("rosybrown", 0xBC8F8F), ("royalblue", 0x4169E1),
    ("saddlebrown", 0x8B4513), ("salmon", 0xFA8072), ("sandybrown", 0xF4A460),
    ("seagreen", 0x2E8B57), ("seashell", 0xFFF5EE), ("sienna", 0xA0522D),
    ("silver", 0xC0C0C0), ("skyblue", 0x87CEEB), ("slateblue", 0x6A5ACD),
    ("slategray", 0x708090), ("slategrey", 0x708090), ("snow", 0xFFFAFA),
    ("springgreen", 0x00FF7F), ("steelblue", 0x4682B4), ("tan", 0xD2B48C),
    ("teal", 0x008080), ("thistle", 0xD8BFD8), ("tomato", 0xFF6347),
    ("turquoise", 0x40E0D0), ("violet", 0xEE82EE), ("wheat", 0xF5DEB3),
    ("white", 0xFFFFFF), ("whitesmoke", 0xF5F5F5), ("yellow", 0xFFFF00),
    ("yellowgreen", 0x9ACD32),
];

fn lookup_named_css_color(lower: &str) -> Option<u32> {
    CSS_NAMED_COLORS
        .binary_search_by_key(&lower, |&(name, _)| name)
        .ok()
        .map(|ix| CSS_NAMED_COLORS[ix].1)
}
