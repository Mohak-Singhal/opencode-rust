//! Parsing of `<providerID>/<modelID>[#<variant>]` model references.

use oc_schema::types::ModelRef;

// ---------------------------------------------------------------------------------------------
// Model refs
// ---------------------------------------------------------------------------------------------

/// `Model.parse` (core): split at the first `/` only.
pub fn parse_model(input: &str) -> (String, String) {
    match input.find('/') {
        None => (input.to_string(), String::new()),
        Some(index) => (input[..index].to_string(), input[index + 1..].to_string()),
    }
}

/// `Model.Ref.parse`: `"<providerID>/<modelID>[#<variant>]"`.
pub fn parse_model_ref(input: &str) -> Result<ModelRef, String> {
    let invalid = || format!("Invalid model reference: {input}");
    let provider_end = match input.find('/') {
        Some(i) if i > 0 => i,
        _ => return Err(invalid()),
    };
    let provider_id = &input[..provider_end];
    let variant_start = input[provider_end + 1..]
        .find('#')
        .map(|i| i + provider_end + 1);
    let id = match variant_start {
        Some(v) => &input[provider_end + 1..v],
        None => &input[provider_end + 1..],
    };
    let variant = variant_start.map(|v| &input[v + 1..]);
    if id.is_empty()
        || provider_id.contains('#')
        || variant
            .map(|v| v.is_empty() || v.contains('#'))
            .unwrap_or(false)
    {
        return Err(invalid());
    }
    Ok(ModelRef {
        id: id.into(),
        provider_id: provider_id.into(),
        variant: variant.map(String::from),
    })
}
