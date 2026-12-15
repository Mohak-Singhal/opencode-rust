use super::*;
use serde_json::json;

fn request(fields: Value) -> FormInfo {
    FormInfo {
        id: "frm_1".into(),
        session_id: "ses_1".into(),
        title: "Input".into(),
        metadata: None,
        fields: fields.as_array().unwrap().clone(),
    }
}

#[test]
fn builds_every_supported_answer() {
    let form = request(json!([
        {"key": "choice", "type": "string", "options": [{"value": "fast", "label": "Fast"}], "default": "fast"},
        {"key": "count", "type": "number"},
        {"key": "whole", "type": "integer", "default": 2},
        {"key": "enabled", "type": "boolean", "default": false},
        {"key": "tags", "type": "multiselect", "options": [], "custom": true},
        {"key": "external", "type": "external", "url": "https://example.com/action"}
    ]));
    let mut state = form_set_field(&create_form_body_state(&form), &form, 1);
    state = form_commit_input(&state, &form, "1.5");
    state = form_set_field(&state, &form, 4);
    state = form_set_selected(&state, 0);
    state = form_pick(&state, &form);
    state = form_commit_input(&state, &form, "custom");
    state = form_set_field(&state, &form, 5);
    state = form_acknowledge(&form_set_external_ready(&state, "external"), &form);
    let answer = json!({"choice": "fast", "count": 1.5, "whole": 2, "enabled": false, "tags": ["custom"], "external": true});
    assert_eq!(Value::Object(form_answer(&form, &state).unwrap()), answer);
    let mini = MiniForm {
        form: form.clone(),
        location: Some("/tmp".into()),
    };
    let reply = form_reply(&mini, &state).unwrap();
    assert_eq!(
        (
            reply.session_id.as_str(),
            reply.form_id.as_str(),
            reply.location.as_deref()
        ),
        ("ses_1", "frm_1", Some("/tmp"))
    );
    assert_eq!(Value::Object(reply.answer), answer);
}

#[test]
fn rejects_invalid_values_and_supports_patterns_and_conditional_fields() {
    let invalid = request(
        json!([{"key": "required", "type": "string", "required": true}, {"key": "external", "type": "external", "url": "https://example.com"}]),
    );
    assert!(
        form_validate(&invalid, &create_form_body_state(&invalid))
            .unwrap()
            .contains("Answer required")
    );
    let patterned = request(json!([{"key": "value", "type": "string", "pattern": "^a"}]));
    let mut pattern_state = create_form_body_state(&patterned);
    pattern_state.answers.insert("value".into(), json!("bad"));
    assert!(
        form_validate(&patterned, &pattern_state)
            .unwrap()
            .contains("Must match pattern")
    );

    let conditional = request(json!([
        {"key": "toggle", "type": "boolean", "default": false},
        {"key": "value", "type": "string", "required": true, "when": [{"key": "toggle", "op": "eq", "value": true}]}
    ]));
    let state = create_form_body_state(&conditional);
    assert_eq!(form_visible_count(&conditional, &state), 1);
    assert_eq!(form_validate(&conditional, &state), None);
    let mut active = state;
    active.answers.insert("toggle".into(), json!(true));
    assert_eq!(form_visible_count(&conditional, &active), 2);
    assert!(
        form_validate(&conditional, &active)
            .unwrap()
            .contains("Answer required")
    );
}
