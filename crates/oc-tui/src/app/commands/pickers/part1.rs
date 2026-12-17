use super::*;

/// Row indexes matching `needle` (upstream `Catalog::search`): a `/` search
/// matches by whole-ID fuzzy or provider-then-model fuzzy.
pub(super) fn search_rows(rows: &[serde_json::Value], needle: &str) -> Vec<usize> {
    match needle.split_once('/') {
        None => rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                fuzzy_hit(needle, row_str(row, "title"))
                    || fuzzy_hit(needle, row_str(row, "category"))
                    || fuzzy_hit(needle, row_str(row, "model_id"))
                    || fuzzy_hit(needle, row_str(row, "provider_id"))
            })
            .map(|(index, _)| index)
            .collect(),
        Some((provider, model)) => {
            let provider = provider.trim();
            let model = model.trim();
            let of_provider: std::collections::HashSet<usize> = if provider.is_empty() {
                (0..rows.len()).collect()
            } else {
                rows.iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        fuzzy_hit(provider, row_str(row, "provider_name"))
                            || fuzzy_hit(provider, row_str(row, "provider_id"))
                    })
                    .map(|(index, _)| index)
                    .collect()
            };
            let mut found: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| fuzzy_hit(needle, row_str(row, "model_id")))
                .map(|(index, _)| index)
                .collect();
            if model.is_empty() {
                found.extend(of_provider);
            } else {
                found.extend(rows.iter().enumerate().filter_map(|(index, row)| {
                    (of_provider.contains(&index)
                        && (fuzzy_hit(model, row_str(row, "title"))
                            || fuzzy_hit(model, row_str(row, "model_id"))))
                    .then_some(index)
                }));
            }
            found.sort_unstable();
            found.dedup();
            found
        }
    }
}
/// A multi-word search where one word names a variant of the models the
/// others find (upstream `variant_search`).
pub(super) fn variant_search(
    rows: &[serde_json::Value],
    needle: &str,
) -> Option<(Vec<usize>, String, String)> {
    let words: Vec<&str> = needle.split_whitespace().collect();
    if words.len() < 2 {
        return None;
    }
    words.iter().enumerate().find_map(|(at, word)| {
        let rest = words
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != at)
            .map(|(_, word)| *word)
            .collect::<Vec<_>>()
            .join(" ");
        let found: Vec<usize> = search_rows(rows, &rest)
            .into_iter()
            .filter(|&index| {
                rows[index]
                    .get("variants")
                    .and_then(|v| v.as_array())
                    .is_some_and(|vs| {
                        vs.iter()
                            .filter_map(|v| v.as_str())
                            .any(|id| id.eq_ignore_ascii_case(word))
                    })
            })
            .collect();
        (!found.is_empty()).then(|| (found, word.to_lowercase(), rest))
    })
}
/// One serialized option back to an `Opt` (sections and collapsed rest rows).
pub(super) fn opt_from_entry(entry: &serde_json::Value) -> Opt {
    let mut opt = Opt::new(
        entry
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
        entry
            .get("value")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
    );
    opt.description = entry
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    opt.category = entry
        .get("category")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    opt.footer = entry
        .get("footer")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    opt.disabled = entry
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    opt.details = entry
        .get("details")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    opt
}
/// Each version group shows its newest model and one muted `+N more` row
/// for the rest until Enter expands the group (upstream `collapsed`); the
/// current, favorite and recent models always show.
pub(super) fn collapse_rest(rest_base: &[serde_json::Value], expanded: &[String]) -> Vec<Opt> {
    let mut newest = std::collections::HashSet::new();
    let mut hidden = 0usize;
    let mut out: Vec<Opt> = Vec::new();
    for (at, entry) in rest_base.iter().enumerate() {
        let category = entry
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let kept = entry
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || entry
                .get("favorite")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            || entry
                .get("recent")
                .and_then(|v| v.as_u64())
                .is_some_and(|r| r != usize::MAX as u64)
            || entry
                .get("current")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            || expanded.iter().any(|c| c == &category);
        let first = match entry.get("version").and_then(|v| v.as_str()) {
            None => true,
            Some(version) => newest.insert((
                entry
                    .get("provider_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                version.to_string(),
            )),
        };
        if kept || first {
            out.push(opt_from_entry(entry));
        } else {
            hidden += 1;
        }
        let next_category = rest_base.get(at + 1).map(|next| {
            next.get("category")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        });
        if hidden > 0 && next_category.as_deref() != Some(category.as_str()) {
            let mut older = Opt::new(format!("+{hidden} more"), format!("expand:{category}"));
            if !category.is_empty() {
                older.category = Some(category.clone());
            }
            out.push(older);
            hidden = 0;
        }
    }
    out
}
/// `title` without its version numbers (upstream `unversioned`): a number
/// goes unless a letter or digit follows it, so `gpt-oss-20b` keeps its size.
pub(super) fn unversioned(title: &str) -> String {
    let chars: Vec<char> = title.to_lowercase().chars().collect();
    let mut kept = String::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            kept.push(chars[at]);
            at += 1;
            continue;
        }
        let start = at;
        while chars.get(at).is_some_and(|c| {
            c.is_ascii_digit() || (*c == '.' && chars.get(at + 1).is_some_and(char::is_ascii_digit))
        }) {
            at += 1;
        }
        if chars.get(at).is_some_and(|c| c.is_alphanumeric()) {
            kept.extend(&chars[start..at]);
        }
    }
    kept.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
pub(super) fn token_count(value: f64) -> String {
    if value >= 1_000_000.0 {
        format!("{}M", (value / 100_000.0).round() / 10.0)
    } else if value >= 1_000.0 {
        format!("{}K", (value / 1_000.0).round())
    } else {
        format!("{value:.0}")
    }
}
/// The highlighted model's facts line (upstream `facts`): context window,
/// price or Free, release month, beta/alpha tag — each only when present.
pub(super) fn model_facts(model: &ModelInfo) -> String {
    let context = (model.limit.context > 0.0)
        .then(|| format!("{} context", token_count(model.limit.context)));
    let price = if model.free() {
        Some("Free".to_string())
    } else {
        model.cost.first().map(|cost| {
            format!(
                "${}/${} per 1M tokens",
                dollars(cost.input),
                dollars(cost.output)
            )
        })
    };
    let released = model.time.released as i64;
    let month = (released > 0).then(|| {
        chrono::DateTime::from_timestamp_millis(released)
            .map(|d| d.format("%b %Y").to_string())
            .unwrap_or_default()
    });
    let tag = match model.status.as_str() {
        "beta" => Some("beta".to_string()),
        "alpha" => Some("alpha".to_string()),
        _ => None,
    };
    [context, price, month, tag]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}
impl App {
    /// Rebuilds the model dialog's unfiltered options from its stored
    /// sections/rest rows (used when a `+N more` row expands its group).
    pub(crate) fn model_rebuild_base(&mut self) {
        let Some(dialog) = self.dialogs.last_mut().filter(|d| d.purpose == "model") else {
            return;
        };
        let data = dialog.data.clone();
        let expanded: Vec<String> = data
            .get("expanded")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(sel) = dialog.sel() {
            sel.options = base_options(&data, &expanded);
            sel.selected = 0;
            sel.scroll = 0;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(
        value: &str,
        title: &str,
        provider_name: &str,
        provider_id: &str,
        variants: &[&str],
    ) -> serde_json::Value {
        json!({
            "value": value, "title": title, "provider_name": provider_name,
            "provider_id": provider_id, "model_id": value.rsplit('/').next().unwrap_or(value),
            "category": provider_name, "favorite": false, "priority": false, "recent": 9999,
            "free": false, "variants": variants,
        })
    }

    #[test]
    fn collapse_hides_older_versions_until_expanded() {
        let entry = |value: &str, version: Option<&str>| {
            json!({
                "title": value, "value": value, "description": null, "category": "OpenAI",
                "footer": null, "disabled": false, "details": ["facts"],
                "provider_id": "openai", "version": version, "favorite": false,
                "recent": serde_json::Number::from(u64::MAX), "current": false, "facts": "facts",
            })
        };
        let rest = vec![
            entry("openai/gpt-6.2", Some("gpt\nGPT Sol")),
            entry("openai/gpt-6.1", Some("gpt\nGPT Sol")),
            entry("openai/gpt-6.0", Some("gpt\nGPT Sol")),
            {
                let mut o3 = entry("openai/o3", None);
                o3["category"] = json!("Anthropic");
                o3["provider_id"] = json!("anthropic");
                o3
            },
        ];
        let collapsed = collapse_rest(&rest, &[]);
        let titles: Vec<&str> = collapsed.iter().map(|o| o.title.as_str()).collect();
        assert_eq!(titles, vec!["openai/gpt-6.2", "+2 more", "openai/o3"]);
        assert_eq!(collapsed[1].value, "expand:OpenAI");
        let expanded = collapse_rest(&rest, &["OpenAI".to_string()]);
        assert_eq!(expanded.len(), 4);
        assert_eq!(unversioned("GPT-6.2 Sol"), "gpt sol");
        assert_eq!(unversioned("gpt-oss-120b"), "gpt oss 120b");
    }

    #[test]
    fn facts_line_formats_context_price_month_tag() {
        let mut m = serde_json::from_value::<ModelInfo>(json!({
            "id": "gpt-5", "modelID": "gpt-5", "providerID": "openai", "name": "GPT-5",
            "status": "beta",
            "limit": {"context": 400000, "output": 128000},
            "cost": [{"input": 1.25, "output": 10.0}],
            "time": {"released": 1754006400000.0}
        }))
        .unwrap();
        let facts = model_facts(&m);
        assert!(facts.contains("400K context"), "{facts}");
        assert!(facts.contains("$1.25/$10 per 1M tokens"), "{facts}");
        assert!(facts.contains("Aug 2025"), "{facts}");
        assert!(facts.ends_with("beta"), "{facts}");
        m.cost = vec![];
        assert!(!model_facts(&m).contains("Free"));
    }

    #[test]
    fn tier_order_provider_prefix_first() {
        let rows = vec![
            row("openai/gpt-5", "GPT-5", "OpenAI", "openai", &[]),
            row(
                "anthropic/claude-sonnet",
                "Claude Sonnet",
                "Anthropic",
                "anthropic",
                &["high", "low"],
            ),
            row(
                "google/gemini-flash",
                "Gemini Flash",
                "Google",
                "google",
                &[],
            ),
        ];
        assert_eq!(model_tier(&rows[1], "anthropic"), 0);
        assert_eq!(model_tier(&rows[0], "gpt"), 1);
        assert_eq!(model_tier(&rows[0], "gpt5"), 2);
        assert_eq!(model_tier(&rows[2], "gpt"), 3);
        // Provider/model slash reading.
        let found = search_rows(&rows, "anthropic/claude");
        assert_eq!(found, vec![1]);
        let found = search_rows(&rows, "gpt-5");
        assert_eq!(found, vec![0]);
        // Variant search: "claude high" finds the claude row with variant high.
        let found = variant_search(&rows, "claude high").expect("variant search");
        assert_eq!(found.0, vec![1]);
        assert_eq!(found.1, "high");
    }
}
