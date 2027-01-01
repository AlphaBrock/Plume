//! 文字里用 `$…$`、`$$…$$` 写的公式：找出来，简单的换成普通字符（H × W、x₁、λ），
//! 换不了的拼成一整条 LaTeX 交给 `render/formula.rs` 排版。

/// 文字里的一段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    Words(&'a str),
    /// 不带两边的 `$`
    Math(&'a str),
}

/// 从 `$` 后面开始找公式到哪里结束。开头的 `$` 后面、结尾的 `$` 前面不能是空格，结尾后面不能是数字
/// （和 Pandoc 一样），"$5 和 $10" 不会被当成公式。返回公式和它后面的文字。
fn formula_end(rest: &str) -> Option<(&str, &str)> {
    if let Some(body) = rest.strip_prefix('$') {
        let end = body.find("$$")?;
        return (!body[..end].trim().is_empty()).then(|| (&body[..end], &body[end + 2..]));
    }
    if rest.starts_with(char::is_whitespace) {
        return None;
    }
    let mut escaped = false;
    for (at, c) in rest.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '$' => {
                let (body, after) = (&rest[..at], &rest[at + 1..]);
                let closes = !body.is_empty() && !body.ends_with(char::is_whitespace) && !after.starts_with(|c: char| c.is_ascii_digit());
                return closes.then_some((body, after));
            }
            _ => {}
        }
    }
    None
}

/// 把文字按公式分开。没有公式时只有一段。
pub fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let (mut start, mut from) = (0, 0);
    while let Some(at) = text[from..].find('$').map(|at| from + at) {
        let escaped = text[..at].ends_with('\\');
        match formula_end(&text[at + 1..]).filter(|_| !escaped) {
            Some((math, after)) => {
                if at > start {
                    out.push(Piece::Words(&text[start..at]));
                }
                out.push(Piece::Math(math.trim()));
                start = text.len() - after.len();
                from = start;
            }
            None => from = at + 1,
        }
    }
    if start < text.len() {
        out.push(Piece::Words(&text[start..]));
    }
    out
}

pub fn has_math(text: &str) -> bool {
    text.contains('$') && pieces(text).iter().any(|piece| matches!(piece, Piece::Math(_)))
}

/// 去掉整条公式外面多写的 `$`、`$$`、`\[ \]`、`\( \)`。
pub fn bare(tex: &str) -> &str {
    let tex = tex.trim();
    for (open, close) in [("$$", "$$"), ("$", "$"), ("\\[", "\\]"), ("\\(", "\\)")] {
        if let Some(inner) = tex.strip_prefix(open).and_then(|rest| rest.strip_suffix(close)).filter(|inner| !inner.trim().is_empty()) {
            return inner.trim();
        }
    }
    tex
}

/// 命令和对应的字符
const SYMBOLS: &[(&str, &str)] = &[
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("epsilon", "ε"), ("varepsilon", "ε"), ("zeta", "ζ"),
    ("eta", "η"), ("theta", "θ"), ("iota", "ι"), ("kappa", "κ"), ("lambda", "λ"), ("mu", "μ"), ("nu", "ν"), ("xi", "ξ"),
    ("pi", "π"), ("rho", "ρ"), ("sigma", "σ"), ("tau", "τ"), ("phi", "φ"), ("varphi", "φ"), ("chi", "χ"), ("psi", "ψ"),
    ("omega", "ω"), ("Gamma", "Γ"), ("Delta", "Δ"), ("Theta", "Θ"), ("Lambda", "Λ"), ("Xi", "Ξ"), ("Pi", "Π"),
    ("Sigma", "Σ"), ("Phi", "Φ"), ("Psi", "Ψ"), ("Omega", "Ω"), ("infty", "∞"), ("partial", "∂"), ("nabla", "∇"),
    ("ell", "ℓ"), ("ldots", "…"), ("dots", "…"), ("cdots", "⋯"), ("circ", "°"), ("prime", "′"), ("%", "%"), ("$", "$"),
    ("#", "#"), ("&", "&"), ("_", "_"), ("{", "{"), ("}", "}"), (",", " "), (";", " "), (":", " "), (" ", " "), ("quad", "  "),
    ("|", "‖"), ("Vert", "‖"), ("langle", "⟨"), ("rangle", "⟩"), ("left", ""), ("right", ""), ("sum", "∑"), ("prod", "∏"),
    ("max", "max"), ("min", "min"), ("log", "log"), ("ln", "ln"), ("exp", "exp"), ("sin", "sin"), ("cos", "cos"),
];

/// 两边要空一格的运算符和关系符
const SPACED: &[(&str, &str)] = &[
    ("times", "×"), ("cdot", "·"), ("pm", "±"), ("mp", "∓"), ("div", "÷"), ("leq", "≤"), ("le", "≤"), ("geq", "≥"),
    ("ge", "≥"), ("neq", "≠"), ("ne", "≠"), ("approx", "≈"), ("sim", "∼"), ("equiv", "≡"), ("to", "→"), ("rightarrow", "→"),
    ("leftarrow", "←"), ("Rightarrow", "⇒"), ("mapsto", "↦"), ("in", "∈"), ("notin", "∉"), ("subset", "⊂"), ("cup", "∪"),
    ("cap", "∩"), ("oplus", "⊕"), ("otimes", "⊗"), ("odot", "⊙"), ("propto", "∝"), ("ll", "≪"), ("gg", "≫"), ("mid", "|"),
];

const BLACKBOARD: &[(char, char)] = &[('R', 'ℝ'), ('N', 'ℕ'), ('Z', 'ℤ'), ('Q', 'ℚ'), ('C', 'ℂ'), ('E', '𝔼'), ('P', 'ℙ')];

const SUPERSCRIPT: &[(char, char)] = &[
    ('0', '⁰'), ('1', '¹'), ('2', '²'), ('3', '³'), ('4', '⁴'), ('5', '⁵'), ('6', '⁶'), ('7', '⁷'), ('8', '⁸'), ('9', '⁹'),
    ('+', '⁺'), ('-', '⁻'), ('−', '⁻'), ('n', 'ⁿ'), ('i', 'ⁱ'), ('°', '°'), ('′', '′'),
];
const SUBSCRIPT: &[(char, char)] = &[
    ('0', '₀'), ('1', '₁'), ('2', '₂'), ('3', '₃'), ('4', '₄'), ('5', '₅'), ('6', '₆'), ('7', '₇'), ('8', '₈'), ('9', '₉'),
    ('+', '₊'), ('-', '₋'), ('−', '₋'),
];

fn mapped(text: &str, table: &[(char, char)]) -> Option<String> {
    text.chars().map(|c| table.iter().find(|(from, _)| *from == c).map(|(_, to)| *to)).collect()
}

/// 命令后面的一个参数：`{…}` 里的，或者紧跟着的一个字符、一条命令。返回参数和剩下的。
fn argument(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start();
    if let Some(body) = rest.strip_prefix('{') {
        let (mut depth, mut escaped) = (1, false);
        for (at, c) in body.char_indices() {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((&body[..at], &body[at + 1..]));
                    }
                }
                _ => {}
            }
        }
        return None;
    }
    let end = match rest.strip_prefix('\\') {
        Some(name) => 1 + command(name).len(),
        None => rest.chars().next()?.len_utf8(),
    };
    Some((&rest[..end], &rest[end..]))
}

/// 命令的名字：一串字母，或者一个别的字符
fn command(rest: &str) -> &str {
    let letters = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
    let end = if letters > 0 { letters } else { rest.chars().next().map_or(0, char::len_utf8) };
    &rest[..end]
}

/// 简单的公式换成普通字符。有分式、根号、写不成上下标的字母时是 None。
pub fn to_unicode(tex: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = tex;
    let spaced = |out: &mut String, symbol: &str| {
        // 开头的正负号紧跟着后面的数，不空格
        let unary = out.trim_end().is_empty() || out.ends_with(['(', '[', ',', '=']);
        if unary && matches!(symbol, "±" | "∓" | "−" | "+") {
            out.push_str(symbol);
            return;
        }
        if !out.ends_with(' ') && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(symbol);
        out.push(' ');
    };
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '\\' => {
                let name = command(rest);
                rest = &rest[name.len()..];
                if let Some((_, symbol)) = SPACED.iter().find(|(known, _)| *known == name) {
                    spaced(&mut out, symbol);
                } else if let Some((_, symbol)) = SYMBOLS.iter().find(|(known, _)| *known == name) {
                    out.push_str(symbol);
                } else {
                    match name {
                        "text" | "mathrm" | "textrm" | "operatorname" | "mathsf" | "texttt" | "mathtt" => {
                            let (words, after) = argument(rest)?;
                            if words.contains(['\\', '$']) {
                                return None;
                            }
                            out.push_str(words);
                            rest = after;
                        }
                        "mathbf" | "boldsymbol" | "mathit" | "bm" => {
                            let (inner, after) = argument(rest)?;
                            out.push_str(&to_unicode(inner)?);
                            rest = after;
                        }
                        "mathbb" => {
                            let (inner, after) = argument(rest)?;
                            out.push_str(&mapped(inner.trim(), BLACKBOARD)?);
                            rest = after;
                        }
                        _ => return None,
                    }
                }
            }
            '^' | '_' => {
                let (inner, after) = argument(rest)?;
                let inner = to_unicode(inner)?;
                let inner: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
                out.push_str(&mapped(&inner, if c == '^' { SUPERSCRIPT } else { SUBSCRIPT })?);
                rest = after;
            }
            '{' | '}' => {}
            '-' => spaced(&mut out, "−"),
            '+' | '=' | '<' | '>' => spaced(&mut out, c.encode_utf8(&mut [0; 4])),
            '\'' => out.push('′'),
            '~' => out.push(' '),
            ',' => out.push_str(", "),
            '&' => return None,
            // TeX 里写的空格不算数
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    let text = out.trim();
    (!text.is_empty()).then(|| text.replace("  ", " "))
}

/// 一段带公式的文字里，能换成普通字符的公式都换掉，换不了的照原样留着。
pub fn readable(text: &str) -> String {
    if !has_math(text) {
        return text.to_string();
    }
    let mut out = String::new();
    for piece in pieces(text) {
        match piece {
            Piece::Words(words) => out.push_str(words),
            Piece::Math(math) => match to_unicode(math) {
                Some(plain) => out.push_str(&plain),
                None => {
                    out.push('$');
                    out.push_str(math);
                    out.push('$');
                }
            },
        }
    }
    out
}

/// 放进 `\text{}` 里的字：有特殊含义的字符加上反斜杠。
fn words(text: &str) -> String {
    let mut out = String::from("\\text{");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\backslash "),
            '{' | '}' | '$' | '%' | '&' | '#' | '_' => {
                out.push('\\');
                out.push(c);
            }
            '~' | '^' => {}
            _ => out.push(c),
        }
    }
    out.push('}');
    out
}

/// 一段文字要当公式排时的整条 LaTeX：整段就是一条公式，或者混着换不成普通字符的公式。
/// 没有公式、公式都能换成普通字符时是 None（留作普通文字，照样能改字）。
pub fn whole(text: &str) -> Option<String> {
    let found = pieces(text.trim());
    if let [Piece::Math(math)] = found[..] {
        return Some(math.to_string());
    }
    if !found.iter().any(|piece| matches!(piece, Piece::Math(math) if to_unicode(math).is_none())) {
        return None;
    }
    // 公式里不会有换行，按行拼
    let lines: Vec<String> = text
        .trim()
        .lines()
        .map(|line| {
            pieces(line)
                .into_iter()
                .map(|piece| match piece {
                    Piece::Words(text) => words(text),
                    Piece::Math(math) => format!("{{{math}}}"),
                })
                .collect::<String>()
        })
        .collect();
    Some(match &lines[..] {
        [line] => line.clone(),
        _ => format!("\\begin{{gathered}}{}\\end{{gathered}}", lines.join(" \\\\ ")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_are_found_between_dollar_signs() {
        assert_eq!(pieces("普通文字"), [Piece::Words("普通文字")]);
        assert_eq!(pieces("$x^2$"), [Piece::Math("x^2")]);
        assert_eq!(pieces("$$ x $$"), [Piece::Math("x")]);
        assert_eq!(pieces("特征 $H \\times W$ 维"), [Piece::Words("特征 "), Piece::Math("H \\times W"), Piece::Words(" 维")]);
        for money in ["$5 和 $10", "价格 $5", "US$", "a $ b $ c", "\\$x\\$", "$$", "$$$$"] {
            assert!(!has_math(money), "{money}");
        }
        assert_eq!(pieces(""), []);
    }

    #[test]
    fn simple_formulas_become_plain_characters() {
        for (tex, text) in [
            ("H \\times W \\times 3", "H × W × 3"),
            ("x_1", "x₁"),
            ("x_{12}^2", "x₁₂²"),
            ("\\lambda=0.1", "λ = 0.1"),
            ("\\mathbb{R}^{n}", "ℝⁿ"),
            ("-1", "−1"),
            ("10^{-3}", "10⁻³"),
            ("\\pm 0.5", "±0.5"),
            ("p < 0.05", "p < 0.05"),
            ("\\text{softmax}(z)", "softmax(z)"),
            ("25\\%", "25%"),
        ] {
            assert_eq!(to_unicode(tex).as_deref(), Some(text), "{tex}");
        }
        for tex in ["\\frac{a}{b}", "\\sqrt{x}", "x_k", "\\mathcal{L}", "\\hat{y}", "x^{", ""] {
            assert_eq!(to_unicode(tex), None, "{tex}");
        }
        assert_eq!(readable("步长 $\\eta=10^{-3}$，$\\frac{1}{2}$"), "步长 η = 10⁻³，$\\frac{1}{2}$");
    }

    #[test]
    fn labels_are_typeset_only_when_plain_characters_are_not_enough() {
        assert_eq!(whole("普通"), None);
        assert_eq!(whole("大小 $H \\times W$"), None);
        assert_eq!(whole("$H \\times W$").as_deref(), Some("H \\times W"));
        assert_eq!(whole("损失 $\\mathcal{L}$").as_deref(), Some("\\text{损失 }{\\mathcal{L}}"));
        assert_eq!(whole("损失\n$\\mathcal{L}$").as_deref(), Some("\\begin{gathered}\\text{损失} \\\\ {\\mathcal{L}}\\end{gathered}"));
        assert_eq!(bare(" $$x$$ "), "x");
        assert_eq!(bare("\\[ x \\]"), "x");
        assert_eq!(bare("x + y"), "x + y");
    }
}
