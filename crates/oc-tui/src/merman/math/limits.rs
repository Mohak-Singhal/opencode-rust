//! Port of upstream `packages/latex/src/limits.ts`.
use super::types::LatexParseError;

pub const DEFAULT_MAX_SOURCE_LENGTH: usize = 100_000;
pub const DEFAULT_MAX_NESTING_DEPTH: usize = 256;

#[derive(Debug)]
pub struct RangeError(pub String);
impl std::fmt::Display for RangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for RangeError {}

pub fn resolve_positive_integer(
    value: Option<i64>,
    fallback: usize,
    name: &str,
) -> Result<usize, RangeError> {
    let Some(v) = value else { return Ok(fallback) };
    if v < 1 {
        return Err(RangeError(format!(
            "{name} must be a positive safe integer"
        )));
    }
    Ok(v as usize)
}

pub fn assert_source_length(source: &str, maximum: usize) -> Result<(), LatexParseError> {
    assert_source_length_labeled(source, maximum, "LaTeX source")
}
pub fn assert_source_length_labeled(
    source: &str,
    maximum: usize,
    label: &str,
) -> Result<(), LatexParseError> {
    // JS string length is UTF-16 code units.
    if source.encode_utf16().count() > maximum {
        return Err(LatexParseError {
            message: format!("{label} exceeds the {maximum}-character limit"),
            position: maximum,
        });
    }
    Ok(())
}

pub fn assert_nesting_depth(source: &str, maximum: usize) -> Result<(), LatexParseError> {
    let mut depth = 0usize;
    let mut slash_run = 0usize;
    for (index, ch) in source.char_indices() {
        if ch == '\\' {
            slash_run += 1;
            continue;
        }
        let escaped = slash_run % 2 == 1;
        slash_run = 0;
        if ch == '{' && !escaped {
            depth += 1;
            if depth > maximum {
                return Err(LatexParseError {
                    message: format!("LaTeX nesting exceeds the {maximum}-level limit"),
                    position: index,
                });
            }
        } else if ch == '}' && !escaped {
            depth = depth.saturating_sub(1);
        }
    }
    Ok(())
}
