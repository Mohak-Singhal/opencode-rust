//! Parsing a program with the interpreter's parser options and turning parse errors into diagnostics.

use crate::interp::errors::{Diagnostic, DiagnosticKind};

/// `parseProgram`: acorn with `allowImportExportEverywhere` (imports bind globals by module name; scripts keep
/// sloppy-mode semantics), and a top-level export is a located `ParseError`.
pub(crate) fn parse_program(code: &str) -> Result<crate::ast::Program, Diagnostic> {
    let program = crate::parser::parse(code).map_err(|e| parse_diagnostic(&e))?;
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
