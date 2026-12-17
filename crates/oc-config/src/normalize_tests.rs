//! Port of `packages/core/test/config/normalization.test.ts`.
use serde_json::{Value, json};

use crate::decode::Decode;
use crate::normalize::{Diagnostic, DiagnosticKind, NormalizeResult, normalize};
use crate::schema::Info;

mod more;
mod more2;
mod more3;
mod more4;
fn normalized(input: Value) -> (Value, Vec<Diagnostic>) {
    match normalize(&input) {
        NormalizeResult::Normalized {
            encoded,
            diagnostics,
        } => (encoded, diagnostics),
        NormalizeResult::Rejected { .. } => panic!("expected normalized config"),
    }
}

fn paths(d: &[Diagnostic], kind: DiagnosticKind) -> Vec<Vec<String>> {
    d.iter()
        .filter(|x| x.kind == kind)
        .map(|x| x.path.clone())
        .collect()
}

fn pv(items: &[&[&str]]) -> Vec<Vec<String>> {
    items
        .iter()
        .map(|p| p.iter().map(|s| s.to_string()).collect())
        .collect()
}

// --- config.test.ts migration cases ---------------------------------------------------------------
fn migrate_v1(input: Value) -> Info {
    Info::decode(&normalized(input).0).expect("valid v2 configuration")
}
