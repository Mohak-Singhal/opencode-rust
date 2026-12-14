//! `session_info_update` forwards for attached sessions (`acp/sessions.ts`, v2.4.6):
//! - `session.renamed` sends the new title (`sessions.ts:84-90`).
//! - `rpc.opencode.goal.changed` sends the goal as `_meta["opencode/goal"]`, `null` once cleared, because ACP has
//!   no goal update (`fix(cli): report goal changes to ACP clients`, #68394, `sessions.ts:103-123`).

use serde_json::{Value, json};

pub(super) const GOAL_CHANGED: &str = "rpc.opencode.goal.changed";
const GOAL_META: &str = "opencode/goal";

/// The `session_info_update` an attached session receives for `ty`, if any.
pub(super) fn info_update(ty: &str, data: &Value) -> Option<Value> {
    match ty {
        "session.renamed" => Some(json!({
            "sessionUpdate": "session_info_update",
            "title": data.get("title").cloned().unwrap_or(Value::Null),
        })),
        GOAL_CHANGED => Some(json!({
            "sessionUpdate": "session_info_update",
            "_meta": { GOAL_META: data.get("goal").cloned().unwrap_or(Value::Null) },
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream `test/acp/session.test.ts` "pushes a session's goal changes to the client (#68372)".
    #[test]
    fn goal_changes_become_session_info_meta() {
        let goal = json!({
            "id": "goal_1", "objective": "keep the pool healthy", "status": "active",
            "rounds": 0, "maxRounds": 50, "boot": "boot_1", "updatedAt": 1
        });
        assert_eq!(
            info_update(GOAL_CHANGED, &json!({"sessionID": "ses_1", "goal": goal})),
            Some(json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/goal": goal}}))
        );
        assert_eq!(
            info_update(GOAL_CHANGED, &json!({"sessionID": "ses_1", "goal": null})),
            Some(json!({"sessionUpdate": "session_info_update", "_meta": {"opencode/goal": null}}))
        );
    }

    /// Upstream `test/acp/session.test.ts`: a rename reaches the client as `session_info_update` with the title.
    #[test]
    fn renames_become_session_info_titles() {
        assert_eq!(
            info_update(
                "session.renamed",
                &json!({"sessionID": "ses_1", "title": "Fix the build"})
            ),
            Some(json!({"sessionUpdate": "session_info_update", "title": "Fix the build"}))
        );
        assert_eq!(info_update("session.model.selected", &json!({})), None);
    }
}
