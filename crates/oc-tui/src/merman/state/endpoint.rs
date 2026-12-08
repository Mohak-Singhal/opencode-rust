//! Port of upstream `state/endpoint.ts`.

pub fn state_diagram_start_marker_id(scope: Option<&str>) -> String {
    match scope {
        Some(s) => format!("{s}.__start"),
        None => "__start".to_string(),
    }
}
pub fn state_diagram_end_marker_id(scope: Option<&str>) -> String {
    match scope {
        Some(s) => format!("{s}.__end"),
        None => "__end".to_string(),
    }
}
pub fn state_diagram_marker_id(position_from: bool, scope: Option<&str>) -> String {
    if position_from {
        state_diagram_start_marker_id(scope)
    } else {
        state_diagram_end_marker_id(scope)
    }
}
pub fn normalize_state_diagram_endpoint(
    value: &str,
    position_from: bool,
    scope: Option<&str>,
) -> String {
    if value == "[*]" {
        state_diagram_marker_id(position_from, scope)
    } else {
        value.to_string()
    }
}
