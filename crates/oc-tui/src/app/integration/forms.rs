//! Method choice and the sign-in forms (`formAnswer`).

use super::{
    After, Ctx, FieldState, FormRun, Live, PURPOSE, Step, active, js_number, js_string, open_url, s,
};
use crate::app::App;
use crate::ui::choice::ChoiceField;
use crate::ui::dialog::{Body, Dialog, Opt, PromptDialog, Select, Size};
use crate::ui::form;
use serde_json::{Map, Value, json};

impl App {
    pub(super) fn select_method(&mut self, ctx: Ctx, integration: Value, methods: Vec<Value>) {
        if methods.len() == 1 {
            self.open_method(ctx, integration, methods[0].clone());
            return;
        }
        let options = methods
            .iter()
            .map(|m| {
                if s(m, "type") == "key" {
                    Opt::new(
                        m.get("label").and_then(|l| l.as_str()).unwrap_or("API key"),
                        "key",
                    )
                } else {
                    Opt::new(s(m, "label"), s(m, "id"))
                }
            })
            .collect();
        let sel = Select::new(format!("Connect {}", s(&integration, "name")), options);
        let token = self.integration_show(
            ctx,
            Step::Methods,
            Dialog::select(PURPOSE, sel, Size::Medium),
        );
        if let Some(d) = self.top_dialog(token) {
            d.data["integration"] = integration;
            d.data["methods"] = Value::Array(methods);
        }
    }

    pub(super) fn open_method(&mut self, ctx: Ctx, integration: Value, method: Value) {
        let title = match s(&method, "type") {
            "key" => method
                .get("label")
                .and_then(|l| l.as_str())
                .map(|l| l.to_string())
                .unwrap_or_else(|| format!("Connect {}", s(&integration, "name"))),
            _ => s(&method, "label").to_string(),
        };
        let after = match s(&method, "type") {
            "key" => After::Key,
            "command" => {
                self.command_start(ctx, integration, method);
                return;
            }
            "external" => After::External,
            _ => After::OAuth,
        };
        match method.get("form").and_then(|f| f.as_array()).cloned() {
            Some(fields) => {
                let run = FormRun {
                    title,
                    fields,
                    index: 0,
                    answer: Map::new(),
                    integration,
                    method,
                    after,
                    state: FieldState::Plain,
                };
                self.iform_advance(ctx, run);
            }
            None => self.iform_done(ctx, integration, method, after, None),
        }
    }

    fn iform_done(
        &mut self,
        ctx: Ctx,
        integration: Value,
        method: Value,
        after: After,
        answer: Option<Value>,
    ) {
        match after {
            After::Key => self.key_prompt(ctx, integration, method, answer),
            After::External => self.external_start(ctx, integration, method, answer),
            After::OAuth => self.oauth_start(ctx, integration, method, answer),
        }
    }

    // ---- forms (`formAnswer`) -------------------------------------------------------------

    fn iform_advance(&mut self, ctx: Ctx, mut run: FormRun) {
        while let Some(f) = run.fields.get(run.index).cloned() {
            if !active(&f, &run.answer) {
                run.index += 1;
                continue;
            }
            if form::kind(&f) != "external"
                && f.get("hidden").and_then(|h| h.as_bool()) == Some(true)
            {
                if let Some(d) = f.get("default") {
                    run.answer.insert(form::key(&f), d.clone());
                }
                run.index += 1;
                continue;
            }
            run.state = match form::kind(&f) {
                "external" => FieldState::External(false),
                "multiselect" => FieldState::Multi(
                    f.get("default")
                        .and_then(|d| d.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                                .collect()
                        })
                        .unwrap_or_default(),
                ),
                _ => FieldState::Plain,
            };
            self.iform_show(ctx, run);
            return;
        }
        let FormRun {
            integration,
            method,
            after,
            answer,
            ..
        } = run;
        self.iform_done(ctx, integration, method, after, Some(Value::Object(answer)));
    }

    fn iform_show(&mut self, ctx: Ctx, run: FormRun) {
        let f = run.fields[run.index].clone();
        let label = form::label(&f);
        let title = if label.is_empty() {
            run.title.clone()
        } else {
            label
        };
        let d = match (&run.state, form::kind(&f)) {
            (FieldState::External(opened), _) => {
                let mut open = Opt::new(
                    if *opened {
                        "Open link again"
                    } else {
                        "Open link"
                    },
                    "open",
                );
                open.description = Some(s(&f, "url").to_string()).filter(|u| !u.is_empty());
                let mut done = Opt::new("I finished", "done");
                done.description = f
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(|d| d.to_string());
                done.disabled = !*opened;
                Dialog::select(PURPOSE, Select::new(title, vec![open, done]), Size::Medium)
            }
            (FieldState::Multi(selected), _) => {
                let invalid = form::validate(&f, Some(&json!(selected)));
                let max = f.get("maxItems").and_then(|m| m.as_f64());
                let mut options: Vec<Opt> = form::rows(&f)
                    .into_iter()
                    .map(|(v, label, desc)| {
                        let value = v.as_str().unwrap_or("").to_string();
                        let on = selected.contains(&value);
                        let mut o = Opt::new(
                            format!("[{}] {label}", if on { "x" } else { " " }),
                            format!("o:{value}"),
                        );
                        o.description = desc;
                        o.disabled = !on && max.is_some_and(|m| selected.len() as f64 >= m);
                        o
                    })
                    .collect();
                if form::custom(&f) {
                    options.push(Opt::new("Type your own answer", "custom"));
                }
                let mut cont = Opt::new("Continue", "submit");
                cont.description = invalid.clone();
                cont.disabled = invalid.is_some();
                options.push(cont);
                Dialog::select(PURPOSE, Select::new(title, options), Size::Medium)
            }
            (FieldState::MultiCustom(_), _) => Dialog::new(
                PURPOSE,
                Body::Prompt(PromptDialog::new(&title, "Type your own answer", "")),
            ),
            (FieldState::Plain, "boolean") | (FieldState::Plain, "string")
                if form::kind(&f) == "boolean" || form::options(&f).is_some() =>
            {
                if form::kind(&f) == "string"
                    && f.get("custom").and_then(|c| c.as_bool()) == Some(true)
                {
                    Dialog::new(PURPOSE, Body::Choice(Box::new(ChoiceField::new(f.clone()))))
                } else {
                    let rows: Vec<(Value, String, Option<String>)> = if form::kind(&f) == "boolean"
                    {
                        if f.get("default") == Some(&Value::Bool(false)) {
                            vec![
                                (json!(false), "No".into(), None),
                                (json!(true), "Yes".into(), None),
                            ]
                        } else {
                            vec![
                                (json!(true), "Yes".into(), None),
                                (json!(false), "No".into(), None),
                            ]
                        }
                    } else {
                        form::rows(&f)
                    };
                    let mut options: Vec<Opt> = rows
                        .into_iter()
                        .map(|(v, label, desc)| {
                            let mut o = Opt::new(label, format!("j:{v}"));
                            o.description = desc;
                            o
                        })
                        .collect();
                    if f.get("required").and_then(|r| r.as_bool()) != Some(true) {
                        options.push(Opt::new("Skip", "skip"));
                    }
                    let mut sel = Select::new(title, options);
                    if form::kind(&f) == "string" {
                        sel.current = f.get("default").map(|d| format!("j:{d}"));
                    }
                    Dialog::select(PURPOSE, sel, Size::Medium)
                }
            }
            _ => {
                let placeholder = if form::kind(&f) == "string" {
                    s(&f, "placeholder").to_string()
                } else {
                    String::new()
                };
                let initial = f.get("default").map(js_string).unwrap_or_default();
                let mut p = PromptDialog::new(&title, &placeholder, &initial);
                // Without a description or an error there is no description box, so no row (2.4.1, #64944).
                p.description = self.text_field_description(&f, None);
                Dialog::new(PURPOSE, Body::Prompt(p))
            }
        };
        self.integration_show(ctx, Step::Form(Box::new(run)), d);
    }

    fn text_field_description(
        &self,
        f: &Value,
        error: Option<&str>,
    ) -> Vec<(String, crate::theme::Rgba)> {
        let t = self.theme().dialog();
        let mut out = Vec::new();
        if let Some(d) = f.get("description").and_then(|d| d.as_str()) {
            out.push((d.to_string(), t.text.muted));
        }
        if let Some(e) = error {
            if !out.is_empty() {
                out.push((String::new(), t.text.muted));
            }
            out.push((e.to_string(), t.text.feedback.error.base));
        }
        self.prewrap(out)
    }

    /// A field answered (`None`: skipped); go to the next one.
    fn iform_answer(&mut self, ctx: Ctx, mut run: FormRun, value: Option<Value>) {
        if let Some(v) = value {
            run.answer.insert(form::key(&run.fields[run.index]), v);
        }
        run.index += 1;
        run.state = FieldState::Plain;
        self.iform_advance(ctx, run);
    }

    pub(super) fn iform_select(&mut self, token: u64, value: &str) {
        let Some(Live {
            ctx,
            step: Step::Form(run),
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let mut run = *run;
        let f = run.fields[run.index].clone();
        match run.state.clone() {
            FieldState::External(opened) => {
                if value == "done" {
                    self.iform_answer(ctx, run, Some(Value::Bool(true)));
                    return;
                }
                // `Opening link…` while the browser starts, then the choice again.
                let ok = open_url(s(&f, "url")).is_ok();
                run.state = FieldState::External(opened || ok);
                self.iform_show(ctx, run);
            }
            FieldState::Multi(mut selected) => match value {
                "submit" => self.iform_answer(ctx, run, Some(json!(selected))),
                "custom" => {
                    run.state = FieldState::MultiCustom(selected);
                    self.iform_show(ctx, run);
                }
                other => {
                    let item = other.strip_prefix("o:").unwrap_or(other).to_string();
                    match selected.iter().position(|x| *x == item) {
                        Some(i) => {
                            selected.remove(i);
                        }
                        None => selected.push(item),
                    }
                    run.state = FieldState::Multi(selected);
                    self.iform_show(ctx, run);
                }
            },
            _ => {
                let answer = if value == "skip" {
                    None
                } else {
                    value
                        .strip_prefix("j:")
                        .and_then(|j| serde_json::from_str(j).ok())
                };
                self.iform_answer(ctx, run, answer);
            }
        }
    }

    pub(super) fn iform_submit(&mut self, token: u64, text: &str) {
        let Some(Live {
            ctx,
            step: Step::Form(run),
            ..
        }) = self.live(token).cloned()
        else {
            return;
        };
        let mut run = *run;
        let f = run.fields[run.index].clone();
        match run.state.clone() {
            FieldState::MultiCustom(mut selected) => {
                if text.is_empty() {
                    return;
                }
                if !selected.iter().any(|x| x == text) {
                    selected.push(text.to_string());
                }
                run.state = FieldState::Multi(selected);
                self.iform_show(ctx, run);
            }
            _ if matches!(self.dialogs.last().map(|d| &d.body), Some(Body::Choice(_))) => {
                let value: Option<Value> = serde_json::from_str(text).unwrap_or(None);
                self.iform_answer(ctx, run, value);
            }
            _ => {
                let input = text.trim();
                let required = f.get("required").and_then(|r| r.as_bool()) == Some(true);
                let value = if input.is_empty() && !required {
                    None
                } else if form::kind(&f) == "string" {
                    Some(Value::String(input.to_string()))
                } else {
                    Some(
                        js_number(input)
                            .and_then(serde_json::Number::from_f64)
                            .map(Value::Number)
                            .unwrap_or(Value::Null),
                    )
                };
                if let Some(invalid) = form::validate(&f, value.as_ref()) {
                    let desc = self.text_field_description(&f, Some(&invalid));
                    if let Some(Body::Prompt(p)) = self.top_dialog(token).map(|d| &mut d.body) {
                        p.description = desc;
                    }
                    return;
                }
                self.iform_answer(ctx, run, value);
            }
        }
    }
}
