//! V1 → V2 migration for the new designs: light overrides, profiles, readable neutral scales, and palette hues.

use super::hues::{Inferred, byte, infer_hues};
use super::{
    CATEGORICAL_TOKENS, CHROMATIC, STEPS, V1Resolved, detect_mode, dialog_background,
    migrate_mode_unreferenced, reference_hues, resolve_v1,
};
use crate::theme::color::{Oklch, Rgba, oklch_to_hex, to_oklch};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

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
            let hue = definition
                .as_object_mut()
                .and_then(|o| o.remove("hue"))
                .ok_or_else(|| anyhow::anyhow!("migrated theme definition has no hue"))?;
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
    let hue = ld
        .as_object_mut()
        .and_then(|o| o.remove("hue"))
        .ok_or_else(|| anyhow::anyhow!("migrated theme definition has no hue"))?;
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

pub(super) fn selected_foreground(t: &V1Resolved, bg: Rgba) -> anyhow::Result<Rgba> {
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
pub(super) struct NewProfile {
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
            .map(to_oklch)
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
