//! Model info, favorites and speed accessors, queue and sidebar queries, and small dialog/clipboard helpers.

use crate::api::types::{InboxItem, ModelInfo, ModelRef, ModelSpeed};
use crate::app::App;
use crate::ui::dialog::Dialog;

impl App {
    pub fn current_model_info(&self) -> Option<ModelInfo> {
        let m = self.current_model()?;
        self.model_list()
            .into_iter()
            .find(|x| x.provider_id == m.provider_id && x.id == m.id)
    }

    pub fn standard_model_id(&self, provider: &str, id: &str) -> String {
        let models = self.model_list();
        let Some(info) = models
            .iter()
            .find(|info| info.provider_id == provider && info.id == id)
        else {
            return id.into();
        };
        let Some(base) = info
            .experimental
            .as_ref()
            .and_then(|e| e.speed.as_ref())
            .map(|speed| speed.base.as_str())
        else {
            return id.into();
        };
        if models
            .iter()
            .any(|candidate| candidate.provider_id == provider && candidate.id == base)
        {
            base.into()
        } else {
            id.into()
        }
    }

    pub fn model_is_favorite(&self, provider: &str, id: &str) -> bool {
        let id = self.standard_model_id(provider, id);
        self.models.favorite.iter().any(|favorite| {
            favorite.provider_id == provider
                && self.standard_model_id(provider, &favorite.model_id) == id
        })
    }

    pub fn toggle_model_favorite(&mut self, provider: &str, id: &str) {
        let standard = self.standard_model_id(provider, id);
        let enabled = !self.model_is_favorite(provider, &standard);
        let legacy: Vec<String> = self
            .models
            .favorite
            .iter()
            .filter(|favorite| {
                favorite.provider_id == provider
                    && self.standard_model_id(provider, &favorite.model_id) == standard
            })
            .map(|favorite| favorite.model_id.clone())
            .collect();
        for favorite in legacy {
            self.models.set_favorite(provider, &favorite, false);
        }
        self.models.set_favorite(provider, &standard, enabled);
    }

    /// Speeds offered by the current model, ordered slowest-first and paired with relative input price.
    pub fn model_speeds(&self) -> Vec<(ModelSpeed, Option<f64>)> {
        let Some(current) = self.current_model_info() else {
            return Vec::new();
        };
        let base = current
            .experimental
            .as_ref()
            .and_then(|e| e.speed.as_ref())
            .map(|s| s.base.as_str())
            .unwrap_or(&current.id);
        let models = self.model_list();
        let standard = models
            .iter()
            .find(|item| item.provider_id == current.provider_id && item.id == base);
        let base_price = standard
            .and_then(|item| item.cost.first())
            .map(|cost| cost.input);
        let mut speeds: Vec<(ModelSpeed, Option<f64>)> = models
            .iter()
            .filter(|item| item.provider_id == current.provider_id)
            .filter_map(|item| {
                let speed = item.experimental.as_ref()?.speed.as_ref()?;
                (speed.base == base).then(|| {
                    let price = base_price
                        .filter(|value| *value != 0.0)
                        .and_then(|value| item.cost.first().map(|cost| cost.input / value));
                    (speed.clone(), price)
                })
            })
            .collect();
        speeds.sort_by_key(|(a, _)| a.faster);
        speeds
    }

    pub fn current_model_speed(&self) -> Option<String> {
        let info = self.current_model_info()?;
        let speed = info.experimental?.speed?;
        (!speed.base.is_empty()).then_some(speed.id)
    }

    pub fn set_model_speed(&mut self, value: Option<&str>) {
        let Some(current) = self.current_model() else {
            return;
        };
        let Some(info) = self.current_model_info() else {
            return;
        };
        let base = info
            .experimental
            .as_ref()
            .and_then(|e| e.speed.as_ref())
            .map(|s| s.base.clone())
            .unwrap_or(info.id);
        let available = self.model_list();
        let target = match value {
            Some(speed_id) => available
                .iter()
                .find(|item| {
                    item.provider_id == current.provider_id
                        && item
                            .experimental
                            .as_ref()
                            .and_then(|e| e.speed.as_ref())
                            .is_some_and(|speed| speed.base == base && speed.id == speed_id)
                })
                .map(|item| item.id.clone()),
            None => Some(base.clone()),
        };
        let Some(target) = target else { return };
        let key = format!("{}/{}", current.provider_id, base);
        self.models.set_speed(&key, value);
        self.set_model(
            ModelRef {
                provider_id: current.provider_id,
                id: target,
                variant: self.current_variant(),
            },
            false,
        );
    }

    pub fn queued_prompts(&self) -> Vec<InboxItem> {
        self.session_id()
            .and_then(|s| self.store.pending.get(s))
            .map(|p| {
                p.iter()
                    .filter(|i| i.kind == "user" && i.delivery == "queue")
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The stored sidebar width, clamped to 36..=72 leaving 64 for the session.
    pub fn sidebar_width(&self) -> u16 {
        crate::app::tabs::clamp_sidebar_width(self.sidebar_pref, self.size.0)
    }

    /// The sidebar setting: the layout toggle's stored word wins over config
    /// (`setting()` in upstream sidebar.rs).
    pub fn sidebar_setting(&self) -> String {
        if let Some(v) = self.keyed.get("layout").and_then(|l| {
            l.get("sidebar")
                .and_then(|s| s.as_str())
                .map(str::to_string)
        }) {
            return v;
        }
        self.config.session_sidebar().to_string()
    }

    /// A config change is the user's latest word over the toggle: clear the
    /// layout override and what the toggle opened (`follow_sidebar_setting`).
    pub fn follow_sidebar_setting(&mut self) {
        let current = self.config.session_sidebar().to_string();
        if self.sidebar_config_seen.as_deref() == Some(current.as_str()) {
            return;
        }
        let first = self.sidebar_config_seen.is_none();
        self.sidebar_config_seen = Some(current);
        if first {
            return;
        }
        self.keyed.update("layout", |v| {
            if let Some(obj) = v.as_object_mut() {
                obj.remove("sidebar");
            }
        });
        if let Some(sid) = self.session_id().map(|s| s.to_string()) {
            let view = self.view(&sid);
            view.sidebar_open = None;
            view.sidebar_float = false;
        }
    }

    /// Starts the floating sidebar's slide-out (upstream `Slider::toward(0)`);
    /// without animations it closes at once.
    pub fn close_sidebar_float(&mut self, sid: &str) {
        let now = std::time::Instant::now();
        let animations = self.config.animations();
        let view = self.view(sid);
        if !view.sidebar_float && view.sidebar_float_closing.is_none() {
            return;
        }
        if !animations {
            view.sidebar_float = false;
            view.sidebar_float_since = None;
            view.sidebar_float_closing = None;
            return;
        }
        let openness = match view.sidebar_float_closing {
            Some((from, start)) => slide_step(start, now, from, 0.0),
            None => slide_openness(view.sidebar_float_since, true, now),
        };
        view.sidebar_float_closing = Some((openness, now));
    }

    /// Whether the floating sidebar is still sliding in (96 ms).
    pub fn sidebar_slide_animating(&self) -> bool {
        self.config.animations()
            && self.session_id().is_some_and(|sid| {
                self.views.get(sid).is_some_and(|v| {
                    v.sidebar_float
                        && v.sidebar_float_since
                            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(96))
                })
            })
    }

    pub fn sidebar_visible(&self) -> bool {
        let Some(s) = self.session() else {
            return false;
        };
        if s.parent_id.is_some() {
            return false;
        }
        let view = self.views.get(&s.id);
        if view.is_some_and(|v| v.sidebar_float) {
            return true;
        }
        if let Some(open) = view.and_then(|v| v.sidebar_open) {
            return open;
        }
        if self.sidebar_setting() != "auto" {
            return false;
        }
        let rail = if self.vertical_tabs() {
            self.rail_width()
        } else {
            0
        };
        self.size.0.saturating_sub(rail) > self.sidebar_width() + 78
    }

    pub fn open_dialog(&mut self, d: Dialog) {
        self.dialogs.clear();
        self.dialogs.push(d);
        self.autocomplete = None;
        self.dirty = true;
    }

    pub fn copy(&mut self, text: &str, toast: &str) {
        crate::clipboard::write(text);
        self.info(toast);
    }

    /// `workspace.directory` (2.5.1): the working-directory menu — copy the
    /// path, open the folder, or move the session to another workspace.
    /// `show` does nothing while text is selected, so finishing a drag over
    /// the location does not open it.
    pub fn show_working_directory(&mut self, directory: Option<String>) {
        if self.selection_text().is_some() {
            return;
        }
        let dir = directory
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| self.location_dir());
        let moves = self.session_id().is_some();
        let mut opts = vec![
            crate::ui::dialog::Opt::new("Copy path", "location.copy").desc(dir.clone()),
            crate::ui::dialog::Opt::new("Open folder", "location.open")
                .desc("in system file manager"),
        ];
        if moves {
            opts.push(
                crate::ui::dialog::Opt::new("Workspaces", "session.move")
                    .desc("to another working directory"),
            );
        }
        let mut select = crate::ui::dialog::Select::new("Working directory", opts);
        select.render_filter = false;
        let mut d = crate::ui::dialog::Dialog::select(
            "working-directory",
            select,
            crate::ui::dialog::Size::Medium,
        );
        d.data = serde_json::json!(dir);
        self.open_dialog(d);
    }
}

/// Opens a folder in the system file manager (`links.open_path` upstream).
pub fn open_folder(path: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(cmd)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// How open a slide-in panel is (upstream frame/slide.rs): 96 ms in 4
/// steps, easing out cubic; 1 when animations are off or no slide runs.
pub(crate) fn slide_openness(
    since: Option<std::time::Instant>,
    animations: bool,
    now: std::time::Instant,
) -> f64 {
    if !animations {
        return 1.0;
    }
    let Some(since) = since else { return 1.0 };
    slide_step(since, now, 1.0, 0.0)
}

/// Stepped ease-out progress from `from` to `to` over the slide duration.
pub(crate) fn slide_step(
    start: std::time::Instant,
    now: std::time::Instant,
    from: f64,
    to: f64,
) -> f64 {
    const DURATION: f64 = 96.0;
    const STEPS: f64 = 4.0;
    let length = DURATION * (to - from).abs().min(1.0);
    if length <= 0.0 {
        return to;
    }
    let elapsed = now.saturating_duration_since(start).as_secs_f64() * 1000.0;
    if elapsed >= length {
        return to;
    }
    let step = (elapsed / length * STEPS).ceil() / STEPS;
    from + (to - from) * (1.0 - (1.0 - step).powi(3))
}
