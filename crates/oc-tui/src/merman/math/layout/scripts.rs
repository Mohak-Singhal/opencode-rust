//! Unicode super/subscript tables and script-text rendering of simple nodes.

use crate::merman::math::types::*;

const SUPERSCRIPTS: [(&str, &str); 16] = [
    ("0", "⁰"),
    ("1", "¹"),
    ("2", "²"),
    ("3", "³"),
    ("4", "⁴"),
    ("5", "⁵"),
    ("6", "⁶"),
    ("7", "⁷"),
    ("8", "⁸"),
    ("9", "⁹"),
    ("+", "⁺"),
    ("-", "⁻"),
    ("=", "⁼"),
    ("(", "⁽"),
    (")", "⁾"),
    ("n", "ⁿ"),
];
const SUPERSCRIPTS_I: [(&str, &str); 1] = [("i", "ⁱ")];
const SUBSCRIPTS: [(&str, &str); 21] = [
    ("0", "₀"),
    ("1", "₁"),
    ("2", "₂"),
    ("3", "₃"),
    ("4", "₄"),
    ("5", "₅"),
    ("6", "₆"),
    ("7", "₇"),
    ("8", "₈"),
    ("9", "₉"),
    ("+", "₊"),
    ("-", "₋"),
    ("=", "₌"),
    ("(", "₍"),
    (")", "₎"),
    ("a", "ₐ"),
    ("e", "ₑ"),
    ("h", "ₕ"),
    ("i", "ᵢ"),
    ("j", "ⱼ"),
    ("k", "ₖ"),
];
const SUBSCRIPTS_MORE: [(&str, &str); 8] = [
    ("l", "ₗ"),
    ("m", "ₘ"),
    ("n", "ₙ"),
    ("o", "ₒ"),
    ("p", "ₚ"),
    ("r", "ᵣ"),
    ("s", "ₛ"),
    ("t", "ₜ"),
];
const SUBSCRIPTS_X: [(&str, &str); 1] = [("x", "ₓ")];
const INLINE_SUPERSCRIPTS: [(&str, &str); 40] = [
    ("a", "ᵃ"),
    ("b", "ᵇ"),
    ("c", "ᶜ"),
    ("d", "ᵈ"),
    ("e", "ᵉ"),
    ("f", "ᶠ"),
    ("g", "ᵍ"),
    ("h", "ʰ"),
    ("j", "ʲ"),
    ("k", "ᵏ"),
    ("l", "ˡ"),
    ("m", "ᵐ"),
    ("o", "ᵒ"),
    ("p", "ᵖ"),
    ("r", "ʳ"),
    ("s", "ˢ"),
    ("t", "ᵗ"),
    ("u", "ᵘ"),
    ("v", "ᵛ"),
    ("w", "ʷ"),
    ("x", "ˣ"),
    ("y", "ʸ"),
    ("z", "ᶻ"),
    ("A", "ᴬ"),
    ("B", "ᴮ"),
    ("D", "ᴰ"),
    ("E", "ᴱ"),
    ("G", "ᴳ"),
    ("H", "ᴴ"),
    ("I", "ᴵ"),
    ("J", "ᴶ"),
    ("K", "ᴷ"),
    ("L", "ᴸ"),
    ("M", "ᴹ"),
    ("N", "ᴺ"),
    ("O", "ᴼ"),
    ("P", "ᴾ"),
    ("R", "ᴿ"),
    ("T", "ᵀ"),
    ("U", "ᵁ"),
];
const INLINE_SUPERSCRIPTS2: [(&str, &str); 14] = [
    ("V", "ⱽ"),
    ("W", "ᵂ"),
    ("α", "ᵅ"),
    ("β", "ᵝ"),
    ("γ", "ᵞ"),
    ("δ", "ᵟ"),
    ("ε", "ᵋ"),
    ("θ", "ᶿ"),
    ("ι", "ᶥ"),
    ("ϕ", "ᵠ"),
    ("φ", "ᵠ"),
    ("χ", "ᵡ"),
    ("′", "′"),
    ("", ""),
];
const INLINE_SUBSCRIPTS: [(&str, &str); 6] = [
    ("β", "ᵦ"),
    ("γ", "ᵧ"),
    ("ρ", "ᵨ"),
    ("ϕ", "ᵩ"),
    ("φ", "ᵩ"),
    ("χ", "ᵪ"),
];

pub fn simple_node_text(node: &MathNode) -> Option<String> {
    match node {
        MathNode::Symbol { value, .. } | MathNode::Text(value) => Some(value.clone()),
        MathNode::Operator { value, .. } => Some(value.clone()),
        MathNode::Row(body) => {
            let mut out = String::new();
            for c in body {
                out.push_str(&simple_node_text(c)?);
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn script_text(node: &MathNode, superscript: bool, inline: bool) -> Option<String> {
    let value = simple_node_text(node)?;
    let mut result = String::new();
    for ch in value.chars() {
        let key = ch.to_string();
        let mapped = if superscript {
            SUPERSCRIPTS
                .iter()
                .chain(SUPERSCRIPTS_I.iter())
                .chain(INLINE_SUPERSCRIPTS.iter())
                .chain(INLINE_SUPERSCRIPTS2.iter())
                .filter(|(_k, _)| {
                    inline
                        || !INLINE_SUPERSCRIPTS
                            .iter()
                            .chain(INLINE_SUPERSCRIPTS2.iter())
                            .any(|(ik, _)| ik == &key.as_str())
                })
                .find(|(k, _)| *k == key.as_str())
                .map(|(_, v)| *v)
        } else {
            SUBSCRIPTS
                .iter()
                .chain(SUBSCRIPTS_MORE.iter())
                .chain(SUBSCRIPTS_X.iter())
                .chain(INLINE_SUBSCRIPTS.iter())
                .filter(|(_k, _)| {
                    inline || !INLINE_SUBSCRIPTS.iter().any(|(ik, _)| ik == &key.as_str())
                })
                .find(|(k, _)| *k == key.as_str())
                .map(|(_, v)| *v)
        };
        {
            let m = mapped?;
            result.push_str(m)
        }
    }
    Some(result)
}
