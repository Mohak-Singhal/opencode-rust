//! Unit tests.

use super::*;

fn opencode(mode: Mode) -> Theme {
    let doc: Value = serde_json::from_str(OPENCODE_V2).unwrap();
    resolve::resolve_document(&doc, mode).unwrap()
}

fn classic(mode: Mode) -> Theme {
    let doc: Value = serde_json::from_str(OPENCODE_CLASSIC).unwrap();
    resolve::resolve_document(&doc, mode).unwrap()
}

#[test]
fn classic_dark_values() {
    let t = classic(Mode::Dark);
    assert_eq!(t.text.base.hex(), "#eeeeee");
    assert_eq!(t.text.muted.hex(), "#808080");
    assert_eq!(t.background.base.hex(), "#0a0a0a");
    assert_eq!(t.background.raised.base.hex(), "#141414");
    assert_eq!(t.background.raised.high.hex(), "#1e1e1e");
    assert_eq!(t.background.raised.max.hex(), "#4c4c4c");
    assert_eq!(t.text.action.primary.focused.hex(), "#0a0a0a");
    assert_eq!(t.text.action.primary.selected.hex(), "#fab283");
    assert_eq!(t.background.action.primary.focused.hex(), "#fab283");
    assert_eq!(t.background.action.primary.hovered.hex(), "#141414");
    assert_eq!(t.text.feedback.warning.base.hex(), "#f5a742");
    assert_eq!(t.border.hex(), "#484848");
    assert_eq!(t.diff.bg_context.hex(), "#141414");
    assert_eq!(t.syntax.keyword.hex(), "#9d7cd8");
    assert_eq!(t.dialog().background.base.hex(), "#141414");
    assert_eq!(
        t.dialog().background.action.primary.hovered.hex(),
        "#1e1e1e"
    );
    assert_eq!(t.dialog().background.formfield.base.hex(), "#141414");
    // decrease(background.raised.base) = neutral.600
    assert_eq!(t.dec(t.background.raised.base).hex(), "#1e1e1e");
    assert_eq!(t.background.action.destructive.focused.hex(), "#e06c75");
}

#[test]
fn classic_light_values() {
    let t = classic(Mode::Light);
    assert_eq!(t.text.base.hex(), "#1a1a1a");
    assert_eq!(t.background.base.hex(), "#ffffff");
    assert_eq!(t.text.action.primary.selected.hex(), "#3b7dd8");
    assert_eq!(t.dialog().background.base.hex(), "#fafafa");
    assert_eq!(t.syntax.type_.hex(), "#b0851f");
}

#[test]
fn opencode_is_the_new_default_and_classic_restores_the_previous_palette() {
    let mut manager = ThemeManager::new(None, Mode::Dark, None);
    let new = opencode(Mode::Dark).background.base;
    assert_eq!(manager.current.background.base, new);
    let previous = classic(Mode::Dark).background.base;
    assert_ne!(new, previous);
    assert!(manager.has("opencode-classic"));
    assert!(!manager.names().iter().any(|name| name == "opencode2"));
    assert!(manager.set("opencode-classic"));
    assert_eq!(manager.current.background.base, previous);
    assert!(manager.set("opencode2"));
    assert_eq!(manager.current.background.base, new);
}

#[test]
fn every_builtin_resolves() {
    let mut m = ThemeManager::new(None, Mode::Dark, None);
    for name in m.names() {
        let doc = m.document(&name).unwrap_or_else(|e| panic!("{name}: {e}"));
        for mode in resolve::modes(&doc) {
            resolve::resolve_document(&doc, mode)
                .unwrap_or_else(|e| panic!("{name} {mode:?}: {e}"));
        }
    }
    assert_eq!(m.names().len(), 35);
}

#[test]
fn single_mode_builtins() {
    let mut m = ThemeManager::new(None, Mode::Dark, None);
    for name in [
        "aura",
        "ayu",
        "catppuccin-frappe",
        "catppuccin-macchiato",
        "nightowl",
    ] {
        assert_eq!(m.modes_of(name), vec![Mode::Dark], "{name}");
    }
    assert_eq!(m.modes_of("lucent-orng"), vec![Mode::Light, Mode::Dark]);
    assert_eq!(m.modes_of("tokyonight"), vec![Mode::Light, Mode::Dark]);
}

#[test]
fn v1_migration_references_hues() {
    let src: Value = serde_json::from_str(
        BUILTIN_V1
            .iter()
            .find(|(n, _)| *n == "tokyonight")
            .unwrap()
            .1,
    )
    .unwrap();
    let doc = v1::migrate_v1(&src).unwrap();
    // text references the neutral scale so decrease() works on it.
    assert_eq!(doc["dark"]["text"]["base"], "$hue.neutral.200");
    let t = resolve::resolve_document(&doc, Mode::Dark).unwrap();
    assert!(t.source(t.background.raised.base).is_some());
}

#[test]
fn v1_new_designs_migration_uses_new_neutral_ladder() {
    let src: Value = serde_json::from_str(
        BUILTIN_V1
            .iter()
            .find(|(n, _)| *n == "tokyonight")
            .unwrap()
            .1,
    )
    .unwrap();
    let doc = v1::migrate_v1_new_designs(&src).unwrap();
    let base = doc.get("base").expect("base palette");
    assert_eq!(base["text"]["base"], "$hue.neutral.100");
    assert_eq!(base["background"]["base"], "$hue.neutral.900");
    let resolved = resolve::resolve_document(&doc, Mode::Dark).unwrap();
    assert!(resolved.source(resolved.background.raised.base).is_some());
}

#[test]
#[cfg(feature = "upstream-fixtures")]
fn theme_manager_switches_v1_migration_with_new_designs() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/v1-migrate-new-designs-v2.4.2.json"
    ))
    .unwrap();
    let src: Value = serde_json::from_str(
        BUILTIN_V1
            .iter()
            .find(|(n, _)| *n == "tokyonight")
            .unwrap()
            .1,
    )
    .unwrap();
    let mut manager = ThemeManager::new(None, Mode::Dark, None);
    manager.set_custom(BTreeMap::from([("fixture".into(), src)]));
    assert!(manager.set("fixture"));
    assert_eq!(
        manager.document("fixture").unwrap()["base"]["text"]["base"],
        "$hue.neutral.100"
    );
    manager.set_new_designs(false);
    let legacy = manager.document("fixture").unwrap();
    assert_eq!(legacy, fixture["legacyTokyonight"]);
    assert_eq!(legacy["dark"]["text"]["base"], "$hue.neutral.200");
    manager.set_new_designs(true);
    assert_eq!(
        manager.document("fixture").unwrap()["base"]["text"]["base"],
        "$hue.neutral.100"
    );
}

#[test]
#[cfg(feature = "upstream-fixtures")]
fn v1_new_designs_matches_upstream_v242_fixtures() {
    let fixtures: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/v1-migrate-new-designs-v2.4.2.json"
    ))
    .unwrap();
    let source: Value = serde_json::from_str(
        BUILTIN_V1
            .iter()
            .find(|(name, _)| *name == "tokyonight")
            .unwrap()
            .1,
    )
    .unwrap();
    for case in fixtures["cases"].as_array().unwrap() {
        let mut input = source.clone();
        for (key, value) in case["overrides"].as_object().unwrap() {
            input["theme"][key] = value.clone();
        }
        let migrated = v1::migrate_v1_new_designs(&input).unwrap();
        assert_eq!(migrated, case["migrated"], "fixture {}", case["name"]);
    }
}

#[test]
fn circular_v1_reference() {
    let src = serde_json::json!({"theme": {"primary": "a"}, "defs": {"a": "b", "b": "a"}});
    let err = v1::migrate_v1(&src).unwrap_err().to_string();
    assert!(
        err.starts_with("Circular color reference: a -> b -> a"),
        "{err}"
    );
}

#[test]
fn system_theme() {
    let colors = TerminalColors {
        palette: vec![
            Some("#000000".into()),
            Some("#cc0000".into()),
            Some("#00cc00".into()),
            Some("#cccc00".into()),
            Some("#0000cc".into()),
            Some("#cc00cc".into()),
            Some("#00cccc".into()),
            Some("#cccccc".into()),
        ],
        default_foreground: Some("#dddddd".into()),
        default_background: Some("#101010".into()),
    };
    assert_eq!(terminal_mode(&colors), Some(Mode::Dark));
    // OpenTUI's brightness on 0-255 channels: #808080 is exactly 128, so dark; #818181 is light.
    let gray = |bg: &str| {
        terminal_mode(&TerminalColors {
            default_background: Some(bg.into()),
            ..colors.clone()
        })
    };
    assert_eq!(gray("#808080"), Some(Mode::Dark));
    assert_eq!(gray("#818181"), Some(Mode::Light));
    let mut m = ThemeManager::new(Some("system"), Mode::Dark, None);
    m.set_system_palette(Some(colors));
    assert_eq!(m.current.background.base.a, 0);
    assert_eq!(m.current.text.base.hex(), "#dddddd");
}

/// `resolve.test.ts` "draws paste chip text dark in dark mode and light in light mode".
#[test]
fn paste_chip_text_follows_the_mode() {
    let luminance = |c: Rgba| 0.299 * c.r as f64 + 0.587 * c.g as f64 + 0.114 * c.b as f64;
    let mut m = ThemeManager::new(None, Mode::Dark, None);
    for name in ["opencode", "tokyonight", "github"] {
        for mode in m.modes_of(name) {
            let doc = m.document(name).unwrap();
            let t = resolve::resolve_document(&doc, mode).unwrap();
            let style = SyntaxStyle::from_theme(&t).get("extmark.paste");
            assert_eq!(
                style.bg,
                Some(t.text.feedback.warning.base),
                "{name} {mode:?}"
            );
            assert!(style.bold);
            let (fg, bg) = (luminance(style.fg.unwrap()), luminance(style.bg.unwrap()));
            if mode == Mode::Dark {
                assert!(fg < bg, "{name} dark")
            } else {
                assert!(fg > bg, "{name} light")
            }
        }
    }
    // A transparent page keeps the selected-row text.
    let mut t = opencode(Mode::Dark);
    t.background.base.a = 0;
    assert_eq!(
        SyntaxStyle::from_theme(&t).get("extmark.paste").fg,
        Some(t.text.action.primary.focused)
    );
}

#[test]
fn syntax_fallback() {
    let t = opencode(Mode::Dark);
    let s = SyntaxStyle::from_theme(&t);
    assert_eq!(s.get("keyword.return.foo").fg, Some(t.syntax.keyword));
    assert!(s.get("keyword.return").italic);
    assert_eq!(s.get("unknown.scope"), s.default);
}
