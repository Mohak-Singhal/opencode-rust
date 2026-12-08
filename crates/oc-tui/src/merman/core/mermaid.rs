//! Port of upstream `core/mermaid.ts`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumberedMermaidLine {
    pub line_number: usize,
    pub text: String,
}

pub fn numbered_mermaid_lines(content: &str) -> Vec<NumberedMermaidLine> {
    content
        .split('\n')
        .enumerate()
        .map(|(i, raw)| NumberedMermaidLine {
            line_number: i + 1,
            text: raw.strip_suffix('\r').unwrap_or(raw).trim().to_string(),
        })
        .collect()
}
pub fn meaningful_numbered_mermaid_lines(content: &str) -> Vec<NumberedMermaidLine> {
    numbered_mermaid_lines(content)
        .into_iter()
        .filter(|l| !l.text.is_empty() && !l.text.starts_with("%%"))
        .collect()
}
pub fn first_meaningful_mermaid_line(content: &str) -> Option<String> {
    for raw in content.split('\n') {
        let l = raw.strip_suffix('\r').unwrap_or(raw).trim();
        if !l.is_empty() && !l.starts_with("%%") {
            return Some(l.to_string());
        }
    }
    None
}
pub fn strip_mermaid_quotes(value: &str) -> String {
    let t = value.trim();
    let b = t.as_bytes();
    if t.len() >= 2
        && ((b[0] == b'"' && b[t.len() - 1] == b'"') || (b[0] == b'\'' && b[t.len() - 1] == b'\''))
    {
        return decode_mermaid_text(&t[1..t.len() - 1]);
    }
    decode_mermaid_text(t)
}
pub fn decode_mermaid_text(v: &str) -> String {
    decode_html_strict(v)
}

fn named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "lt" => "<",
        "gt" => ">",
        "amp" => "&",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{a0}",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "hellip" => "…",
        "mdash" => "—",
        "ndash" => "–",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "laquo" => "«",
        "raquo" => "»",
        "times" => "×",
        "divide" => "÷",
        "plusmn" => "±",
        "deg" => "°",
        "micro" => "µ",
        "para" => "¶",
        "sect" => "§",
        "middot" => "·",
        "bull" => "•",
        "dagger" => "†",
        "Dagger" => "‡",
        "permil" => "‰",
        "prime" => "′",
        "Prime" => "″",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "curren" => "¤",
        "brvbar" => "¦",
        "uml" => "¨",
        "ordf" => "ª",
        "ordm" => "º",
        "iexcl" => "¡",
        "iquest" => "¿",
        "szlig" => "ß",
        "agrave" => "à",
        "aacute" => "á",
        "acirc" => "â",
        "atilde" => "ã",
        "auml" => "ä",
        "aring" => "å",
        "aelig" => "æ",
        "ccedil" => "ç",
        "egrave" => "è",
        "eacute" => "é",
        "ecirc" => "ê",
        "euml" => "ë",
        "igrave" => "ì",
        "iacute" => "í",
        "icirc" => "î",
        "iuml" => "ï",
        "ntilde" => "ñ",
        "ograve" => "ò",
        "oacute" => "ó",
        "ocirc" => "ô",
        "otilde" => "õ",
        "ouml" => "ö",
        "oslash" => "ø",
        "ugrave" => "ù",
        "uacute" => "ú",
        "ucirc" => "û",
        "uuml" => "ü",
        "yacute" => "ý",
        "yuml" => "ÿ",
        "Agrave" => "À",
        "Aacute" => "Á",
        "Acirc" => "Â",
        "Atilde" => "Ã",
        "Auml" => "Ä",
        "Aring" => "Å",
        "AElig" => "Æ",
        "Ccedil" => "Ç",
        "Egrave" => "È",
        "Eacute" => "É",
        "Ecirc" => "Ê",
        "Euml" => "Ë",
        "Igrave" => "Ì",
        "Iacute" => "Í",
        "Icirc" => "Î",
        "Iuml" => "Ï",
        "Ntilde" => "Ñ",
        "Ograve" => "Ò",
        "Oacute" => "Ó",
        "Ocirc" => "Ô",
        "Otilde" => "Õ",
        "Ouml" => "Ö",
        "Oslash" => "Ø",
        "Ugrave" => "Ù",
        "Uacute" => "Ú",
        "Ucirc" => "Û",
        "Uuml" => "Ü",
        "Yacute" => "Ý",
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "omicron" => "ο",
        "pi" => "π",
        "rho" => "ρ",
        "sigma" => "σ",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Alpha" => "Α",
        "Beta" => "Β",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Phi" => "Φ",
        "Omega" => "Ω",
        "larr" => "←",
        "uarr" => "↑",
        "rarr" => "→",
        "darr" => "↓",
        "harr" => "↔",
        "minus" => "−",
        "lowast" => "∗",
        "radic" => "√",
        "prop" => "∝",
        "infin" => "∞",
        "ang" => "∠",
        "and" => "∧",
        "or" => "∨",
        "cap" => "∩",
        "cup" => "∪",
        "int" => "∫",
        "there4" => "∴",
        "sim" => "∼",
        "cong" => "≅",
        "asymp" => "≈",
        "ne" => "≠",
        "equiv" => "≡",
        "le" => "≤",
        "ge" => "≥",
        "sub" => "⊂",
        "sup" => "⊃",
        "nsub" => "⊄",
        "sube" => "⊆",
        "supe" => "⊇",
        "oplus" => "⊕",
        "otimes" => "⊗",
        "perp" => "⊥",
        "sdot" => "⋅",
        "lceil" => "⌈",
        "rceil" => "⌉",
        "lfloor" => "⌊",
        "rfloor" => "⌋",
        "lang" => "〈",
        "rang" => "〉",
        "loz" => "◊",
        "spades" => "♠",
        "clubs" => "♣",
        "hearts" => "♥",
        "diams" => "♦",
        _ => return None,
    })
}

pub fn decode_html_strict(value: &str) -> String {
    if !value.contains('&') {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = value[i..].find(';') {
                if let Some(d) = decode_entity_body(&value[i + 1..i + semi]) {
                    out.push_str(&d);
                    i += semi + 1;
                    continue;
                }
            }
        }
        let l = value[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        out.push_str(&value[i..i + l]);
        i += l;
    }
    out
}
fn decode_entity_body(body: &str) -> Option<String> {
    if let Some(hex) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        return char::from_u32(u32::from_str_radix(hex, 16).ok()?).map(|c| c.to_string());
    }
    if let Some(dec) = body.strip_prefix('#') {
        if dec.is_empty() || !dec.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        return char::from_u32(dec.parse().ok()?).map(|c| c.to_string());
    }
    named_entity(body).map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes() {
        assert_eq!(
            decode_mermaid_text("HMAC verify &lt;3s &amp; continue"),
            "HMAC verify <3s & continue"
        );
        assert_eq!(decode_mermaid_text("result &#x2265; 1"), "result ≥ 1");
        assert_eq!(decode_mermaid_text("a &#8805; b"), "a ≥ b");
        assert_eq!(
            decode_mermaid_text("&unknownentity; stays"),
            "&unknownentity; stays"
        );
    }
    #[test]
    fn strips() {
        assert_eq!(strip_mermaid_quotes("\"hello\""), "hello");
        assert_eq!(strip_mermaid_quotes("'hello'"), "hello");
        assert_eq!(strip_mermaid_quotes(" plain "), "plain");
    }
}
