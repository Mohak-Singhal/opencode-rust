//! Parsing a program with the interpreter's parser options and turning parse errors into diagnostics.

use crate::interp::errors::{Diagnostic, DiagnosticKind};

/// `parseProgram`: acorn with `allowImportExportEverywhere` (imports bind globals by module name; scripts keep
/// sloppy-mode semantics), and a top-level export is a located `ParseError`.
///
/// Models write TypeScript out of habit (v2.6.0 `packages/codemode/src/codemode/codemode.ts`), so if plain
/// JavaScript parsing fails we erase type-only TypeScript syntax (preserving newlines for diagnostics) and retry.
pub(crate) fn parse_program(code: &str) -> Result<crate::ast::Program, Diagnostic> {
    let program = match crate::parser::parse(code) {
        Ok(p) => p,
        Err(first_err) => {
            let erased = erase_typescript(code);
            if erased != code {
                match crate::parser::parse(&erased) {
                    Ok(p) => p,
                    Err(_) => return Err(parse_diagnostic(&first_err)),
                }
            } else {
                return Err(parse_diagnostic(&first_err));
            }
        }
    };
    if let Some(exported) = program
        .body
        .iter()
        .find(|s| matches!(s, crate::ast::Stmt::Export(_)))
    {
        let loc = exported.loc();
        let location = crate::interp::errors::Location {
            line: loc.line,
            column: loc.column + 1,
        };
        return Err(Diagnostic {
            kind: DiagnosticKind::ParseError,
            message: format!(
                "SyntaxError: Exports aren't available. Return the result instead. (line {}, col {})",
                location.line, location.column
            ),
            location: Some(location),
            suggestions: None,
        });
    }
    Ok(program)
}

/// A located `ParseError` for acorn's syntax errors (`parseDiagnostic`). Nesting too deep for the parser is the
/// host-stack overflow upstream hits instead, which normalizes to the nesting-depth failure.
pub(crate) fn parse_diagnostic(error: &crate::parser::ParseError) -> Diagnostic {
    if error.depth {
        return Diagnostic::new(
            DiagnosticKind::ExecutionFailure,
            "Execution exceeded the maximum nesting depth.",
        );
    }
    let location = crate::interp::errors::Location {
        line: error.line,
        column: error.column + 1,
    };
    // Acorn appends ` (line:column)` to its messages.
    let reason = match error.message.rfind(" (") {
        Some(i)
            if error.message.ends_with(')')
                && error.message[i + 2..error.message.len() - 1]
                    .split_once(':')
                    .map(|(l, c)| {
                        !l.is_empty()
                            && !c.is_empty()
                            && l.bytes().all(|b| b.is_ascii_digit())
                            && c.bytes().all(|b| b.is_ascii_digit())
                    })
                    .unwrap_or(false) =>
        {
            &error.message[..i]
        }
        _ => error.message.as_str(),
    };
    let sentence = if reason.ends_with('.') {
        reason.to_string()
    } else {
        format!("{reason}.")
    };
    let text = format!("{sentence} Code must be plain JavaScript written as a program body.");
    Diagnostic {
        kind: DiagnosticKind::ParseError,
        message: format!(
            "SyntaxError: {text} (line {}, col {})",
            location.line, location.column
        ),
        location: Some(location),
        suggestions: None,
    }
}

pub(crate) fn erase_typescript(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    fn is_ident_start(b: u8) -> bool {
        b.is_ascii_alphabetic() || b == b'_' || b == b'$'
    }
    fn is_ident_cont(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
    }
    fn push_blank(out: &mut String, slice: &str) {
        for ch in slice.chars() {
            if ch == '\n' {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
    }
    fn skip_ws(bytes: &[u8], mut p: usize) -> usize {
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        p
    }
    fn word_at(bytes: &[u8], p: usize) -> Option<(&str, usize)> {
        if p >= bytes.len() || !is_ident_start(bytes[p]) {
            return None;
        }
        let mut e = p + 1;
        while e < bytes.len() && is_ident_cont(bytes[e]) {
            e += 1;
        }
        std::str::from_utf8(&bytes[p..e]).ok().map(|w| (w, e))
    }
    fn skip_type_expr(bytes: &[u8], mut p: usize, stop_bytes: &[u8]) -> usize {
        let mut angle = 0usize;
        let mut paren = 0usize;
        let mut bracket = 0usize;
        let mut brace = 0usize;
        while p < bytes.len() {
            let b = bytes[p];
            if b == b'\'' || b == b'"' {
                let q = b;
                p += 1;
                while p < bytes.len() {
                    if bytes[p] == b'\\' {
                        p += 2;
                        continue;
                    }
                    if bytes[p] == q {
                        p += 1;
                        break;
                    }
                    p += 1;
                }
                continue;
            }
            if angle == 0 && paren == 0 && bracket == 0 && brace == 0 {
                if stop_bytes.contains(&b) {
                    break;
                }
                if b == b'=' {
                    break;
                }
            }
            match b {
                b'<' => angle += 1,
                b'>' => angle = angle.saturating_sub(1),
                b'(' => paren += 1,
                b')' => {
                    if paren == 0 {
                        break;
                    }
                    paren -= 1;
                }
                b'[' => bracket += 1,
                b']' => {
                    if bracket == 0 {
                        break;
                    }
                    bracket -= 1;
                }
                b'{' => brace += 1,
                b'}' => {
                    if brace == 0 {
                        break;
                    }
                    brace -= 1;
                }
                _ => {}
            }
            p += 1;
        }
        p
    }

    let mut stmt_start = true;
    let mut after_var_decl = false;
    let mut paren_depth = 0usize;
    let mut last_sig: u8 = 0;

    while i < len {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            let q = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&code[start..i]);
            stmt_start = false;
            last_sig = q;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&code[start..i]);
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            out.push_str(&code[start..i]);
            continue;
        }
        if stmt_start && is_ident_start(b) {
            if let Some((word, end)) = word_at(bytes, i) {
                if word == "interface" {
                    let next = skip_ws(bytes, end);
                    if word_at(bytes, next).is_some() {
                        let mut p = next;
                        while p < len && bytes[p] != b'{' {
                            p += 1;
                        }
                        if p < len && bytes[p] == b'{' {
                            let mut depth = 1usize;
                            p += 1;
                            while p < len && depth > 0 {
                                if bytes[p] == b'{' {
                                    depth += 1;
                                } else if bytes[p] == b'}' {
                                    depth -= 1;
                                }
                                p += 1;
                            }
                            push_blank(&mut out, &code[i..p]);
                            i = p;
                            continue;
                        }
                    }
                } else if word == "type" {
                    let next = skip_ws(bytes, end);
                    if let Some((_, name_end)) = word_at(bytes, next) {
                        let mut p = skip_ws(bytes, name_end);
                        if p < len && bytes[p] == b'<' {
                            p = skip_type_expr(bytes, p, &[b'=']);
                        }
                        p = skip_ws(bytes, p);
                        if p < len && bytes[p] == b'=' {
                            p += 1;
                            let mut brace = 0usize;
                            let mut paren = 0usize;
                            let mut bracket = 0usize;
                            while p < len {
                                match bytes[p] {
                                    b'{' => brace += 1,
                                    b'}' => brace = brace.saturating_sub(1),
                                    b'(' => paren += 1,
                                    b')' => paren = paren.saturating_sub(1),
                                    b'[' => bracket += 1,
                                    b']' => bracket = bracket.saturating_sub(1),
                                    b';' if brace == 0 && paren == 0 && bracket == 0 => {
                                        p += 1;
                                        break;
                                    }
                                    b'\n' if brace == 0 && paren == 0 && bracket == 0 => {
                                        break;
                                    }
                                    _ => {}
                                }
                                p += 1;
                            }
                            push_blank(&mut out, &code[i..p]);
                            i = p;
                            continue;
                        }
                    }
                } else if word == "import" {
                    let next = skip_ws(bytes, end);
                    if let Some(("type", _)) = word_at(bytes, next) {
                        let mut p = next;
                        while p < len && bytes[p] != b';' && bytes[p] != b'\n' {
                            p += 1;
                        }
                        if p < len && bytes[p] == b';' {
                            p += 1;
                        }
                        push_blank(&mut out, &code[i..p]);
                        i = p;
                        continue;
                    }
                } else if matches!(word, "const" | "let" | "var") {
                    out.push_str(word);
                    i = end;
                    stmt_start = false;
                    after_var_decl = true;
                    last_sig = b'a';
                    continue;
                }
            }
        }

        if is_ident_start(b) && matches!(last_sig, b'a' | b')' | b']' | b'}' | b'\'' | b'"' | b'`')
        {
            if let Some((word, end)) = word_at(bytes, i) {
                if word == "as" || word == "satisfies" {
                    let next = skip_ws(bytes, end);
                    if next > end && next < len {
                        let type_end =
                            skip_type_expr(bytes, next, &[b';', b',', b')', b']', b'}', b'\n']);
                        push_blank(&mut out, &code[i..type_end]);
                        i = type_end;
                        continue;
                    }
                }
            }
        }

        if b == b':' && after_var_decl && paren_depth == 0 {
            let type_end = skip_type_expr(bytes, i + 1, &[b'=', b';', b',', b'\n']);
            push_blank(&mut out, &code[i..type_end]);
            i = type_end;
            after_var_decl = false;
            continue;
        }

        if b == b'?' && paren_depth > 0 && i + 1 < len && bytes[i + 1] == b':' {
            let type_end = skip_type_expr(bytes, i + 2, &[b',', b')', b'=']);
            push_blank(&mut out, &code[i..type_end]);
            i = type_end;
            continue;
        }
        if b == b':' && paren_depth > 0 && last_sig == b'a' {
            let type_end = skip_type_expr(bytes, i + 1, &[b',', b')', b'=']);
            push_blank(&mut out, &code[i..type_end]);
            i = type_end;
            continue;
        }

        if b == b':' && last_sig == b')' {
            let type_end = skip_type_expr(bytes, i + 1, &[b'{', b';', b'\n']);
            push_blank(&mut out, &code[i..type_end]);
            i = type_end;
            continue;
        }

        if b == b'<' && last_sig == b'a' {
            let mut p = i + 1;
            let mut depth = 1usize;
            let mut valid = true;
            while p < len && depth > 0 {
                let c = bytes[p];
                if c == b';' || c == b'\n' || c == b'{' || c == b'}' {
                    valid = false;
                    break;
                }
                if c == b'<' {
                    depth += 1;
                } else if c == b'>' {
                    depth -= 1;
                }
                p += 1;
            }
            let after = skip_ws(bytes, p);
            if valid && depth == 0 && after < len && bytes[after] == b'(' {
                push_blank(&mut out, &code[i..p]);
                i = p;
                continue;
            }
        }

        if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
        }
        if b == b';' || b == b'\n' || b == b'{' || b == b'}' {
            stmt_start = true;
            if b == b';' || b == b'=' {
                after_var_decl = false;
            }
        } else if !b.is_ascii_whitespace() {
            stmt_start = false;
            if b == b'=' {
                after_var_decl = false;
            }
        }
        if !b.is_ascii_whitespace() {
            last_sig = if is_ident_cont(b) { b'a' } else { b };
        }

        let ch = code[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

#[cfg(test)]
mod ts_erase_tests {
    use super::*;

    #[test]
    fn parses_erasable_typescript_annotations() {
        let ts = r#"
import type { Foo } from "bar";
interface Item { id: string; count: number }
type Label = string | number;
const items: Item[] = [{ id: "a", count: 1 }];
function double<T>(x: number, opt?: string): number {
  return (x as number) * 2;
}
const out: Label = double(items[0].count) satisfies number;
return out;
"#;
        let parsed = parse_program(ts);
        assert!(
            parsed.is_ok(),
            "expected TS to parse after erasure: {parsed:?}"
        );
    }

    #[test]
    fn preserves_plain_javascript_unchanged() {
        let js = "const x = true ? 1 : 2; const obj = { a: 1, b: 2 }; return x + obj.a;";
        assert!(parse_program(js).is_ok());
    }
}
