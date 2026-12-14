//! Model and variant commands, including cycling through recent and favorite models.

use crate::api::types::{ModelRef, ModelSpeed};
use crate::app::{App, Toast};
use crate::state::cycle_variant;
use crate::ui::dialog::{Dialog, Opt, Select, Size};
use crate::util::locale::{self, titlecase};

impl App {
    pub(super) fn run_model_command(&mut self, id: &str) -> Option<bool> {
        match id {
            "model.list" => self.open_model_dialog(None),
            "agent.list" => {
                let current = self.current_agent().map(|a| a.id);
                let opts: Vec<Opt> = self
                    .agents()
                    .into_iter()
                    .map(|a| {
                        Opt::new(a.id.clone(), a.id.clone()).desc(a.description.unwrap_or_default())
                    })
                    .collect();
                let mut s = Select::new("Select agent", opts);
                s.search_in_title = true;
                s.current = current;
                self.open_dialog(Dialog::select("agent", s, Size::Medium));
            }
            "agent.cycle" | "agent.cycle.reverse" => {
                let agents = self.agents();
                if agents.is_empty() {
                    return Some(true);
                }
                let cur = self.current_agent().map(|a| a.id).unwrap_or_default();
                let i = agents.iter().position(|a| a.id == cur).unwrap_or(0) as isize;
                let d = if id == "agent.cycle" { 1 } else { -1 };
                let n = agents.len() as isize;
                let next = agents[(((i + d) % n + n) % n) as usize].id.clone();
                self.set_agent(&next);
            }
            "variant.cycle" => {
                let Some(info) = self.current_model_info() else {
                    return Some(true);
                };
                let variants: Vec<String> = info.variants.iter().map(|v| v.id.clone()).collect();
                let next = cycle_variant(self.current_variant().as_deref(), &variants);
                if let Some(mut m) = self.current_model() {
                    let base = self.standard_model_id(&m.provider_id, &m.id);
                    self.models.set_variant(
                        &format!("{}/{}", m.provider_id, base),
                        Some(next.as_deref().unwrap_or("default")),
                    );
                    m.variant = next;
                    self.set_model(m, false);
                }
            }
            "variant.list" => {
                let Some(info) = self.current_model_info().filter(|m| !m.variants.is_empty())
                else {
                    self.toast(
                        Toast::new("info", "The current model does not support any variants.")
                            .title("No variants available"),
                    );
                    return Some(true);
                };
                let mut opts = vec![Opt::new("Default", "default")];
                opts.extend(
                    info.variants
                        .iter()
                        .filter(|v| v.id != "default")
                        .map(|v| Opt::new(v.id.clone(), v.id.clone())),
                );
                let mut s = Select::new("Select variant", opts);
                s.flat = true;
                s.render_filter = !self.config.new_designs();
                s.current = Some(self.current_variant().unwrap_or_else(|| "default".into()));
                self.open_dialog(Dialog::select("variant", s, Size::Medium));
            }
            "speed.cycle" => {
                let speeds: Vec<ModelSpeed> = self
                    .model_speeds()
                    .into_iter()
                    .map(|(speed, _)| speed)
                    .collect();
                let next =
                    crate::state::cycle_model_speed(self.current_model_speed().as_deref(), &speeds);
                self.set_model_speed(next.as_deref().filter(|speed| *speed != "standard"));
            }
            "speed.list" => {
                let speeds = self.model_speeds();
                if speeds.is_empty() {
                    self.info("The current model has no speed variants");
                    return Some(true);
                }
                let option = |id: &str, price: Option<f64>| {
                    let mut option = Opt::new(titlecase(id), id);
                    if let Some(price) = price {
                        option.footer = Some(format!("{}× price", locale::number(price)));
                    }
                    option
                };
                let mut opts: Vec<Opt> = speeds
                    .iter()
                    .filter(|(speed, _)| !speed.faster)
                    .map(|(speed, price)| option(&speed.id, *price))
                    .collect();
                opts.push(Opt::new("Standard", "standard"));
                opts.extend(
                    speeds
                        .iter()
                        .filter(|(speed, _)| speed.faster)
                        .map(|(speed, price)| option(&speed.id, *price)),
                );
                let mut select = Select::new("Select speed", opts);
                select.flat = true;
                select.render_filter = !self.config.new_designs();
                select.current = Some(
                    self.current_model_speed()
                        .unwrap_or_else(|| "standard".into()),
                );
                self.open_dialog(Dialog::select("speed", select, Size::Medium));
            }
            "model.cycle_recent" | "model.cycle_recent_reverse" => {
                let list = self.model_list();
                let mut seen = std::collections::HashSet::new();
                let recent: Vec<ModelRef> = self
                    .models
                    .recent
                    .iter()
                    .filter_map(|r| {
                        let model_id = self.standard_model_id(&r.provider_id, &r.model_id);
                        (list
                            .iter()
                            .any(|m| m.provider_id == r.provider_id && m.id == model_id)
                            && seen.insert(format!("{}/{}", r.provider_id, model_id)))
                        .then(|| ModelRef {
                            provider_id: r.provider_id.clone(),
                            id: model_id,
                            variant: None,
                        })
                    })
                    .collect();
                self.cycle_models(recent, id.ends_with("reverse"));
            }
            "model.cycle_favorite" | "model.cycle_favorite_reverse" => {
                let list = self.model_list();
                let mut seen = std::collections::HashSet::new();
                let fav: Vec<ModelRef> = self
                    .models
                    .favorite
                    .iter()
                    .filter_map(|r| {
                        let model_id = self.standard_model_id(&r.provider_id, &r.model_id);
                        (list
                            .iter()
                            .any(|m| m.provider_id == r.provider_id && m.id == model_id)
                            && seen.insert(format!("{}/{}", r.provider_id, model_id)))
                        .then(|| ModelRef {
                            provider_id: r.provider_id.clone(),
                            id: model_id,
                            variant: None,
                        })
                    })
                    .collect();
                if fav.is_empty() {
                    self.info("Add a favorite model to use this shortcut");
                    return Some(true);
                }
                self.cycle_models(fav, id.ends_with("reverse"));
            }
            _ => return Some(false),
        }
        None
    }

    fn cycle_models(&mut self, list: Vec<ModelRef>, reverse: bool) {
        if list.is_empty() {
            return;
        }
        let cur = self.current_model();
        let i = cur.and_then(|c| {
            list.iter()
                .position(|m| m.provider_id == c.provider_id && m.id == c.id)
        });
        let n = list.len() as isize;
        let next = match i {
            Some(i) => (((i as isize) + if reverse { -1 } else { 1 }) % n + n) % n,
            None => 0,
        };
        let m = list[next as usize].clone();
        self.set_model(m, true);
    }
}
