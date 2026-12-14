//! Unit tests.

use super::*;

fn kinds(src: &str) -> Vec<(String, String)> {
    Lexer::lex(src)
        .into_iter()
        .map(|t| (t.type_name().to_string(), t.raw))
        .collect()
}

fn simplify(t: &Token) -> serde_json::Value {
    let mut v = serde_json::json!({"type": t.type_name(), "raw": t.raw});
    match &t.kind {
        Kind::List {
            ordered,
            start,
            loose,
            items,
        } => {
            v["ordered"] = (*ordered).into();
            v["start"] = start
                .map(serde_json::Value::from)
                .unwrap_or_else(|| "".into());
            v["loose"] = (*loose).into();
            v["items"] = items
                .iter()
                .map(|i| serde_json::json!({"raw": i.raw, "text": i.text, "task": i.task, "checked": i.checked, "tokens": i.tokens.iter().map(simplify).collect::<Vec<_>>()}))
                .collect();
        }
        Kind::Code { lang, text } => {
            v["lang"] = lang.clone().into();
            v["text"] = text.clone().into();
        }
        Kind::Heading { depth, text } => {
            v["depth"] = (*depth).into();
            v["text"] = text.clone().into();
        }
        Kind::Table {
            header,
            align,
            rows,
        } => {
            v["header"] = header.clone().into();
            v["rows"] = rows.clone().into();
            v["align"] = align
                .iter()
                .map(|a| {
                    a.map(serde_json::Value::from)
                        .unwrap_or(serde_json::Value::Null)
                })
                .collect();
        }
        Kind::Blockquote { text, tokens } => {
            v["text"] = text.clone().into();
            v["tokens"] = tokens.iter().map(simplify).collect();
        }
        Kind::Paragraph { text } | Kind::Text { text } | Kind::Html { text } => {
            v["text"] = text.clone().into();
        }
        _ => {}
    }
    v
}

/// Token streams captured from marked 17.0.1 / OpenTUI's `parseMarkdownIncremental`.
#[test]
fn matches_marked_tokens() {
    let fixtures: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../testdata/marked_tokens.json")).unwrap();
    for f in fixtures {
        if let Some(text) = f.get("text").and_then(|t| t.as_str()) {
            let got: Vec<serde_json::Value> = Lexer::lex(text).iter().map(simplify).collect();
            assert_eq!(
                serde_json::Value::Array(got),
                f["tokens"],
                "tokens of {text:?}"
            );
            continue;
        }
        let chunks: Vec<String> = f["chunks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_string())
            .collect();
        let mut state: Option<ParseState> = None;
        let mut content = String::new();
        for (i, chunk) in chunks.iter().enumerate() {
            content.push_str(chunk);
            let next = parse_incremental(&content, state.as_ref(), 2);
            let want = &f["steps"][i];
            let got: Vec<(String, String)> = next
                .tokens
                .iter()
                .map(|t| (t.type_name().to_string(), t.raw.clone()))
                .collect();
            let exp: Vec<(String, String)> = want["tokens"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    (
                        t["type"].as_str().unwrap().to_string(),
                        t["raw"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            assert_eq!(got, exp, "step {i} of {chunks:?}");
            assert_eq!(
                next.stable as u64,
                want["stable"].as_u64().unwrap(),
                "stable at step {i} of {chunks:?}"
            );
            state = Some(next);
        }
        let fin = parse_incremental(&content, state.as_ref(), 0);
        assert_eq!(fin.stable as u64, f["final"]["stable"].as_u64().unwrap());
    }
    let _ = kinds("");
}
