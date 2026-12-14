//! V2 theme document handling: mode selection, merge, expansion and resolution
//! (`theme/src/tui/{select,expand,resolve}.ts`).

mod build;
mod expand;
mod tokens;

pub use expand::{expand, expand_tokens};
pub use tokens::*;

use build::{build_view, contextualize, resolve_hues, tokens_of};
use serde_json::{Map, Value};

const ACTION_VARIANTS: [&str; 3] = ["primary", "secondary", "destructive"];
const ACTION_STATES: [&str; 5] = ["disabled", "pressed", "focused", "selected", "hovered"];
const FEEDBACK: [&str; 4] = ["error", "warning", "success", "info"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::Light => "light",
            Mode::Dark => "dark",
        }
    }
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "light" => Some(Mode::Light),
            "dark" => Some(Mode::Dark),
            _ => None,
        }
    }
    pub fn other(&self) -> Mode {
        match self {
            Mode::Light => Mode::Dark,
            Mode::Dark => Mode::Light,
        }
    }
}

pub fn modes(doc: &Value) -> Vec<Mode> {
    let mut out = Vec::new();
    if doc.get("light").is_some_and(|v| !v.is_null()) {
        out.push(Mode::Light);
    }
    if doc.get("dark").is_some_and(|v| !v.is_null()) {
        out.push(Mode::Dark);
    }
    out
}

/// `mergeTheme`: recursive deep merge of plain objects; arrays/strings replace.
pub fn merge(a: &Value, b: &Value) -> Value {
    let mut out = match a {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    if let Value::Object(bo) = b {
        for (k, v) in bo {
            if v.is_null() {
                continue;
            }
            let merged = if v.is_object() {
                merge(out.get(k).unwrap_or(&Value::Null), v)
            } else {
                v.clone()
            };
            out.insert(k.clone(), merged);
        }
    }
    Value::Object(out)
}

pub fn select(doc: &Value, mode: Mode) -> anyhow::Result<(Value, Mode)> {
    let ms = modes(doc);
    let selected = if ms.contains(&mode) {
        mode
    } else {
        *ms.first()
            .ok_or_else(|| anyhow::anyhow!("Theme must provide at least one mode"))?
    };
    let def = merge(
        doc.get("base").unwrap_or(&Value::Null),
        &doc[selected.as_str()],
    );
    Ok((def, selected))
}

/// Resolve an (unexpanded) merged theme definition.
pub fn resolve_definition(def: &Value) -> anyhow::Result<Theme> {
    let mut def = def.clone();
    expand(&mut def);
    let hues = resolve_hues(&def)?;
    let mut categorical = Vec::new();
    if let Some(cat) = def.get("categorical").and_then(|c| c.as_array()) {
        for name in cat {
            let name = name.as_str().unwrap_or_default();
            match hues.iter().find(|(n, _)| n == name) {
                Some((_, s)) => categorical.push(*s),
                None => anyhow::bail!("Categorical hue \"{name}\" was not found"),
            }
        }
    }
    let base = tokens_of(&def);
    let mut theme = build_view(&base, &hues, &categorical)?;
    let dialog_def = def.get("@dialog").filter(|d| d.is_object());
    let dialog_tokens = match dialog_def {
        Some(over) => contextualize(&base, &tokens_of(over)),
        None => base.clone(),
    };
    let mut dialog = build_view(&dialog_tokens, &hues, &categorical)?;
    // The footer override layers on the dialog surface, so footers keep every dialog token they don't override.
    if let Some(footer) = dialog_def
        .and_then(|d| d.get("@footer"))
        .filter(|f| f.is_object())
    {
        let footer = build_view(&contextualize(&dialog_tokens, footer), &hues, &categorical)?;
        dialog.footer = Some(Box::new(footer));
    }
    theme.dialog = Some(Box::new(dialog));
    Ok(theme)
}

/// Resolve a V2 document for a requested mode. Returns the theme with its effective mode.
pub fn resolve_document(doc: &Value, mode: Mode) -> anyhow::Result<Theme> {
    let (def, effective) = select(doc, mode)?;
    let mut t = resolve_definition(&def)?;
    t.mode = Some(effective);
    if let Some(d) = t.dialog.as_mut() {
        d.mode = Some(effective);
        if let Some(f) = d.footer.as_mut() {
            f.mode = Some(effective);
        }
    }
    Ok(t)
}

/// `parseThemeDocument`: validates every mode and wraps errors.
pub fn parse_document(input: &Value, name: &str) -> anyhow::Result<Value> {
    let wrap = |e: anyhow::Error| {
        let msg = e.to_string();
        let re =
            regex::Regex::new(r#"got ("[^"]*"|\S+)"#).expect("constant regex pattern is valid");
        let value = re
            .captures(&msg)
            .map(|c| c[1].to_string())
            .unwrap_or_else(|| "value".into());
        anyhow::anyhow!("Invalid theme: {name} {value} is an invalid value")
    };
    if !input.get("base").is_some_and(|b| b.is_object()) {
        return Err(wrap(anyhow::anyhow!("missing base")));
    }
    let ms = modes(input);
    if ms.is_empty() {
        return Err(wrap(anyhow::anyhow!("no modes")));
    }
    for m in ms {
        resolve_document(input, m).map_err(wrap)?;
    }
    Ok(input.clone())
}
