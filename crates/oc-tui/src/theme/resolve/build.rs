//! Resolution of an expanded theme definition: hue scales, token lookup, contextual overrides and the final view.

use super::tokens::{
    Actions, BackgroundTokens, BgFeedback, DiffTokens, Feedback, FeedbackSet, MarkdownTokens,
    Raised, Stateful, SyntaxTokens, TextTokens, Theme,
};
use super::{ACTION_STATES, ACTION_VARIANTS, FEEDBACK, merge};
use crate::theme::color::Rgba;
use crate::theme::v1::STEPS;
use serde_json::{Map, Value};
use std::collections::HashMap;

struct Resolver<'a> {
    source: &'a Value,
    hues: &'a [(String, [Rgba; 9])],
    cache: HashMap<String, Rgba>,
}

impl<'a> Resolver<'a> {
    fn color(&mut self, value: &str, path: &str, stack: &mut Vec<String>) -> anyhow::Result<Rgba> {
        if value == "transparent" {
            return Ok(Rgba::TRANSPARENT);
        }
        if Rgba::is_hex(value) {
            return Ok(Rgba::from_hex(value).expect("is_hex was checked just above"));
        }
        let Some(target) = value.strip_prefix('$') else {
            anyhow::bail!("Invalid color \"{value}\" at \"{path}\"");
        };
        if let Some(hit) = self.cache.get(target) {
            return Ok(*hit);
        }
        if stack.iter().any(|s| s == target) {
            let mut c = stack.clone();
            c.push(target.to_string());
            anyhow::bail!("Circular theme reference: {}", c.join(" -> "));
        }
        // `$hue.<name>.<step>` reads the resolved hue instance.
        if let Some(rest) = target.strip_prefix("hue.") {
            if let Some((name, step)) = rest.rsplit_once('.')
                && let Ok(step) = step.parse::<u32>()
                && STEPS.contains(&step)
            {
                let pos = STEPS
                    .iter()
                    .position(|s| *s == step)
                    .expect("STEPS.contains was checked just above");
                let Some((_, scale)) = self.hues.iter().find(|(n, _)| n == name) else {
                    anyhow::bail!("Theme reference \"{value}\" was not found");
                };
                let c = scale[pos];
                self.cache.insert(target.to_string(), c);
                return Ok(c);
            }
            anyhow::bail!("Theme reference \"{value}\" was not found");
        }
        let mut cur = self.source;
        for key in target.split('.') {
            match cur.get(key) {
                Some(v) => cur = v,
                None => anyhow::bail!("Theme reference \"{value}\" was not found"),
            }
        }
        let result = match cur {
            Value::String(s) => {
                stack.push(target.to_string());
                let r = self.color(&s.clone(), target, stack);
                stack.pop();
                r?
            }
            Value::Null => anyhow::bail!("Theme reference \"{value}\" was not found"),
            _ => anyhow::bail!("Theme reference \"{value}\" at \"{path}\" is not a color"),
        };
        self.cache.insert(target.to_string(), result);
        Ok(result)
    }

    fn walk(
        &mut self,
        value: &Value,
        path: &str,
        out: &mut HashMap<String, Rgba>,
    ) -> anyhow::Result<()> {
        match value {
            Value::String(s) => {
                let c = self.color(s, path, &mut Vec::new())?;
                out.insert(path.to_string(), c);
            }
            Value::Object(o) => {
                for (k, v) in o {
                    let key = k
                        .strip_prefix('$')
                        .filter(|s| ACTION_STATES.contains(s))
                        .unwrap_or(k);
                    let p = if path.is_empty() {
                        key.to_string()
                    } else {
                        format!("{path}.{key}")
                    };
                    self.walk(v, &p, out)?;
                }
            }
            Value::Number(_) | Value::Null | Value::Bool(_) => {}
            Value::Array(_) => anyhow::bail!("Invalid theme value at \"{path}\""),
        }
        Ok(())
    }
}

pub(super) fn resolve_hues(def: &Value) -> anyhow::Result<Vec<(String, [Rgba; 9])>> {
    let Some(src) = def.get("hue").and_then(|h| h.as_object()) else {
        anyhow::bail!("Missing required semantic hues: accent, interactive, neutral");
    };
    let missing: Vec<&str> = ["accent", "interactive", "neutral"]
        .into_iter()
        .filter(|n| !src.contains_key(*n))
        .collect();
    if !missing.is_empty() {
        anyhow::bail!("Missing required semantic hues: {}", missing.join(", "));
    }
    let names: Vec<String> = src.keys().cloned().collect();
    let mut cache: HashMap<String, [Rgba; 9]> = HashMap::new();
    fn resolve(
        name: &str,
        src: &Map<String, Value>,
        cache: &mut HashMap<String, [Rgba; 9]>,
        stack: &mut Vec<String>,
    ) -> anyhow::Result<[Rgba; 9]> {
        if let Some(hit) = cache.get(name) {
            return Ok(*hit);
        }
        if stack.iter().any(|s| s == name) {
            let mut c = stack.clone();
            c.push(name.into());
            anyhow::bail!("Circular hue reference: {}", c.join(" -> "));
        }
        let value = src.get(name);
        let result = match value {
            Some(Value::String(s)) => {
                let Some(target) = s.strip_prefix("$hue.").filter(|t| !t.is_empty()) else {
                    anyhow::bail!("Hue alias \"{s}\" must reference a hue scale");
                };
                if !src.contains_key(target) {
                    anyhow::bail!("Hue alias \"{s}\" references a missing hue");
                }
                stack.push(name.into());
                let r = resolve(target, src, cache, stack)?;
                stack.pop();
                r
            }
            Some(Value::Object(o)) => {
                let mut out = [Rgba::default(); 9];
                for (i, step) in STEPS.iter().enumerate() {
                    let c = o.get(&step.to_string()).and_then(|v| v.as_str());
                    match c.and_then(|c| {
                        if Rgba::is_hex(c) {
                            Rgba::from_hex(c)
                        } else {
                            None
                        }
                    }) {
                        Some(c) => out[i] = c,
                        None => anyhow::bail!("Invalid hue color at \"hue.{name}.{step}\""),
                    }
                }
                for k in o.keys() {
                    if !k.parse::<u32>().is_ok_and(|s| STEPS.contains(&s)) {
                        anyhow::bail!("Unknown hue step at \"hue.{name}.{k}\"");
                    }
                }
                out
            }
            _ => anyhow::bail!("Hue \"{name}\" was not found"),
        };
        cache.insert(name.into(), result);
        Ok(result)
    }
    let mut out = Vec::new();
    for (idx, name) in names.iter().enumerate() {
        let mut scale = resolve(name, src, &mut cache, &mut Vec::new())?;
        for (pos, c) in scale.iter_mut().enumerate() {
            c.src = Some((idx as u16, pos as u8));
        }
        out.push((name.clone(), scale));
    }
    Ok(out)
}

pub(super) fn tokens_of(def: &Value) -> Value {
    let mut out = Map::new();
    for k in [
        "text",
        "background",
        "border",
        "scrollbar",
        "diff",
        "syntax",
        "markdown",
    ] {
        if let Some(v) = def.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    Value::Object(out)
}

fn contextual_actions(base: Option<&Value>, surface: Option<&Value>) -> Value {
    let mut out = Map::new();
    for variant in ACTION_VARIANTS {
        let bv = base.and_then(|b| b.get(variant));
        let sv = surface.and_then(|s| s.get(variant));
        let mut v = Map::new();
        for state in std::iter::once("base").chain(ACTION_STATES) {
            let key = if state == "base" {
                None
            } else {
                Some(format!("${state}"))
            };
            let pick = key
                .as_ref()
                .and_then(|k| sv.and_then(|s| s.get(k)))
                .or_else(|| sv.and_then(|s| s.get("base")))
                .or_else(|| key.as_ref().and_then(|k| bv.and_then(|b| b.get(k))))
                .or_else(|| bv.and_then(|b| b.get("base")));
            if let Some(p) = pick.filter(|p| !p.is_null()) {
                v.insert(key.unwrap_or_else(|| "base".into()), p.clone());
            }
        }
        out.insert(variant.into(), Value::Object(v));
    }
    Value::Object(out)
}

pub(super) fn contextualize(base: &Value, over: &Value) -> Value {
    let mut result = merge(base, over);
    let ta = contextual_actions(base.pointer("/text/action"), over.pointer("/text/action"));
    let ba = contextual_actions(
        base.pointer("/background/action"),
        over.pointer("/background/action"),
    );
    if let Some(t) = result.get_mut("text").and_then(|t| t.as_object_mut()) {
        t.insert("action".into(), ta);
    }
    if let Some(b) = result.get_mut("background").and_then(|t| t.as_object_mut()) {
        b.insert("action".into(), ba);
    }
    result
}

pub(super) fn build_view(
    tokens: &Value,
    hues: &[(String, [Rgba; 9])],
    categorical: &[[Rgba; 9]],
) -> anyhow::Result<Theme> {
    let mut source = tokens.clone();
    // `$hue.*` references are answered from the resolved hue table; the source's `hue` key is a marker.
    if let Some(o) = source.as_object_mut() {
        o.insert("hue".into(), Value::Object(Map::new()));
    }
    let mut r = Resolver {
        source: &source,
        hues,
        cache: HashMap::new(),
    };
    let mut flat = HashMap::new();
    let toks = tokens_of(tokens);
    r.walk(&toks, "", &mut flat)?;
    let g = |p: &str| -> anyhow::Result<Rgba> {
        flat.get(p)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Invalid theme: theme value is an invalid value ({p})"))
    };
    let stateful = |p: &str| -> anyhow::Result<Stateful> {
        let base = g(&format!("{p}.base"))?;
        let st = |s: &str| flat.get(&format!("{p}.{s}")).copied().unwrap_or(base);
        Ok(Stateful {
            base,
            disabled: st("disabled"),
            pressed: st("pressed"),
            focused: st("focused"),
            selected: st("selected"),
            hovered: st("hovered"),
        })
    };
    let fb = |k: &str| -> anyhow::Result<Feedback> {
        let base = g(&format!("text.feedback.{k}.base"))?;
        Ok(Feedback {
            base,
            muted: flat
                .get(&format!("text.feedback.{k}.muted"))
                .copied()
                .unwrap_or(base),
        })
    };
    let _ = FEEDBACK;
    Ok(Theme {
        hues: hues.to_vec(),
        categorical: categorical.to_vec(),
        text: TextTokens {
            base: g("text.base")?,
            muted: g("text.muted")?,
            faint: flat.get("text.faint").copied().unwrap_or(g("text.muted")?),
            action: Actions {
                primary: stateful("text.action.primary")?,
                secondary: stateful("text.action.secondary")?,
                destructive: stateful("text.action.destructive")?,
            },
            formfield: stateful("text.formfield")?,
            feedback: FeedbackSet {
                error: fb("error")?,
                warning: fb("warning")?,
                success: fb("success")?,
                info: fb("info")?,
            },
        },
        background: BackgroundTokens {
            base: g("background.base")?,
            raised: Raised {
                base: g("background.raised.base")?,
                high: g("background.raised.high")?,
                max: g("background.raised.max")?,
            },
            action: Actions {
                primary: stateful("background.action.primary")?,
                secondary: stateful("background.action.secondary")?,
                destructive: stateful("background.action.destructive")?,
            },
            formfield: stateful("background.formfield")?,
            feedback: BgFeedback {
                error: g("background.feedback.error.base")?,
                warning: g("background.feedback.warning.base")?,
                success: g("background.feedback.success.base")?,
                info: g("background.feedback.info.base")?,
            },
        },
        border: g("border.base")?,
        scrollbar: g("scrollbar.base")?,
        diff: DiffTokens {
            text_added: g("diff.text.added")?,
            text_removed: g("diff.text.removed")?,
            text_context: g("diff.text.context")?,
            text_hunk_header: g("diff.text.hunkHeader")?,
            bg_added: g("diff.background.added")?,
            bg_removed: g("diff.background.removed")?,
            bg_context: g("diff.background.context")?,
            highlight_added: g("diff.highlight.added")?,
            highlight_removed: g("diff.highlight.removed")?,
            line_number_text: g("diff.lineNumber.text")?,
            line_number_bg_added: g("diff.lineNumber.background.added")?,
            line_number_bg_removed: g("diff.lineNumber.background.removed")?,
        },
        syntax: SyntaxTokens {
            comment: g("syntax.comment")?,
            keyword: g("syntax.keyword")?,
            function: g("syntax.function")?,
            variable: g("syntax.variable")?,
            string: g("syntax.string")?,
            number: g("syntax.number")?,
            type_: g("syntax.type")?,
            operator: g("syntax.operator")?,
            punctuation: g("syntax.punctuation")?,
        },
        markdown: MarkdownTokens {
            text: g("markdown.text")?,
            heading: g("markdown.heading")?,
            link: g("markdown.link")?,
            link_text: g("markdown.linkText")?,
            code: g("markdown.code")?,
            block_quote: g("markdown.blockQuote")?,
            emphasis: g("markdown.emphasis")?,
            strong: g("markdown.strong")?,
            horizontal_rule: g("markdown.horizontalRule")?,
            list_item: g("markdown.listItem")?,
            list_enumeration: g("markdown.listEnumeration")?,
            image: g("markdown.image")?,
            image_text: g("markdown.imageText")?,
            code_block: g("markdown.codeBlock")?,
        },
        dialog: None,
        footer: None,
        mode: None,
    })
}
