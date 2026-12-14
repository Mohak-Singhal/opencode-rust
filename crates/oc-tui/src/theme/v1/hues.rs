//! Hue inference from V1 colors, hue scales, interpolation, and the neutral scale.

use super::{CHROMATIC, DARK_REFS, LIGHT_REFS, LIGHT_THRESHOLD, MIN_CHROMA, STEPS, V1Resolved};
use crate::theme::color::{Oklch, Rgba, oklch_to_hex, to_oklch};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(super) struct Inferred {
    pub(super) by_hue: BTreeMap<&'static str, (Rgba, f64)>,
    pub(super) by_token: BTreeMap<&'static str, &'static str>,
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
        out[i] = to_oklch(&Rgba::from_hex(r).expect("reference colors are valid hex constants")).h;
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

pub(super) fn infer_hues(t: &V1Resolved) -> anyhow::Result<Inferred> {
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

pub(super) fn byte(v: u8) -> String {
    format!("{v:02x}")
}

pub(super) fn hue_scale(color: &Rgba, mode: &str) -> Map<String, Value> {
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
    let alpha = (super::super::color::js_round(
        first.a as f64 + (second.a as f64 - first.a as f64) * amount,
    ))
    .clamp(0.0, 255.0) as u8;
    if alpha == 255 {
        generated
    } else {
        format!("{generated}{}", byte(alpha))
    }
}

pub(super) fn neutral_scale(t: &V1Resolved) -> anyhow::Result<Map<String, Value>> {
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
            let lower = *anchors
                .iter()
                .rfind(|(s, _)| *s < step)
                .expect("step lies inside the anchor range so a lower anchor exists");
            let upper = *anchors
                .iter()
                .find(|(s, _)| *s > step)
                .expect("step lies inside the anchor range so an upper anchor exists");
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
