//! Port of upstream `gantt/parser.ts`.
use super::types::{GanttDiagram, GanttEntry, GanttSection, GanttTask, GanttTaskState};
use crate::merman::core::mermaid::{
    first_meaningful_mermaid_line, meaningful_numbered_mermaid_lines, strip_mermaid_quotes,
};
use crate::merman::diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
use fancy_regex::Regex as FancyRegex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

fn header_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> =
        LazyLock::new(|| FancyRegex::new(r"(?i)^gantt$").expect("constant regex pattern is valid"));
    &R
}
fn directive_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(
            r"(?i)^(title|dateFormat|axisFormat|tickInterval|excludes|todayMarker)\s+(.+)$",
        )
        .expect("constant regex pattern is valid")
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

const TASK_STATES: [&str; 5] = ["active", "done", "crit", "milestone", "vert"];

pub fn is_mermaid_gantt_diagram(content: &str) -> bool {
    header_re()
        .is_match(first_meaningful_line(content).as_deref().unwrap_or(""))
        .unwrap_or(false)
}
fn first_meaningful_line(content: &str) -> Option<String> {
    first_meaningful_mermaid_line(content)
}

fn err(line: usize, src: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::new(MermaidDiagramKind::Gantt, line, src)
}
fn err_r(line: usize, src: &str, reason: &str) -> MermaidSyntaxError {
    MermaidSyntaxError::with_reason(MermaidDiagramKind::Gantt, line, src, reason)
}

pub fn parse_mermaid_gantt_diagram(content: &str) -> Result<GanttDiagram, MermaidSyntaxError> {
    let mut tasks: Vec<GanttTask> = Vec::new();
    let mut entries: Vec<GanttEntry> = Vec::new();
    let mut by_id: HashMap<String, GanttTask> = HashMap::new();
    let mut title: Option<String> = None;
    let mut date_format = "YYYY-MM-DD".to_string();
    let mut axis_format = "%Y-%m-%d".to_string();
    let mut section: Option<GanttSection> = None;
    let mut header_seen = false;
    let mut in_acc_descr = false;

    for source in meaningful_numbered_mermaid_lines(content) {
        let line = strip_comment(&source.text);
        if in_acc_descr {
            if line == "}" {
                in_acc_descr = false;
            }
            continue;
        }
        if FancyRegex::new(r"(?i)^accDescr\s*\{$")
            .expect("constant regex pattern is valid")
            .is_match(&line)
            .unwrap_or(false)
        {
            in_acc_descr = true;
            continue;
        }
        if accessibility_re().is_match(&line).unwrap_or(false) {
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if header_re().is_match(&line).unwrap_or(false) {
            if header_seen {
                return Err(err_r(
                    source.line_number,
                    &line,
                    "Gantt header can only appear once",
                ));
            }
            header_seen = true;
            continue;
        }
        if !header_seen {
            return Err(err_r(source.line_number, &line, "Gantt header is required"));
        }

        if let Ok(Some(m)) = section_re().captures(&line) {
            let Some(label) = m.get(1) else {
                return Err(err_r(
                    source.line_number,
                    &line,
                    "Gantt section cannot be empty",
                ));
            };
            let new_section = GanttSection {
                label: strip_mermaid_quotes(label.as_str()),
            };
            entries.push(GanttEntry::Section(new_section.clone()));
            section = Some(new_section);
            continue;
        }
        if let Ok(Some(dm)) = directive_re().captures(&line) {
            let name_raw = dm
                .get(1)
                .expect("capture group is mandatory in the pattern")
                .as_str();
            let name = name_raw.to_ascii_lowercase();
            let value = dm
                .get(2)
                .expect("capture group is mandatory in the pattern")
                .as_str()
                .trim()
                .to_string();
            match name.as_str() {
                "title" => title = Some(strip_mermaid_quotes(&value)),
                "dateformat" => date_format = value,
                "axisformat" => axis_format = value,
                _ => {
                    return Err(err_r(
                        source.line_number,
                        &line,
                        &format!("{name_raw} is not supported"),
                    ));
                }
            }
            continue;
        }
        let Some(sep) = line.find(':') else {
            return Err(err(source.line_number, &line));
        };
        if sep < 1 {
            return Err(err(source.line_number, &line));
        }
        let label = strip_mermaid_quotes(&line[..sep]);
        let mut fields: Vec<String> = line[sep + 1..]
            .split(',')
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty())
            .collect();
        let mut flags: HashSet<String> = HashSet::new();
        while !fields.is_empty() && TASK_STATES.contains(&fields[0].to_ascii_lowercase().as_str()) {
            flags.insert(fields[0].to_ascii_lowercase());
            fields.remove(0);
        }
        if fields.len() < 2 || fields.len() > 3 {
            return Err(err_r(
                source.line_number,
                &line,
                "Gantt tasks require a start and end or duration",
            ));
        }
        let id = if fields.len() == 3 {
            Some(fields.remove(0))
        } else {
            None
        };
        if let Some(id) = &id
            && by_id.contains_key(id)
        {
            return Err(err_r(
                source.line_number,
                &line,
                &format!("Duplicate task id \"{id}\""),
            ));
        }
        let start = parse_start(&fields[0], &date_format, &by_id, source.line_number, &line)?;
        let end = parse_end(&fields[1], start, &date_format, source.line_number, &line)?;
        if end < start {
            return Err(err_r(
                source.line_number,
                &line,
                "Gantt task cannot end before it starts",
            ));
        }
        let task = GanttTask {
            label,
            id: id.clone(),
            section: section.clone(),
            start,
            end,
            state: task_state(&flags),
        };
        if let Some(id) = &id {
            by_id.insert(id.clone(), task.clone());
        }
        tasks.push(task.clone());
        entries.push(GanttEntry::Task(task));
    }
    if !header_seen {
        return Err(MermaidSyntaxError::with_reason(
            MermaidDiagramKind::Gantt,
            1,
            "",
            "Gantt header is required",
        ));
    }
    Ok(GanttDiagram {
        title,
        date_format,
        axis_format,
        tasks,
        entries,
    })
}

fn parse_start(
    value: &str,
    format: &str,
    by_id: &HashMap<String, GanttTask>,
    line: usize,
    src: &str,
) -> Result<i64, MermaidSyntaxError> {
    let after_re = FancyRegex::new(r"(?i)^after\s+").expect("constant regex pattern is valid");
    if !after_re.is_match(value).unwrap_or(false) {
        return parse_date(value, format, line, src);
    }
    let deps = after_re.replace(value, "");
    let ids: Vec<&str> = deps.split_whitespace().collect();
    for id in &ids {
        if !by_id.contains_key(*id) {
            return Err(err_r(line, src, &format!("Unknown Gantt task id \"{id}\"")));
        }
    }
    Ok(ids.iter().map(|id| by_id[*id].end).max().unwrap_or(0))
}

fn parse_end(
    value: &str,
    start: i64,
    format: &str,
    line: usize,
    src: &str,
) -> Result<i64, MermaidSyntaxError> {
    let re = FancyRegex::new(r"(?i)^(\d+(?:\.\d+)?)\s*(ms|s|m|h|d|w)$")
        .expect("constant regex pattern is valid");
    if let Ok(Some(m)) = re.captures(value) {
        let n: f64 = m
            .get(1)
            .expect("capture group is mandatory in the pattern")
            .as_str()
            .parse()
            .unwrap_or(0.0);
        let unit = m
            .get(2)
            .expect("capture group is mandatory in the pattern")
            .as_str()
            .to_ascii_lowercase();
        let mult: i64 = match unit.as_str() {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => 604_800_000,
        };
        return Ok(start.saturating_add((n * mult as f64) as i64));
    }
    parse_date(value, format, line, src)
}

pub fn parse_date(
    value: &str,
    format: &str,
    line: usize,
    src: &str,
) -> Result<i64, MermaidSyntaxError> {
    let numeric: Option<f64> = value.parse().ok();
    if let Some(n) = numeric.filter(|n| n.is_finite()) {
        if format == "s" || format == "X" {
            return Ok((n * 1000.0) as i64);
        }
        if format == "x" {
            return Ok(n as i64);
        }
    }
    let re = FancyRegex::new(r"^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2})(?::(\d{2}))?)?$")
        .expect("constant regex pattern is valid");
    if let Ok(Some(m)) = re.captures(value)
        && ["YYYY-MM-DD", "YYYY-MM-DD HH:mm", "YYYY-MM-DD HH:mm:ss"].contains(&format)
    {
        let (y, mo, d) = (cap_i(&m, 1), cap_i(&m, 2), cap_i(&m, 3));
        let (h, mi, s) = (cap_i(&m, 4), cap_i(&m, 5), cap_i(&m, 6));
        return Ok(utc_ms(y, mo, d, h, mi, s));
    }
    Err(err_r(
        line,
        src,
        &format!("Unsupported date \"{value}\" for dateFormat {format}"),
    ))
}
fn cap_i(m: &fancy_regex::Captures, i: usize) -> i64 {
    m.get(i)
        .map(|x| x.as_str().parse().unwrap_or(0))
        .unwrap_or(0)
}

/// Days-from-civil (Howard Hinnant) → epoch ms, matching `Date.UTC`.
pub fn utc_ms(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 {
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    ((days * 24 + h) * 60 + mi) * 60_000 + s * 1000
}

fn task_state(flags: &HashSet<String>) -> GanttTaskState {
    if flags.contains("milestone") {
        GanttTaskState::Milestone
    } else if flags.contains("crit") {
        GanttTaskState::Critical
    } else if flags.contains("done") {
        GanttTaskState::Done
    } else if flags.contains("active") {
        GanttTaskState::Active
    } else {
        GanttTaskState::Task
    }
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
    const SECONDS: &str = "gantt\n  dateFormat s\n  axisFormat %Ss\n  section OLD (blocking)\n  provider.create (Modal sandbox) :crit, 0, 15\n  model streams first token :15, 17\n  section NEW (eager kick)\n  reserve (DB insert) :0, 1\n  model streams first token :0, 2\n  provisioning in background :active, 0, 15\n  model calls bash → spawn runs :15, 16\n  section NEW (pure chat thread)\n  reserve (DB insert) :0, 1\n  model answers, never calls bash :0, 4";
    #[test]
    fn parses_seconds() {
        let d = parse_mermaid_gantt_diagram(SECONDS).unwrap();
        assert_eq!(d.date_format, "s");
        assert_eq!(d.axis_format, "%Ss");
        assert_eq!(d.tasks.len(), 8);
        assert_eq!(d.tasks[0].label, "provider.create (Modal sandbox)");
        assert_eq!(
            (d.tasks[0].start, d.tasks[0].end, d.tasks[0].state),
            (0, 15_000, GanttTaskState::Critical)
        );
        assert_eq!(
            (d.tasks[4].start, d.tasks[4].end, d.tasks[4].state),
            (0, 15_000, GanttTaskState::Active)
        );
    }
    #[test]
    fn resolves_after_and_milestone() {
        let d = parse_mermaid_gantt_diagram("gantt\n      dateFormat YYYY-MM-DD\n      task one :done, first, 2026-08-01, 2d\n      deploy :milestone, after first, 0d").unwrap();
        assert_eq!(d.tasks[1].start, utc_ms(2026, 8, 3, 0, 0, 0));
        assert_eq!(d.tasks[1].end, d.tasks[1].start);
        assert_eq!(d.tasks[1].state, GanttTaskState::Milestone);
    }
    #[test]
    fn rejects() {
        let e = parse_mermaid_gantt_diagram("gantt\n task :not-a-date, 2d").unwrap_err();
        assert_eq!(e.line_number, 2);
        assert_eq!(
            e.reason,
            "Unsupported date \"not-a-date\" for dateFormat YYYY-MM-DD"
        );
        assert!(
            parse_mermaid_gantt_diagram("gantt\n task :after missing, 2d")
                .unwrap_err()
                .reason
                .contains("Unknown Gantt task id \"missing\"")
        );
        assert!(
            parse_mermaid_gantt_diagram("gantt\n excludes weekends")
                .unwrap_err()
                .reason
                .contains("excludes is not supported")
        );
    }
    #[test]
    fn detects_only_gantt() {
        assert!(is_mermaid_gantt_diagram("%% comment\ngantt\n task :0, 1"));
        assert!(!is_mermaid_gantt_diagram("timeline\n 2026 : ship"));
    }
}
