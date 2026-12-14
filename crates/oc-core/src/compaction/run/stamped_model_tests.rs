//! v2.4.6 `fix(core): stamp a hook-supplied native compaction window with the session model` (#68836),
//! `compaction.ts:343-346`: a window replays only on the model it is stamped with, and one a hook supplied was not
//! written by the compaction agent's model.

use oc_schema::types::ModelRef;

use super::stamped_model;

fn model(provider: &str, id: &str, variant: Option<&str>) -> ModelRef {
    ModelRef {
        id: id.into(),
        provider_id: provider.into(),
        variant: variant.map(String::from),
    }
}

#[test]
fn a_hook_supplied_native_window_is_stamped_with_the_session_model() {
    let compaction = model("anthropic", "haiku", None);
    let session = model("openai", "gpt-5", Some("high"));
    assert_eq!(
        stamped_model(true, compaction.clone(), session.clone()),
        session
    );
}

#[test]
fn a_summary_is_stamped_with_the_compaction_model() {
    let compaction = model("anthropic", "haiku", None);
    let session = model("openai", "gpt-5", Some("high"));
    assert_eq!(
        stamped_model(false, compaction.clone(), session),
        compaction
    );
}
