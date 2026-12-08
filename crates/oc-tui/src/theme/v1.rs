//! V1 theme resolution and V1 → V2 migration (`theme/src/tui/v1-migrate.ts`).

use super::color::{Oklch, Rgba, ansi, oklch_to_hex, rgb_to_oklch, to_oklch};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const STEPS: [u32; 9] = [100, 200, 300, 400, 500, 600, 700, 800, 900];
const CHROMATIC: [&str; 7] = ["red", "orange", "yellow", "green", "cyan", "blue", "purple"];
const CATEGORICAL_TOKENS: [&str; 7] = [
    "secondary",
    "accent",
    "success",
    "warning",
    "primary",
    "error",
    "info",
];
const MIN_CHROMA: f64 = 0.03;
const LIGHT_THRESHOLD: f64 = 0.6;
const LIGHT_REFS: [&str; 7] = [
    "#fca5a5", "#fdba74", "#fde047", "#86efac", "#67e8f9", "#93c5fd", "#d8b4fe",
];
const DARK_REFS: [&str; 7] = [
    "#b91c1c", "#c2410c", "#a16207", "#15803d", "#0e7490", "#1d4ed8", "#7e22ce",
];

/// Every color key of a V1 theme.
pub const V1_KEYS: [&str; 52] = [
    "primary",
    "secondary",
    "accent",
    "error",
    "warning",
    "success",
    "info",
    "text",
    "textMuted",
    "selectedListItemText",
    "background",
    "backgroundPanel",
    "backgroundElement",
    "backgroundMenu",
    "border",
    "borderActive",
    "borderSubtle",
    "diffAdded",
    "diffRemoved",
    "diffContext",
    "diffHunkHeader",
    "diffHighlightAdded",
    "diffHighlightRemoved",
    "diffAddedBg",
    "diffRemovedBg",
    "diffContextBg",
    "diffLineNumber",
    "diffAddedLineNumberBg",
    "diffRemovedLineNumberBg",
    "markdownText",
    "markdownHeading",
    "markdownLink",
    "markdownLinkText",
    "markdownCode",
    "markdownBlockQuote",
    "markdownEmph",
    "markdownStrong",
    "markdownHorizontalRule",
    "markdownListItem",
    "markdownListEnumeration",
    "markdownImage",
    "markdownImageText",
    "markdownCodeBlock",
    "syntaxComment",
    "syntaxKeyword",
    "syntaxFunction",
    "syntaxVariable",
    "syntaxString",
    "syntaxNumber",
    "syntaxType",
    "syntaxOperator",
    "syntaxPunctuation",
];

/// A V1 theme with every color resolved for one mode.
#[derive(Clone, Debug, Default)]
pub struct V1Resolved {
    pub colors: BTreeMap<String, Rgba>,
    pub has_selected_list_item_text: bool,
}

impl V1Resolved {
    pub fn get(&self, key: &str) -> anyhow::Result<Rgba> {
        self.colors
            .get(key)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Cannot read properties of undefined (reading '{key}')"))
    }
}

pub fn resolve_v1(theme: &Value, mode: &str) -> anyhow::Result<V1Resolved> {
    let empty = Map::new();
    let defs = theme
        .get("defs")
        .and_then(|d| d.as_object())
        .unwrap_or(&empty);
    let tokens = theme
        .get("theme")
        .and_then(|t| t.as_object())
        .unwrap_or(&empty);

    fn resolve_color(
        value: &Value,
        chain: &mut Vec<String>,
        defs: &Map<String, Value>,
        tokens: &Map<String, Value>,
        mode: &str,
    ) -> anyhow::Result<Rgba> {
        match value {
            Value::String(s) => {
                if s == "transparent" || s == "none" {
                    return Ok(Rgba::TRANSPARENT);
                }
                if s.starts_with('#') {
                    return Ok(Rgba::from_hex(s).unwrap_or(Rgba::rgb(0, 0, 0)));
                }
                if chain.contains(s) {
                    let mut c = chain.clone();
                    c.push(s.clone());
                    anyhow::bail!("Circular color reference: {}", c.join(" -> "));
                }
                let next = defs.get(s).or_else(|| tokens.get(s));
                let Some(next) = next else {
                    anyhow::bail!("Color reference \"{s}\" not found in defs or theme");
                };
                chain.push(s.clone());
                let r = resolve_color(next, chain, defs, tokens, mode);
                chain.pop();
                r
            }
            Value::Number(n) => Ok(ansi(n.as_f64().unwrap_or(0.0) as i64)),
            Value::Object(o) => match o.get(mode) {
                Some(v) => resolve_color(v, chain, defs, tokens, mode),
                None => anyhow::bail!("Invalid V1 theme color"),
            },
            _ => anyhow::bail!("Invalid V1 theme color"),
        }
    }

    let mut out = V1Resolved::default();
    for (key, value) in tokens {
        if key == "selectedListItemText" || key == "backgroundMenu" || key == "thinkingOpacity" {
            continue;
        }
        let c = resolve_color(value, &mut Vec::new(), defs, tokens, mode)?;
        out.colors.insert(key.clone(), c);
    }
    out.has_selected_list_item_text = tokens.get("selectedListItemText").is_some();
    let selected = match tokens.get("selectedListItemText") {
        Some(v) => Some(resolve_color(v, &mut Vec::new(), defs, tokens, mode)?),
        None => out.colors.get("background").copied(),
    };
    if let Some(s) = selected {
        out.colors.insert("selectedListItemText".into(), s);
    }
    let menu = match tokens.get("backgroundMenu") {
        Some(v) if !v.is_null() && v != &Value::String(String::new()) => {
            Some(resolve_color(v, &mut Vec::new(), defs, tokens, mode)?)
        }
        _ => out.colors.get("backgroundElement").copied(),
    };
    if let Some(m) = menu {
        out.colors.insert("backgroundMenu".into(), m);
    }
    Ok(out)
}

fn detect_mode(t: &V1Resolved) -> anyhow::Result<&'static str> {
    Ok(
        if t.get("text")?.luminance() > t.get("background")?.luminance() {
            "dark"
        } else {
            "light"
        },
    )
}

/// Migrate a V1 JSON theme document into a V2 `{base, light?, dark?}` document.
pub fn migrate_v1(theme: &Value) -> anyhow::Result<Value> {
    let light = resolve_v1(theme, "light")?;
    let dark = resolve_v1(theme, "dark")?;
    migrate_resolved(&light, &dark)
}

pub fn migrate_resolved(light: &V1Resolved, dark: &V1Resolved) -> anyhow::Result<Value> {
    let lb = light.get("background")?;
    let db = dark.get("background")?;
    if lb.a > 0 && db.a > 0 && lb.same_value(&db) {
        let lm = detect_mode(light)?;
        let dm = detect_mode(dark)?;
        if lm == dm {
            let src = if lm == "light" { light } else { dark };
            let mut def = migrate_mode(src, lm)?;
            let hue = def.as_object_mut().unwrap().remove("hue").unwrap();
            let mut doc = Map::new();
            doc.insert("base".into(), def);
            doc.insert(lm.into(), json!({ "hue": hue }));
            return Ok(Value::Object(doc));
        }
    }
    let mut ld = migrate_mode(light, "light")?;
    let dd = migrate_mode(dark, "dark")?;
    let lhue = ld.as_object_mut().unwrap().remove("hue").unwrap();
    Ok(json!({ "base": ld, "light": { "hue": lhue }, "dark": dd }))
}

/// `theme/src/tui/v1-migrate-new-designs.ts`: V1 colors laid out on the v2.4.2 `opencode` palette.
pub fn migrate_v1_new_designs(theme: &Value) -> anyhow::Result<Value> {
    let light = resolve_v1(theme, "light")?;
    let dark = resolve_v1(theme, "dark")?;
    migrate_resolved_new_designs(&light, &dark)
}

pub fn migrate_resolved_new_designs(
    light: &V1Resolved,
    dark: &V1Resolved,
) -> anyhow::Result<Value> {
    let lb = light.get("background")?;
    let db = dark.get("background")?;
    if lb.a > 0 && db.a > 0 && lb.same_value(&db) {
        let lm = detect_mode(light)?;
        let dm = detect_mode(dark)?;
        if lm == dm {
            let mut definition =
                migrate_mode_new_designs(if lm == "light" { light } else { dark }, lm)?;
            let hue = definition.as_object_mut().unwrap().remove("hue").unwrap();
            let mut doc = Map::new();
            doc.insert("base".into(), definition);
            if lm == "light" {
                doc.insert("light".into(), new_light_overrides(light, hue));
            } else {
                doc.insert("dark".into(), json!({ "hue": hue }));
            }
            return Ok(Value::Object(doc));
        }
    }
    let mut ld = migrate_mode_new_designs(light, "light")?;
    let dd = migrate_mode_new_designs(dark, "dark")?;
    let hue = ld.as_object_mut().unwrap().remove("hue").unwrap();
    Ok(json!({ "base": ld, "light": new_light_overrides(light, hue), "dark": dd }))
}

fn new_light_overrides(theme: &V1Resolved, hue: Value) -> Value {
    let base = if theme
        .get("backgroundPanel")
        .is_ok_and(|color| color.a == 255)
    {
        "$hue.neutral.800".to_string()
    } else {
        dialog_background(theme).unwrap_or_else(|_| "$hue.neutral.800".into())
    };
    json!({
        "hue": hue,
        "@dialog": {
            "background": {
                "base": base,
                "raised": { "high": "$hue.neutral.700" },
                "action": {
                    "primary": { "$hovered": "$hue.neutral.600" },
                    "secondary": { "$hovered": "$hue.neutral.600" }
                }
            }
        }
    })
}

fn migrate_mode_new_designs(theme: &V1Resolved, mode: &str) -> anyhow::Result<Value> {
    let mut definition = migrate_mode_unreferenced(theme, mode)?;
    let object = definition
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid V1 migration definition"))?;
    let (neutral_scale, neutral) = new_neutral_scale(theme, mode)?;
    let (hue, categorical) = new_palette_hues(theme, mode, &neutral, &neutral_scale);
    object.insert("hue".into(), Value::Object(hue));
    object.insert("categorical".into(), categorical);
    // The palette token mappings are identical to the upstream new-designs migration.
    object.insert("text".into(), json!({
        "base": "$hue.neutral.100",
        "muted": "$hue.neutral.200",
        "faint": "$hue.neutral.300",
        "action": {
            "primary": { "base": "$text.base", "$disabled": "$text.faint", "$focused": "$text.base", "$selected": "$hue.interactive.400" },
            "secondary": { "base": "$text.muted", "$hovered": "$text.base", "$focused": "$hue.interactive.200" },
            "destructive": { "base": hex(selected_foreground(theme, theme.get("error")?)?), "$disabled": "$text.faint" }
        },
        "formfield": {
            "base": "$text.base", "$hovered": "$hue.interactive.400", "$focused": "$hue.interactive.400",
            "$pressed": "$hue.interactive.400", "$disabled": "$text.faint", "$selected": "$hue.interactive.400"
        },
        "feedback": {
            "error": { "base": theme.get("error")?.hex() },
            "warning": { "base": theme.get("warning")?.hex() },
            "success": { "base": theme.get("success")?.hex() },
            "info": { "base": theme.get("info")?.hex() }
        }
    }));
    object.insert("background".into(), json!({
        "base": "$hue.neutral.900",
        "raised": { "base": "$hue.neutral.700", "high": "$hue.neutral.600", "max": "$hue.neutral.500" },
        "action": {
            "primary": { "base": "transparent", "$hovered": "$hue.neutral.700", "$focused": "$hue.interactive.600", "$selected": "transparent" },
            "secondary": { "base": "transparent" },
            "destructive": { "base": theme.get("error")?.hex() }
        },
        "formfield": { "base": "$background.base" },
        "feedback": {
            "error": { "base": "$background.base" }, "warning": { "base": "$background.base" },
            "success": { "base": "$background.base" }, "info": { "base": "$background.base" }
        }
    }));
    object.insert("@dialog".into(), json!({
        "background": {
            "base": dialog_background(theme)?,
            "action": { "primary": { "$hovered": "$background.raised.max" }, "secondary": { "$hovered": "$background.raised.max" } }
        }
    }));
    Ok(reference_hues(definition))
}

fn selected_foreground(t: &V1Resolved, bg: Rgba) -> anyhow::Result<Rgba> {
    if t.has_selected_list_item_text {
        return t.get("selectedListItemText");
    }
    let background = t.get("background")?;
    if background.a != 0 {
        return Ok(background);
    }
    let (r, g, b, _) = bg.floats();
    Ok(if 0.299 * r + 0.587 * g + 0.114 * b > 0.5 {
        Rgba::rgb(0, 0, 0)
    } else {
        Rgba::rgb(255, 255, 255)
    })
}

fn hex(color: Rgba) -> String {
    color.hex()
}

// The new migration uses the opencode neutral ladder: text at 100–300, the
// page at 900, and dialog/surface steps at 800–400. Keep the V1 page and text
// anchors, deriving intermediate values in OKLCH so custom themes retain their hue.
#[derive(Clone, Copy)]
struct NewProfile {
    surface: [f64; 6],
    text: [f64; 2],
    hue_lightness: [f64; 9],
    hue_chroma: [f64; 9],
    hue_mid: f64,
    readable: [f64; 5],
    readable_hue: [f64; 4],
}

fn new_profile(mode: &str) -> NewProfile {
    if mode == "dark" {
        NewProfile {
            surface: [0.0, 0.039, 0.057, 0.11, 0.175, 0.253],
            text: [0.719, 0.538],
            hue_lightness: [-0.035, -0.023, -0.003, 0.0, 0.0, 0.095, 0.071, 0.024, 0.012],
            hue_chroma: [0.1, 0.24, 0.22, 1.0, 0.64, 0.2, 0.14, 0.09, 0.07],
            hue_mid: 0.55,
            readable: [0.99, 0.95, 0.92, 0.81, 0.66],
            readable_hue: [0.7, 0.82, 0.92, 0.99],
        }
    } else {
        NewProfile {
            surface: [0.0, -0.015, -0.039, -0.102, -0.145, -0.227],
            text: [0.688, 0.484],
            hue_lightness: [0.083, 0.13, 0.116, 0.0, 0.0, 0.021, -0.002, -0.004, -0.008],
            hue_chroma: [0.19, 0.12, 0.16, 1.0, 0.38, 0.17, 0.1, 0.05, 0.02],
            hue_mid: 0.65,
            readable: [0.97, 0.96, 0.89, 0.74, 0.64],
            readable_hue: [0.78, 0.88, 0.93, 0.97],
        }
    }
}

#[derive(Clone, Copy)]
struct NewNeutral {
    scale: [Oklch; 10],
    page: Oklch,
    page_contrast: f64,
}

fn new_mix(start: Oklch, end: Oklch, amount: f64) -> Oklch {
    let start_hue = if start.c > 0.002 { start.h } else { end.h };
    let end_hue = if end.c > 0.002 { end.h } else { start_hue };
    let hue_delta = (((end_hue - start_hue) % 360.0 + 540.0) % 360.0) - 180.0;
    Oklch {
        l: start.l + (end.l - start.l) * amount,
        c: start.c + (end.c - start.c) * amount,
        h: start_hue + hue_delta * amount,
    }
}

fn new_contrast(first: Rgba, second: Rgba) -> f64 {
    let luminance = |color: Rgba| {
        let channel = |value: f64| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b, _) = color.floats();
        0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
    };
    let (a, b) = (luminance(first), luminance(second));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn new_readable(color: Oklch, page: Oklch, text: Rgba, page_contrast: f64, share: f64) -> Oklch {
    const MINIMUM_SURFACE_CONTRAST: f64 = 4.5;
    const MAXIMUM_DIMMING: f64 = 0.6;
    let target = (page_contrast * share).max(MINIMUM_SURFACE_CONTRAST.min(page_contrast * 0.95));
    let passes = |amount: f64| {
        let mixed = Rgba::from_hex(&oklch_to_hex(new_mix(color, page, amount)))
            .expect("OKLCH mixed color is hex");
        new_contrast(text, mixed) >= target
    };
    if passes(0.0) {
        return color;
    }
    if !passes(MAXIMUM_DIMMING) {
        return new_mix(color, page, MAXIMUM_DIMMING);
    }
    let (mut low, mut high) = (0.0, MAXIMUM_DIMMING);
    for _ in 0..12 {
        let amount = (low + high) / 2.0;
        if passes(amount) {
            high = amount;
        } else {
            low = amount;
        }
    }
    new_mix(color, page, high)
}

fn new_neutral_scale(
    theme: &V1Resolved,
    mode: &str,
) -> anyhow::Result<(Map<String, Value>, NewNeutral)> {
    let profile = new_profile(mode);
    let opaque = |color: Rgba| color.a > 0;
    let background = theme.get("background")?;
    let panel = theme.get("backgroundPanel")?;
    let element = theme
        .get("backgroundElement")
        .or_else(|_| theme.get("backgroundMenu"))?;
    let sources = [(900, background), (700, panel), (600, element)];
    let reference = sources.into_iter().find(|(_, color)| opaque(*color));
    let page_anchor = reference
        .map(|(_, color)| to_oklch(&color))
        .unwrap_or_else(|| {
            to_oklch(&if mode == "dark" {
                Rgba::rgb(0, 0, 0)
            } else {
                Rgba::rgb(255, 255, 255)
            })
        });
    let reference_offset = reference
        .map(|(step, _)| match step {
            900 => profile.surface[0],
            700 => profile.surface[2],
            _ => profile.surface[3],
        })
        .unwrap_or(0.0);
    let page_lightness = page_anchor.l - reference_offset;
    let tint = |colors: &[Rgba]| {
        colors
            .iter()
            .find(|color| opaque(**color))
            .map(|color| to_oklch(color))
            .unwrap_or(page_anchor)
    };
    let tints = [
        tint(&[background, panel, element]),
        tint(&[panel, background, element]),
        tint(&[panel, background, element]),
        tint(&[element, panel, background]),
        tint(&[element, panel, background]),
        tint(&[element, panel, background]),
    ];
    let page = Oklch {
        l: page_lightness,
        ..tints[0]
    };
    let text = theme.get("text")?;
    let page_rgb = Rgba::from_hex(&oklch_to_hex(page)).expect("OKLCH page color is hex");
    let page_contrast = new_contrast(text, page_rgb);
    let mut planned = [0.0; 10];
    let mut scale = Map::new();
    for step in [800, 700, 600, 500, 400] {
        let index = ((900 - step) / 100) as usize;
        let generated = Oklch {
            l: page_lightness + profile.surface[index],
            ..tints[index]
        };
        planned[(step / 100) as usize] = generated.l;
        let color = if step == 400 {
            generated
        } else {
            new_readable(
                generated,
                page,
                text,
                page_contrast,
                profile.readable[index],
            )
        };
        let value = oklch_to_hex(color);
        scale.insert(step.to_string(), Value::String(value));
    }
    planned[9] = page_lightness;
    scale.insert("900".into(), Value::String(hex(background)));
    planned[1] = to_oklch(&text).l;
    scale.insert("100".into(), Value::String(hex(text)));
    for (index, step) in [200, 300].into_iter().enumerate() {
        let color = new_mix(page, to_oklch(&text), profile.text[index]);
        planned[(step / 100) as usize] = color.l;
        scale.insert(step.to_string(), Value::String(oklch_to_hex(color)));
    }
    let muted = theme.get("textMuted")?;
    let muted_l = to_oklch(&muted).l;
    let muted_step = if (muted_l - planned[2]).abs() <= (muted_l - planned[3]).abs() {
        200
    } else {
        300
    };
    planned[(muted_step / 100) as usize] = muted_l;
    scale.insert(muted_step.to_string(), Value::String(hex(muted)));
    for (step, color) in [(800, panel), (700, panel), (600, element)] {
        if color.a == 0 {
            scale.insert(step.to_string(), Value::String(hex(color)));
        }
    }
    Ok((
        scale,
        NewNeutral {
            scale: planned.map(|l| Oklch { l, c: 0.0, h: 0.0 }),
            page,
            page_contrast,
        },
    ))
}

fn new_palette_hues(
    theme: &V1Resolved,
    mode: &str,
    neutral: &NewNeutral,
    scale: &Map<String, Value>,
) -> (Map<String, Value>, Value) {
    let inferred = infer_hues(theme).unwrap_or(Inferred {
        by_hue: BTreeMap::new(),
        by_token: BTreeMap::new(),
    });
    let profile = new_profile(mode);
    let mut hues = Map::new();
    hues.insert("gray".into(), Value::Object(scale.clone()));
    for name in CHROMATIC {
        if let Some((anchor, _)) = inferred.by_hue.get(name) {
            let anchor_oklch = to_oklch(anchor);
            let mut hue_scale = Map::new();
            for step in STEPS {
                let color = if step == 400 {
                    anchor.hex()
                } else {
                    let index = (step / 100) as usize;
                    let profile_index = index - 1;
                    let l = neutral.scale[index].l + profile.hue_lightness[profile_index];
                    let generated = Oklch {
                        l: if step == 500 {
                            anchor_oklch.l
                                + (neutral.scale[6].l + profile.hue_lightness[5] - anchor_oklch.l)
                                    * profile.hue_mid
                        } else {
                            l
                        },
                        c: anchor_oklch.c * profile.hue_chroma[profile_index],
                        h: anchor_oklch.h,
                    };
                    let adjusted = if (600..=900).contains(&step) {
                        new_readable(
                            generated,
                            neutral.page,
                            theme.get("text").unwrap_or_default(),
                            neutral.page_contrast,
                            profile.readable_hue[(step / 100 - 6) as usize],
                        )
                    } else {
                        generated
                    };
                    let hex = oklch_to_hex(adjusted);
                    if anchor.a == 255 {
                        hex
                    } else {
                        format!("{hex}{}", byte(anchor.a))
                    }
                };
                hue_scale.insert(step.to_string(), Value::String(color));
            }
            hues.insert(name.into(), Value::Object(hue_scale));
        }
    }
    let alias = |key: &str| {
        inferred
            .by_token
            .get(key)
            .map(|name| format!("$hue.{name}"))
            .unwrap_or_else(|| "$hue.gray".into())
    };
    hues.insert("accent".into(), Value::String(alias("accent")));
    hues.insert("interactive".into(), Value::String(alias("primary")));
    hues.insert("neutral".into(), Value::String("$hue.gray".into()));
    let mut categorical = Vec::new();
    for token in CATEGORICAL_TOKENS {
        if let Some(hue) = inferred.by_token.get(token)
            && !categorical
                .iter()
                .any(|item: &Value| item.as_str() == Some(hue))
        {
            categorical.push(Value::String((*hue).into()));
        }
    }
    let categorical = if categorical.is_empty() {
        vec![Value::String("neutral".into())]
    } else {
        categorical
    };
    (hues, Value::Array(categorical))
}

struct Inferred {
    by_hue: BTreeMap<&'static str, (Rgba, f64)>,
    by_token: BTreeMap<&'static str, &'static str>,
}

fn hue_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).abs();
    d.min(360.0 - d)
}

fn ambiguous(c: &Rgba, chroma: f64) -> bool {
    c.a == 0 || chroma < MIN_CHROMA
}

fn hue_angles(light: bool) -> [f64; 7] {
    let refs = if light { LIGHT_REFS } else { DARK_REFS };
    let mut out = [0.0; 7];
    for (i, r) in refs.iter().enumerate() {
        out[i] = to_oklch(&Rgba::from_hex(r).unwrap()).h;
    }
    out
}

fn infer_hue(c: &Rgba) -> Option<(&'static str, f64)> {
    let v = to_oklch(c);
    if ambiguous(c, v.c) {
        return None;
    }
    let angles = hue_angles(v.l >= LIGHT_THRESHOLD);
    let mut best: Option<(&'static str, f64)> = None;
    for (i, name) in CHROMATIC.iter().enumerate() {
        let d = hue_distance(v.h, angles[i]);
        // stable sort semantic: first minimum wins.
        if best.map(|b| d < b.1).unwrap_or(true) {
            best = Some((name, d));
        }
    }
    best
}

fn infer_hues(t: &V1Resolved) -> anyhow::Result<Inferred> {
    let mut res = Inferred {
        by_hue: BTreeMap::new(),
        by_token: BTreeMap::new(),
    };
    for token in [
        "accent",
        "success",
        "warning",
        "primary",
        "error",
        "info",
        "secondary",
    ] {
        let color = t.get(token)?;
        let Some((name, distance)) = infer_hue(&color) else {
            continue;
        };
        let keep = matches!(res.by_hue.get(name), Some((_, d)) if *d <= distance);
        if !keep {
            res.by_hue.insert(name, (color, distance));
        }
        res.by_token.insert(token, name);
    }
    for token in ["accent", "primary"] {
        let color = t.get(token)?;
        let Some((name, distance)) = infer_hue(&color) else {
            continue;
        };
        res.by_hue.insert(name, (color, distance));
        res.by_token.insert(token, name);
    }
    Ok(res)
}

fn byte(v: u8) -> String {
    format!("{v:02x}")
}

fn hue_scale(color: &Rgba, mode: &str) -> Map<String, Value> {
    let v = to_oklch(color);
    let endpoint = if mode == "light" {
        v.l.max(0.97)
    } else {
        v.l.min(0.18)
    };
    let alpha = color.a;
    let mut out = Map::new();
    for step in STEPS {
        if step == 200 {
            out.insert(step.to_string(), Value::String(color.hex()));
            continue;
        }
        let progress = (step as f64 - 200.0) / 700.0;
        let generated = oklch_to_hex(Oklch {
            l: v.l + (endpoint - v.l) * progress,
            c: v.c * (1.0 - progress * 0.5),
            h: v.h,
        });
        let s = if alpha == 255 {
            generated
        } else {
            format!("{generated}{}", byte(alpha))
        };
        out.insert(step.to_string(), Value::String(s));
    }
    out
}

fn interpolate(first: &Rgba, second: &Rgba, amount: f64) -> String {
    let start = to_oklch(first);
    let end = to_oklch(second);
    let start_h = if start.h.is_finite() {
        start.h
    } else if end.h.is_finite() {
        end.h
    } else {
        0.0
    };
    let end_h = if end.h.is_finite() { end.h } else { start_h };
    let hue = ((((end_h - start_h) % 360.0) + 540.0) % 360.0) - 180.0;
    let generated = oklch_to_hex(Oklch {
        l: start.l + (end.l - start.l) * amount,
        c: start.c + (end.c - start.c) * amount,
        h: start_h + hue * amount,
    });
    let alpha =
        (super::color::js_round(first.a as f64 + (second.a as f64 - first.a as f64) * amount))
            .clamp(0.0, 255.0) as u8;
    if alpha == 255 {
        generated
    } else {
        format!("{generated}{}", byte(alpha))
    }
}

fn neutral_scale(t: &V1Resolved) -> anyhow::Result<Map<String, Value>> {
    // Anchors after the 1000-step reversal: 200=text 400=textMuted 600=element 700=panel 800=background.
    let element = t
        .get("backgroundElement")
        .or_else(|_| t.get("backgroundMenu"))?;
    let anchors: Vec<(u32, Rgba)> = vec![
        (200, t.get("text")?),
        (400, t.get("textMuted")?),
        (600, element),
        (700, t.get("backgroundPanel")?),
        (800, t.get("background")?),
    ];
    let mut out = Map::new();
    for step in STEPS {
        if let Some((_, c)) = anchors.iter().find(|(s, _)| *s == step) {
            out.insert(step.to_string(), Value::String(c.hex()));
            continue;
        }
        let first = anchors[0];
        let last = anchors[anchors.len() - 1];
        let (lower, upper) = if step < first.0 {
            (first, anchors[1])
        } else if step > last.0 {
            (anchors[anchors.len() - 2], last)
        } else {
            let lower = *anchors.iter().filter(|(s, _)| *s < step).last().unwrap();
            let upper = *anchors.iter().find(|(s, _)| *s > step).unwrap();
            (lower, upper)
        };
        let amount = (step as f64 - lower.0 as f64) / (upper.0 as f64 - lower.0 as f64);
        out.insert(
            step.to_string(),
            Value::String(interpolate(&lower.1, &upper.1, amount)),
        );
    }
    Ok(out)
}

/// `dialogBackground`: dialogs float over the session, so a see-through panel would let the content
/// underneath show through them. Fall back to the first visible surface color, made opaque.
pub fn dialog_background(t: &V1Resolved) -> anyhow::Result<String> {
    if t.get("backgroundPanel")?.a == 255 {
        return Ok("$background.raised.base".into());
    }
    let mut visible = None;
    for k in [
        "backgroundPanel",
        "backgroundMenu",
        "backgroundElement",
        "background",
    ] {
        let c = t.get(k)?;
        if c.a > 0 {
            visible = Some(c);
            break;
        }
    }
    Ok(match visible {
        Some(c) => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b),
        None => (if t.get("text")?.luminance() > 0.5 {
            "#000000"
        } else {
            "#ffffff"
        })
        .to_string(),
    })
}

fn migrate_mode(t: &V1Resolved, mode: &str) -> anyhow::Result<Value> {
    migrate_mode_impl(t, mode, true)
}

fn migrate_mode_unreferenced(t: &V1Resolved, mode: &str) -> anyhow::Result<Value> {
    migrate_mode_impl(t, mode, false)
}

fn migrate_mode_impl(t: &V1Resolved, mode: &str, resolve_hues: bool) -> anyhow::Result<Value> {
    let color = |k: &str| -> anyhow::Result<Value> { Ok(Value::String(t.get(k)?.hex())) };
    let selected = selected_foreground(t, t.get("primary")?)?.hex();
    let destructive = selected_foreground(t, t.get("error")?)?.hex();
    let hues = infer_hues(t)?;
    let mut categorical: Vec<&str> = Vec::new();
    for token in CATEGORICAL_TOKENS {
        if let Some(h) = hues.by_token.get(token)
            && !categorical.contains(h)
        {
            categorical.push(h);
        }
    }
    let text = "$hue.neutral.200";
    let text_muted = "$hue.neutral.400";
    let primary = "$hue.interactive.200";
    let background = "$hue.neutral.800";
    let panel = "$hue.neutral.700";
    let menu = "$hue.neutral.600";
    let raised_max = "$hue.neutral.500";

    let mut hue = Map::new();
    hue.insert("gray".into(), Value::Object(neutral_scale(t)?));
    for name in CHROMATIC {
        if let Some((c, _)) = hues.by_hue.get(name) {
            hue.insert(name.into(), Value::Object(hue_scale(c, mode)));
        }
    }
    hue.insert(
        "accent".into(),
        Value::String(
            hues.by_token
                .get("accent")
                .map(|h| format!("$hue.{h}"))
                .unwrap_or("$hue.gray".into()),
        ),
    );
    hue.insert(
        "interactive".into(),
        Value::String(
            hues.by_token
                .get("primary")
                .map(|h| format!("$hue.{h}"))
                .unwrap_or("$hue.gray".into()),
        ),
    );
    hue.insert("neutral".into(), Value::String("$hue.gray".into()));
    let categorical: Vec<Value> = if categorical.is_empty() {
        vec![Value::String("neutral".into())]
    } else {
        categorical
            .into_iter()
            .map(|s| Value::String(s.into()))
            .collect()
    };

    let def = json!({
        "hue": hue,
        "categorical": categorical,
        "text": {
            "base": text,
            "muted": text_muted,
            "action": {
                "primary": { "base": "$text.base", "$disabled": text_muted, "$focused": selected, "$selected": primary },
                "secondary": { "base": "$text.muted", "$hovered": "$text.base" },
                "destructive": { "base": destructive, "$disabled": text_muted },
            },
            "formfield": {
                "base": text, "$hovered": primary, "$focused": primary, "$pressed": primary,
                "$disabled": text_muted, "$selected": primary,
            },
            "feedback": {
                "error": { "base": color("error")? },
                "warning": { "base": color("warning")? },
                "success": { "base": color("success")? },
                "info": { "base": color("info")? },
            },
        },
        "background": {
            "base": background,
            "raised": { "base": panel, "high": menu, "max": raised_max },
            "action": {
                "primary": { "base": "transparent", "$hovered": panel, "$focused": primary, "$selected": "transparent" },
                "secondary": { "base": "transparent" },
                "destructive": { "base": color("error")? },
            },
            "formfield": { "base": "$background.base" },
            "feedback": {
                "error": { "base": "$background.base" },
                "warning": { "base": "$background.base" },
                "success": { "base": "$background.base" },
                "info": { "base": "$background.base" },
            },
        },
        "border": { "base": color("border")? },
        "scrollbar": { "base": color("borderActive")? },
        "diff": {
            "text": {
                "added": color("diffAdded")?, "removed": color("diffRemoved")?,
                "context": color("diffContext")?, "hunkHeader": color("diffHunkHeader")?,
            },
            "background": {
                "added": color("diffAddedBg")?, "removed": color("diffRemovedBg")?, "context": color("diffContextBg")?,
            },
            "highlight": { "added": color("diffHighlightAdded")?, "removed": color("diffHighlightRemoved")? },
            "lineNumber": {
                "text": color("diffLineNumber")?,
                "background": { "added": color("diffAddedLineNumberBg")?, "removed": color("diffRemovedLineNumberBg")? },
            },
        },
        "syntax": {
            "comment": color("syntaxComment")?, "keyword": color("syntaxKeyword")?, "function": color("syntaxFunction")?,
            "variable": color("syntaxVariable")?, "string": color("syntaxString")?, "number": color("syntaxNumber")?,
            "type": color("syntaxType")?, "operator": color("syntaxOperator")?, "punctuation": color("syntaxPunctuation")?,
        },
        "markdown": {
            "text": color("markdownText")?, "heading": color("markdownHeading")?, "link": color("markdownLink")?,
            "linkText": color("markdownLinkText")?, "code": color("markdownCode")?, "blockQuote": color("markdownBlockQuote")?,
            "emphasis": color("markdownEmph")?, "strong": color("markdownStrong")?,
            "horizontalRule": color("markdownHorizontalRule")?, "listItem": color("markdownListItem")?,
            "listEnumeration": color("markdownListEnumeration")?, "image": color("markdownImage")?,
            "imageText": color("markdownImageText")?, "codeBlock": color("markdownCodeBlock")?,
        },
        "@dialog": {
            "background": {
                "base": dialog_background(t)?,
                "action": { "primary": { "$hovered": "$background.raised.high" } },
            },
        },
    });
    Ok(if resolve_hues {
        reference_hues(def)
    } else {
        def
    })
}

fn reference_hues(mut theme: Value) -> Value {
    let Some(hue) = theme.get("hue").and_then(|h| h.as_object()).cloned() else {
        return theme;
    };
    fn resolve<'a>(
        name: &str,
        hue: &'a Map<String, Value>,
        chain: &mut Vec<String>,
    ) -> Option<&'a Map<String, Value>> {
        if chain.iter().any(|c| c == name) {
            return None;
        }
        let v = hue.get(name)?;
        match v {
            Value::Object(o) => Some(o),
            Value::String(s) => {
                let target = s.strip_prefix("$hue.")?;
                if target.contains('.') {
                    return None;
                }
                chain.push(name.to_string());
                resolve(target, hue, chain)
            }
            _ => None,
        }
    }
    let mut refs: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut index = |name: &str, overwrite: bool| {
        let Some(scale) = resolve(name, &hue, &mut Vec::new()) else {
            return;
        };
        for step in STEPS {
            let Some(Value::String(color)) = scale.get(&step.to_string()) else {
                continue;
            };
            let key = color.to_lowercase();
            if !overwrite && refs.contains_key(&key) {
                continue;
            }
            refs.insert(key, format!("$hue.{name}.{step}"));
        }
    };
    for name in CHROMATIC {
        index(name, false);
    }
    index("gray", false);
    index("accent", true);
    index("interactive", true);
    index("neutral", true);

    fn replace(v: &mut Value, refs: &std::collections::HashMap<String, String>) {
        match v {
            Value::String(s) => {
                if let Some(r) = refs.get(&s.to_lowercase()) {
                    *s = r.clone();
                }
            }
            Value::Object(o) => {
                for (_, item) in o.iter_mut() {
                    replace(item, refs);
                }
            }
            _ => {}
        }
    }
    if let Value::Object(o) = &mut theme {
        for (k, v) in o.iter_mut() {
            if k == "hue" || k == "categorical" {
                continue;
            }
            replace(v, &refs);
        }
    }
    theme
}

#[allow(dead_code)]
pub fn oklch_of_hex(hex: &str) -> Oklch {
    let c = Rgba::from_hex(hex).unwrap_or_default();
    rgb_to_oklch(c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0)
}
