use super::*;

const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#;
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aWZkAAAAASUVORK5CYII=";

fn write(path: impl AsRef<Path>, content: impl AsRef<[u8]>) {
    let path = path.as_ref();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn url(content: &str) -> String {
    format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(content)
    )
}

// project-icon.test.ts "discovers the expected icon with a <kind>"
#[test]
fn discovers_the_expected_icon() {
    for kind in ["ranked appiconset", "escaping symlink", "oversized file"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        write(root.join("public/favicon.svg"), SVG);
        if kind == "ranked appiconset" {
            write(
                root.join("Assets.xcassets/AppIcon.appiconset/000.png"),
                "other",
            );
            write(
                root.join("Assets.xcassets/AppIcon.appiconset/icon256.svg"),
                format!("{SVG} "),
            );
        }
        if kind == "escaping symlink" {
            write(tmp.path().join("outside.svg"), "outside");
            std::fs::create_dir_all(root.join("assets")).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(
                tmp.path().join("outside.svg"),
                root.join("assets/app-icon.svg"),
            )
            .unwrap();
        }
        if kind == "oversized file" {
            write(root.join("assets/app-icon.svg"), "x".repeat(64 * 1024 + 1));
        }
        let expected = if kind == "ranked appiconset" {
            url(&format!("{SVG} "))
        } else {
            url(SVG)
        };
        assert_eq!(discover(&root).unwrap().url, expected, "{kind}");
    }
}

// project-icon.test.ts "discovers <fixture> without a database"
#[test]
fn discovers_fixtures_without_a_database() {
    let fixtures: [(&str, &str, Option<&str>); 6] = [
        (
            "root Composer SVG",
            "AppIcon.icon/Assets/logo.svg",
            Some("AppIcon.icon/icon.json"),
        ),
        (
            "app Composer PNG",
            "app/AppIcon.icon/Assets/logo.png",
            Some("app/AppIcon.icon/icon.json"),
        ),
        (
            "assets Composer SVG",
            "assets/AppIcon.icon/Assets/logo.svg",
            Some("assets/AppIcon.icon/icon.json"),
        ),
        (
            "direct-child Xcode catalog",
            "OpenCode/Assets.xcassets/AppIcon.appiconset/icon128.svg",
            None,
        ),
        (
            "Windows nearest usable size",
            "resources/windows/icon-96.png",
            None,
        ),
        ("Scrawl oversized flat icon", "site/public/icon.svg", None),
    ];
    for (name, file, manifest) in fixtures {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        if file.ends_with(".png") {
            write(
                base.join(file),
                base64::engine::general_purpose::STANDARD
                    .decode(PNG)
                    .unwrap(),
            );
        } else {
            write(base.join(file), SVG);
        }
        if let Some(manifest) = manifest {
            let layer = Path::new(file)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            write(
                base.join(manifest),
                serde_json::json!({"groups": [{"layers": [{"image-name": layer}]}]}).to_string(),
            );
        }
        if name == "Windows nearest usable size" {
            write(
                base.join("resources/windows/icon-128.png"),
                "x".repeat(65537),
            );
            write(base.join("resources/windows/icon-32.png"), "other");
        }
        if name == "Scrawl oversized flat icon" {
            write(base.join("assets/app-icon.png"), "x".repeat(65537));
        }
        // `path.relative`: platform separators.
        assert_eq!(
            discover(base).map(|icon| icon.path),
            Some(file.replace('/', std::path::MAIN_SEPARATOR_STR)),
            "{name}"
        );
    }
}

// project-icon.test.ts "Composer backgrounds stay inert and malformed, oversized or escaping manifests fall through"
#[test]
fn composer_backgrounds_and_malformed_manifests() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path();
    let manifest = base.join("AppIcon.icon/icon.json");
    write(base.join("AppIcon.icon/Assets/logo.svg"), SVG);
    for fill in [
        serde_json::json!({"solid": "display-p3:0.075,0.063,0.063,1"}),
        serde_json::json!({"linear-gradient": ["gray:0.2,1", "srgb:0,0,0,1"]}),
    ] {
        write(
            &manifest,
            serde_json::json!({"fill": fill, "groups": [{"layers": [{"image-name": "logo.svg"}]}]})
                .to_string(),
        );
        let icon = discover(base).expect("Composer icon");
        let encoded = &icon.url[icon.url.find(',').unwrap() + 1..];
        let markup = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
        )
        .unwrap();
        assert!(markup.contains(&format!(
            r#"<image width="128" height="128" href="{}""#,
            url(SVG)
        )));
        assert!(markup.contains("<rect"));
        assert!(icon.url.len() <= 65536);
    }
    write(&manifest, serde_json::json!({"fill": {"solid": "display-p3:0.075,0.063,0.063,1"}, "groups": [{"layers": [{"image-name": "logo.svg"}]}]}).to_string());
    let icon = discover(base).unwrap();
    let markup = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(&icon.url[icon.url.find(',').unwrap() + 1..])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        markup,
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><rect width="128" height="128" rx="28" fill="color(display-p3 0.075 0.063 0.063 / 1)"/><image width="128" height="128" href="{}"/></svg>"#,
            url(SVG)
        )
    );
    for content in [
        "{".to_string(),
        "x".repeat(65537),
        serde_json::json!({"groups": [{"layers": [{"image-name": "missing.svg"}]}]}).to_string(),
    ] {
        write(&manifest, content);
        assert_eq!(discover(base), None);
    }
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        write(
            outside.path().join("icon.json"),
            serde_json::json!({"groups": [{"layers": [{"image-name": "logo.svg"}]}]}).to_string(),
        );
        std::fs::remove_file(&manifest).unwrap();
        std::os::unix::fs::symlink(outside.path().join("icon.json"), &manifest).unwrap();
        assert_eq!(discover(base), None);
    }
}

#[test]
fn gradient_stops_use_js_numbers() {
    let fill = Fill {
        solid: None,
        gradient: Some(vec![
            "gray:0.2,1".into(),
            "srgb:0,0,0,1".into(),
            "srgb:1,1,1,.5".into(),
        ]),
    };
    let out = backdrop("data:x", Some(&fill));
    let markup = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(&out[out.find(',').unwrap() + 1..])
            .unwrap(),
    )
    .unwrap();
    assert!(markup.contains(r#"<stop offset="0" stop-color="color(srgb 0.2 0.2 0.2 / 1)"/><stop offset="0.5" stop-color="color(srgb 0 0 0 / 1)"/><stop offset="1" stop-color="color(srgb 1 1 1 / 0.5)"/>"#));
    let invalid = Fill {
        solid: Some("srgb:2,0,0,1".into()),
        gradient: None,
    };
    assert_eq!(backdrop("data:x", Some(&invalid)), "data:x");
}
