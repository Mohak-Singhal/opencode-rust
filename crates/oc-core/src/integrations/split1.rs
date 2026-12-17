use super::*;

/// Projects and locations offered by the Google Cloud credentials form (google-vertex.ts:58-100).
pub(crate) fn vertex_choices(environment: &Environment) -> (Vec<String>, Vec<String>) {
    let home = &environment.home;
    let gcloud = match environment.var("CLOUDSDK_CONFIG").filter(|v| !v.is_empty()) {
        Some(v) if v == "~" => home.clone(),
        Some(v) if v.starts_with("~/") => home.join(&v[2..]),
        Some(v) => PathBuf::from(v),
        None => home.join(".config").join("gcloud"),
    };
    let read = |p: &Path| std::fs::read_to_string(p).ok();
    let active = format!(
        "config_{}",
        read(&gcloud.join("active_config"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".into())
    );
    let mut configs: Vec<String> = std::fs::read_dir(gcloud.join("configurations"))
        .map(|d| {
            d.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|n| n.starts_with("config_"))
                .collect()
        })
        .unwrap_or_default();
    configs.sort_by(|a, b| {
        (b == &active)
            .cmp(&(a == &active))
            .then_with(|| oc_schema::collate::locale_compare(a, b))
    });
    let contents: Vec<String> = configs
        .iter()
        .filter_map(|n| read(&gcloud.join("configurations").join(n)))
        .collect();
    let adc = read(&gcloud.join("application_default_credentials.json"))
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.get("quota_project_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let configured_project = environment
        .setting_str("google-vertex", "project")
        .map(str::to_string)
        .or_else(|| {
            [
                "GOOGLE_VERTEX_PROJECT",
                "GOOGLE_CLOUD_PROJECT",
                "GCP_PROJECT",
                "GCLOUD_PROJECT",
            ]
            .iter()
            .find_map(|n| environment.var(n))
        });
    let configured_location = environment
        .setting_str("google-vertex", "location")
        .map(str::to_string)
        .or_else(|| {
            [
                "GOOGLE_VERTEX_LOCATION",
                "GOOGLE_CLOUD_LOCATION",
                "VERTEX_LOCATION",
            ]
            .iter()
            .find_map(|n| environment.var(n))
        });
    let first_match = |content: &str, key: &str| -> Vec<String> {
        content
            .lines()
            .filter_map(|line| {
                let rest = line.strip_prefix(key)?;
                let value = rest.trim_start().strip_prefix('=')?.trim_start();
                value.split_whitespace().next().map(str::to_string)
            })
            .collect()
    };
    let mut projects: Vec<String> = vec![];
    let push = |list: &mut Vec<String>, value: Option<String>| {
        if let Some(v) = value.filter(|v| !v.is_empty())
            && !list.contains(&v)
        {
            list.push(v);
        }
    };
    push(&mut projects, configured_project);
    for content in &contents {
        push(
            &mut projects,
            first_match(content, "project").into_iter().next(),
        );
    }
    push(&mut projects, adc);
    let mut locations: Vec<String> = vec![];
    push(
        &mut locations,
        Some(configured_location.unwrap_or_else(|| "global".into())),
    );
    for l in ["global", "us", "eu"] {
        push(&mut locations, Some(l.into()));
    }
    for content in &contents {
        for region in first_match(content, "region") {
            push(&mut locations, Some(region));
        }
    }
    (projects, locations)
}
