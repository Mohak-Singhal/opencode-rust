//! Port of upstream `timeline/parser.ts`.
use super::types::{
    TimelineDiagram, TimelineDirection, TimelineEntry, TimelinePeriod, TimelineSection,
};
use crate::merman::core::mermaid::{
    first_meaningful_mermaid_line, meaningful_numbered_mermaid_lines, strip_mermaid_quotes,
};
use crate::merman::diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
use fancy_regex::Regex as FancyRegex;
use std::sync::LazyLock;

fn header_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^timeline(?:\s+(TD|LR))?$").expect("constant regex pattern is valid")
    });
    &R
}
fn title_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^title(?:\s+(.+))?$").expect("constant regex pattern is valid")
    });
    &R
}
fn section_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^section(?:\s+(.+))?$").expect("constant regex pattern is valid")
    });
    &R
}
fn accessibility_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^acc(?:Title|Descr)(?::|\s|$)")
            .expect("constant regex pattern is valid")
    });
    &R
}

fn err_r(line: usize, src: &str, reason: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::with_reason(MermaidDiagramKind::Timeline, line, src, reason)
}

pub fn is_mermaid_timeline_diagram(content: &str) -> bool {
    header_re()
        .is_match(
            first_meaningful_mermaid_line(content)
                .as_deref()
                .unwrap_or(""),
        )
        .unwrap_or(false)
}

pub fn parse_mermaid_timeline_diagram(
    content: &str,
) -> Result<TimelineDiagram, MermaidSyntaxError> {
    let mut sections: Vec<TimelineSection> = Vec::new();
    let mut periods: Vec<TimelinePeriod> = Vec::new();
    let mut entries: Vec<TimelineEntry> = Vec::new();
    let mut direction = TimelineDirection::Lr;
    let mut title: Option<String> = None;
    let mut current_period: Option<usize> = None; // index into periods
    let mut in_acc = false;

    for source in meaningful_numbered_mermaid_lines(content) {
        let line = strip_comment(&source.text);
        if in_acc {
            if line == "}" {
                in_acc = false;
            }
            continue;
        }
        if FancyRegex::new(r"(?i)^accDescr\s*\{$")
            .expect("constant regex pattern is valid")
            .is_match(&line)
            .unwrap_or(false)
        {
            in_acc = true;
            continue;
        }
        if line.is_empty()
            || line.starts_with('#')
            || accessibility_re().is_match(&line).unwrap_or(false)
        {
            continue;
        }
        if let Ok(Some(m)) = header_re().captures(&line) {
            direction = m
                .get(1)
                .and_then(|g| TimelineDirection::from_str_upper(g.as_str()))
                .unwrap_or(TimelineDirection::Lr);
            continue;
        }
        if let Ok(Some(m)) = title_re().captures(&line) {
            let Some(g) = m.get(1) else {
                return Err(err_r(
                    source.line_number,
                    &line,
                    "Timeline title cannot be empty",
                ));
            };
            title = Some(strip_mermaid_quotes(g.as_str()));
            continue;
        }
        if let Ok(Some(m)) = section_re().captures(&line) {
            let Some(g) = m.get(1) else {
                return Err(err_r(
                    source.line_number,
                    &line,
                    "Timeline section cannot be empty",
                ));
            };
            let section = TimelineSection {
                label: strip_mermaid_quotes(g.as_str()),
            };
            sections.push(section.clone());
            entries.push(TimelineEntry::Section(section));
            current_period = None;
            continue;
        }
        if line.starts_with(':') {
            let Some(pi) = current_period else {
                return Err(err_r(
                    source.line_number,
                    &line,
                    "Timeline continuation requires a preceding period",
                ));
            };
            let evs = parse_event_fields(
                split_event_fields(line.strip_prefix(':').unwrap_or(&line)),
                source.line_number,
                &line,
            )?;
            periods[pi].events.extend(evs);
            // Entries store a clone snapshot in upstream (same object); refresh the entry clone.
            let entry_period = periods[pi].clone();
            for e in entries.iter_mut() {
                if let TimelineEntry::Period(p) = e
                    && p.period == entry_period.period
                    && p.events.len() < entry_period.events.len()
                {
                    // Only the current (last matching) period entry is refreshed below by index.
                    let _ = p;
                }
            }
            // Refresh the matching entry (last period entry for this period).
            if let Some(pos) = entries.iter().rposition(
                |e| matches!(e, TimelineEntry::Period(p) if p.period == entry_period.period),
            ) {
                entries[pos] = TimelineEntry::Period(entry_period);
            }
            continue;
        }
        let mut fields = split_event_fields(&line);
        let period_label = strip_mermaid_quotes(fields.remove(0).trim());
        if period_label.is_empty() {
            return Err(err_r(
                source.line_number,
                &line,
                "Timeline period cannot be empty",
            ));
        }
        let events = if fields.is_empty() {
            Vec::new()
        } else {
            parse_event_fields(fields, source.line_number, &line)?
        };
        let period = TimelinePeriod {
            period: period_label,
            events,
        };
        periods.push(period.clone());
        entries.push(TimelineEntry::Period(period));
        current_period = Some(periods.len() - 1);
    }
    Ok(TimelineDiagram {
        direction,
        title,
        sections,
        periods,
        entries,
    })
}

fn parse_event_fields(
    fields: Vec<String>,
    line: usize,
    src: &str,
) -> Result<Vec<String>, MermaidSyntaxError> {
    let events: Vec<String> = fields
        .iter()
        .map(|f| strip_mermaid_quotes(f.trim()))
        .collect();
    if events.is_empty() || events.iter().any(|e| e.is_empty()) {
        return Err(err_r(line, src, "Timeline event cannot be empty"));
    }
    Ok(events)
}

fn split_event_fields(value: &str) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let mut fields: Vec<String> = Vec::new();
    let mut quote: Option<char> = None;
    let mut start = 0usize; // char index
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '"' || ch == '\'' {
            if quote == Some(ch) {
                quote = None;
            } else if quote.is_none()
                && chars[start..i].iter().collect::<String>().trim().is_empty()
            {
                quote = Some(ch);
            }
            continue;
        }
        let next = chars.get(i + 1).copied();
        if ch != ':' || quote.is_some() || next.is_some_and(|n| !n.is_whitespace()) {
            continue;
        }
        fields.push(chars[start..i].iter().collect());
        start = i + 1;
    }
    fields.push(chars[start..].iter().collect());
    fields
}

fn strip_comment(value: &str) -> String {
    match value.find("%%") {
        Some(i) => value[..i].trim().to_string(),
        None => value.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_full() {
        let d = parse_mermaid_timeline_diagram("%% product history\ntimeline LR\n  title Product &amp;<br/>Platform\n\n  section Foundation\n  2024 : Prototype : First release\n       : Public beta\n  section Growth\n  2025 : \"Scale: &#x2265; 10k\"").unwrap();
        assert_eq!(d.direction, TimelineDirection::Lr);
        assert_eq!(d.title.as_deref(), Some("Product &<br/>Platform"));
        assert_eq!(
            d.sections
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Foundation", "Growth"]
        );
        assert_eq!(d.periods.len(), 2);
        assert_eq!(
            d.periods[0].events,
            vec!["Prototype", "First release", "Public beta"]
        );
        assert_eq!(d.periods[1].events, vec!["Scale: ≥ 10k"]);
        assert_eq!(
            d.entries
                .iter()
                .map(|e| match e {
                    TimelineEntry::Section(_) => "section",
                    TimelineEntry::Period(_) => "period",
                })
                .collect::<Vec<_>>(),
            vec!["section", "period", "section", "period"]
        );
    }
    #[test]
    fn colons_and_apostrophes() {
        let d = parse_mermaid_timeline_diagram(
            "timeline\n  2024 : https://example.com : event:detail : next event",
        )
        .unwrap();
        assert_eq!(
            d.periods[0].events,
            vec!["https://example.com", "event:detail", "next event"]
        );
        let d = parse_mermaid_timeline_diagram("timeline\n  2024 : Kit's launch : Public beta")
            .unwrap();
        assert_eq!(d.periods[0].events, vec!["Kit's launch", "Public beta"]);
    }
    #[test]
    fn standalone_and_comments() {
        let d =
            parse_mermaid_timeline_diagram("timeline\n  2024\n  : First release\n  : Public beta")
                .unwrap();
        assert_eq!(d.periods[0].events, vec!["First release", "Public beta"]);
        let d = parse_mermaid_timeline_diagram("timeline\n  # product history\n  accTitle: Product timeline\n  accDescr Product release history\n  2024 : Prototype %% internal note").unwrap();
        assert_eq!(d.periods[0].events, vec!["Prototype"]);
        let d = parse_mermaid_timeline_diagram("timeline\n  accDescr {\n    Product milestones by year.\n    Includes launch and growth.\n  }\n  2024 : Ship").unwrap();
        assert_eq!(d.periods[0].events, vec!["Ship"]);
    }
    #[test]
    fn rejects() {
        let e = parse_mermaid_timeline_diagram("timeline\n  : orphan event").unwrap_err();
        assert!(e.reason.contains("requires a preceding period"));
        assert!(
            parse_mermaid_timeline_diagram("timeline\n  section")
                .unwrap_err()
                .reason
                .contains("Timeline section cannot be empty")
        );
        assert!(
            parse_mermaid_timeline_diagram("timeline\n  2024 :")
                .unwrap_err()
                .reason
                .contains("Timeline event cannot be empty")
        );
    }
    #[test]
    fn direction_semantics() {
        assert_eq!(
            parse_mermaid_timeline_diagram("timeline\n  2024 : One")
                .unwrap()
                .direction,
            TimelineDirection::Lr
        );
        assert_eq!(
            parse_mermaid_timeline_diagram("timeline TD\n  2024 : One")
                .unwrap()
                .direction,
            TimelineDirection::Td
        );
    }
}
