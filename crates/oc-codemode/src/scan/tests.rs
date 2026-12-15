use super::*;

#[test]
fn extracts_static_calls_in_first_seen_order() {
    let scanned = scan_tools(
        r#"
  const chapters = await tools["hex-meetings"].get_chapters({ meeting_id: "m1" })
  const thread = await tools.slack.read_thread({ ts: await tools.slack.latest_ts({}) })
  await tools.slack.read_thread({ ts: "again" })
  const ignored = { tools: 1 }.tools
  return { wake: true, state: chapters }
"#,
    );
    assert_eq!(
        scanned.unwrap(),
        vec![
            "hex-meetings.get_chapters",
            "slack.read_thread",
            "slack.latest_ts"
        ]
    );
}

#[test]
fn ignores_shadowed_tools() {
    let scanned = scan_tools(
        r#"
  function helper(tools) {
    return tools[dynamicKey]()
  }
  {
    const tools = { any: () => 1 }
    tools.any()
  }
  return helper({ [dynamicKey]: () => ({ wake: false }) })
"#,
    );
    assert_eq!(scanned.unwrap(), Vec::<String>::new());
}

#[test]
fn rejects_empty_syntax_dynamic_and_alias() {
    assert_eq!(
        scan_tools("   ").unwrap_err().message,
        "Code cannot be empty."
    );
    assert_eq!(
        scan_tools("const x = {").unwrap_err().kind,
        DiagnosticKind::ParseError
    );
    assert_eq!(
        scan_tools("return await tools.slack[name]({})")
            .unwrap_err()
            .message,
        format!("{DYNAMIC} (line 1, col 26)")
    );
    assert_eq!(
        scan_tools("const s = tools.slack; return await s.read_thread({})")
            .unwrap_err()
            .message,
        format!("{ALIAS} (line 1, col 11)")
    );
    assert_eq!(
        scan_tools("return Object.keys(tools)").unwrap_err().message,
        format!("{ALIAS} (line 1, col 20)")
    );
    assert_eq!(scan_tools("return tools.a?.b()").unwrap(), vec!["a.b"]);
}
