//! The Pair dialog (`dialog-pair.tsx`).

use super::qr_compact;
use crate::app::App;
use crate::ui::dialog::{Dialog, Size};
use crate::ui::text::*;

impl App {
    pub fn open_pair(&mut self) {
        let mut d = Dialog::text(
            "text",
            crate::ui::dialog::TextDialog::new(
                "Pair",
                vec![SLine::new(vec![seg(
                    "Loading server information…",
                    fg(self.theme().dialog().text.muted),
                )])],
            ),
        );
        d.size = Size::Large;
        d.centered = true;
        d.purpose = "pair".into();
        self.open_dialog(d);
        let c = self.client.clone();
        self.spawn(async move { Ok((c.info().await?, c.pair().await?)) }, |app, r| {
            let t = app.theme().dialog().clone();
            let lines = match r {
                Ok((info, pair)) => {
                    let code = pair.get("code").and_then(|c| c.as_str()).unwrap_or("").to_string();
                    let minutes = (pair.get("expires_in").and_then(|e| e.as_f64()).unwrap_or(300.0) / 60.0).round() as i64;
                    let urls: Vec<String> = info.get("urls").and_then(|u| u.as_array()).map(|a| a.iter().filter_map(|u| u.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
                    let link = |u: &str| format!("{}/auth/connect/{code}", u.trim_end_matches('/'));
                    let links: Vec<String> = urls.iter().map(|u| link(u)).collect();
                    let host_of = |u: &str| u.split("://").nth(1).unwrap_or(u).split('/').next().unwrap_or("").rsplit_once(':').map(|(h, _)| h.to_string()).unwrap_or_default();
                    let localhost = urls.first().map(|u| {
                        let h = host_of(u);
                        link(&u.replacen(&h, "localhost", 1))
                    });
                    let loopback = urls.iter().any(|u| ["localhost", "127.0.0.1", "[::1]"].contains(&host_of(u).as_str()));
                    let mut l = vec![SLine::new(vec![seg(format!("Open a link to connect. Links work once and expire in {minutes} minutes."), fg(t.text.muted))]), SLine::blank()];
                    if let Some(lh) = localhost {
                        l.push(SLine::new(vec![seg("This device", fg(t.text.muted))]));
                        l.push(SLine::new(vec![seg(lh, fg(t.text.base))]));
                        l.push(SLine::blank());
                    }
                    l.push(SLine::new(vec![seg("Links", fg(t.text.muted))]));
                    for k in &links {
                        l.push(SLine::new(vec![seg(k.clone(), fg(t.text.base))]));
                    }
                    if loopback {
                        l.push(SLine::blank());
                        l.push(SLine::new(vec![seg("Run `opencode service set hostname 0.0.0.0` to access the service remotely.", fg(t.text.muted))]));
                    }
                    if let Some(first) = links.first() {
                        l.push(SLine::blank());
                        for q in qr_compact(first) {
                            l.push(SLine::new(vec![seg(q, fg(t.text.base))]));
                        }
                    }
                    l
                }
                Err(e) => vec![
                    SLine::new(vec![Seg::new("Could not load server information", bold(fg(t.text.feedback.error.base)))]),
                    SLine::new(vec![seg(crate::api::error_message(&e), fg(t.text.muted))]),
                    SLine::new(vec![seg("Close and reopen Pair to try again.", fg(t.text.muted))]),
                ],
            };
            if let Some(td) = app.dialogs.last_mut().filter(|d| d.purpose == "pair").and_then(|d| d.text_body()) {
                td.lines = lines;
            }
            app.dirty = true;
        });
    }
}
