//! The generated `system` theme: terminal palette queries, mode detection and palette synthesis.

use super::color::{self, Rgba, tint};
use super::resolve::Mode;
use super::v1;

/// Terminal palette as reported by OSC 4/10/11 queries.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TerminalColors {
    pub palette: Vec<Option<String>>,
    #[serde(rename = "defaultForeground", skip_serializing_if = "Option::is_none")]
    pub default_foreground: Option<String>,
    #[serde(rename = "defaultBackground", skip_serializing_if = "Option::is_none")]
    pub default_background: Option<String>,
}

impl TerminalColors {
    pub fn usable(&self) -> bool {
        let bg =
            self.default_background.is_some() || self.palette.first().is_some_and(|p| p.is_some());
        let fg =
            self.default_foreground.is_some() || self.palette.get(7).is_some_and(|p| p.is_some());
        bg && fg
    }
}

/// The terminal's mode from its default background: OpenTUI's `renderer.themeMode`, light when
/// `(r*299 + g*587 + b*114) / 1000 > 128` on 0-255 channels (2.2.7 takes it before `terminalMode(palette)`).
pub fn terminal_mode(colors: &TerminalColors) -> Option<Mode> {
    let bg = Rgba::from_hex(colors.default_background.as_deref()?)?;
    let brightness = (bg.r as u32 * 299 + bg.g as u32 * 587 + bg.b as u32 * 114) as f64 / 1000.0;
    Some(if brightness > 128.0 {
        Mode::Light
    } else {
        Mode::Dark
    })
}

fn gray_scale(bg: Rgba, dark: bool) -> [Rgba; 13] {
    let mut out = [Rgba::default(); 13];
    let (r, g, b) = (bg.r as f64, bg.g as f64, bg.b as f64);
    let lum = 0.299 * r + 0.587 * g + 0.114 * b;
    for (i, slot) in out.iter_mut().enumerate().skip(1) {
        let f = i as f64 / 12.0;
        if dark && lum < 10.0 {
            let v = (f * 0.4 * 255.0).floor() as u8;
            *slot = Rgba::rgb(v, v, v);
            continue;
        }
        if !dark && lum > 245.0 {
            let v = (255.0 - f * 0.4 * 255.0).floor() as u8;
            *slot = Rgba::rgb(v, v, v);
            continue;
        }
        let next = if dark {
            lum + (255.0 - lum) * f * 0.4
        } else {
            lum * (1.0 - f * 0.4)
        };
        let ratio = next / lum;
        let c = |x: f64| (x * ratio).clamp(0.0, 255.0).floor() as u8;
        *slot = Rgba::rgb(c(r), c(g), c(b));
    }
    out
}

fn muted_text(bg: Rgba, dark: bool) -> Rgba {
    let lum = 0.299 * bg.r as f64 + 0.587 * bg.g as f64 + 0.114 * bg.b as f64;
    let v = if dark {
        if lum < 10.0 {
            180.0
        } else {
            (160.0 + lum * 0.3).floor().min(200.0)
        }
    } else if lum > 245.0 {
        75.0
    } else {
        (100.0 - (255.0 - lum) * 0.2).floor().max(60.0)
    };
    Rgba::rgb(v as u8, v as u8, v as u8)
}

/// `generateSystem(colors, mode)` producing a resolved V1 theme.
pub fn generate_system(colors: &TerminalColors, mode: Mode) -> v1::V1Resolved {
    let pal = |i: usize| -> Option<Rgba> {
        colors
            .palette
            .get(i)
            .cloned()
            .flatten()
            .and_then(|h| Rgba::from_hex(&h))
    };
    let bg = colors
        .default_background
        .as_deref()
        .and_then(Rgba::from_hex)
        .or_else(|| pal(0))
        .unwrap_or_default();
    let fg = colors
        .default_foreground
        .as_deref()
        .and_then(Rgba::from_hex)
        .or_else(|| pal(7))
        .unwrap_or_default();
    let transparent = Rgba::from_channels(bg.r, bg.g, bg.b, 0);
    let dark = mode == Mode::Dark;
    let col = |i: usize| pal(i).unwrap_or_else(|| color::ansi(i as i64));
    let grays = gray_scale(bg, dark);
    let muted = muted_text(bg, dark);
    let (red, green, yellow, blue, magenta, cyan) =
        (col(1), col(2), col(3), col(4), col(5), col(6));
    let (red_b, green_b) = (col(9), col(10));
    let a = if dark { 0.22 } else { 0.14 };
    let entries: Vec<(&str, Rgba)> = vec![
        ("primary", cyan),
        ("secondary", magenta),
        ("accent", cyan),
        ("error", red),
        ("warning", yellow),
        ("success", green),
        ("info", cyan),
        ("text", fg),
        ("textMuted", muted),
        ("selectedListItemText", bg),
        ("background", transparent),
        ("backgroundPanel", grays[2]),
        ("backgroundElement", grays[3]),
        ("backgroundMenu", grays[3]),
        ("borderSubtle", grays[6]),
        ("border", grays[7]),
        ("borderActive", grays[8]),
        ("diffAdded", green),
        ("diffRemoved", red),
        ("diffContext", grays[7]),
        ("diffHunkHeader", grays[7]),
        ("diffHighlightAdded", green_b),
        ("diffHighlightRemoved", red_b),
        ("diffAddedBg", tint(bg, green, a)),
        ("diffRemovedBg", tint(bg, red, a)),
        ("diffContextBg", grays[2]),
        ("diffLineNumber", muted),
        ("diffAddedLineNumberBg", tint(grays[2], green, a)),
        ("diffRemovedLineNumberBg", tint(grays[2], red, a)),
        ("markdownText", fg),
        ("markdownHeading", fg),
        ("markdownLink", blue),
        ("markdownLinkText", cyan),
        ("markdownCode", green),
        ("markdownBlockQuote", yellow),
        ("markdownEmph", yellow),
        ("markdownStrong", fg),
        ("markdownHorizontalRule", grays[7]),
        ("markdownListItem", blue),
        ("markdownListEnumeration", cyan),
        ("markdownImage", blue),
        ("markdownImageText", cyan),
        ("markdownCodeBlock", fg),
        ("syntaxComment", muted),
        ("syntaxKeyword", magenta),
        ("syntaxFunction", blue),
        ("syntaxVariable", fg),
        ("syntaxString", green),
        ("syntaxNumber", yellow),
        ("syntaxType", cyan),
        ("syntaxOperator", cyan),
        ("syntaxPunctuation", fg),
    ];
    v1::V1Resolved {
        colors: entries
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        has_selected_list_item_text: true,
    }
}
