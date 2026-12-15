use super::*;

/// tool-patch.test.ts (2.3.0): `patch` declares its Lark grammar, sent to models that take it freeform.
#[test]
fn declares_the_patch_grammar_as_freeform_input() {
    let definition =
        PatchTool::new(Arc::new(Formatter::new())).definition(&DefinitionContext::default());
    match &definition.freeform {
        Some(oc_schema::Freeform::Lark { grammar, .. }) => {
            assert!(grammar.contains("\"*** Begin Patch\""));
            assert_eq!(grammar, GRAMMAR);
            assert!(
                grammar.starts_with("start: begin_patch hunk+ end_patch\n")
                    && grammar.ends_with("%import common.LF\n")
            );
        }
        other => panic!("expected a lark grammar, got {other:?}"),
    }
    let encoded = serde_json::to_value(&definition).unwrap();
    let keys: Vec<&String> = encoded.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "type",
            "name",
            "description",
            "inputSchema",
            "freeform",
            "outputSchema"
        ]
    );
    assert_eq!(encoded["freeform"]["type"], "lark");
}

#[test]
fn trims_common_indent() {
    let diff = "Index: a\n===\n--- a\n+++ a\n@@ -1,2 +1,2 @@\n     x\n-    y\n+    z\n";
    assert_eq!(
        trim_diff(diff),
        "Index: a\n===\n--- a\n+++ a\n@@ -1,2 +1,2 @@\n x\n-y\n+z\n"
    );
    assert_eq!(trim_diff("@@\n x\n"), "@@\n x\n");
}

#[test]
fn model_selection_hook() {
    let ctx = |m: &str| DefinitionContext {
        model_id: Some(m.into()),
        ..Default::default()
    };
    assert!(use_patch(&ctx("gpt-5")));
    assert!(!use_patch(&ctx("gpt-4o")));
    assert!(!use_patch(&ctx("gpt-oss-120b")));
    assert!(!use_patch(&ctx("claude-sonnet")));
    let tool = PatchTool::new(Arc::new(Formatter::new()));
    assert!(tool.advertised(&DefinitionContext::default()));
    assert!(!tool.advertised(&ctx("claude")));
    assert!(tool.advertised(&ctx("gpt-5-codex")));
}
