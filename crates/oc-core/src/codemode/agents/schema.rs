//! JSON-Schema validation for structured `agent()`/`llm()` outputs (split
//! from `agents` for size): a bounded cache keyed by the complete
//! serialized schema.

use std::sync::Arc;

use serde_json::Value;

pub(super) fn structured(value: Value, schema: &Value) -> Result<Value, String> {
    let value = if let Value::String(text) = value {
        serde_json::from_str(&text)
            .map_err(|e| format!("Expected JSON matching the schema: {e}"))?
    } else {
        value
    };
    let validator = compile_schema(schema)?;
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .take(9)
        .map(|error| format!("- {}: {}", error.instance_path, error))
        .collect();
    if !errors.is_empty() {
        let mut lines = errors;
        if lines.len() > 8 {
            lines.truncate(8);
            lines.push("- ...and more".into());
        }
        return Err(lines.join("\n"));
    }
    Ok(value)
}

// The complete serialized schema is the key: renamed/redefined $defs cannot reuse an older
// validator. Bound both the number of validators and retained schema-key bytes.
struct SchemaCache {
    entries: std::collections::VecDeque<(String, Arc<jsonschema::Validator>)>,
    bytes: usize,
}

static VALIDATORS: std::sync::LazyLock<parking_lot::Mutex<SchemaCache>> =
    std::sync::LazyLock::new(|| {
        parking_lot::Mutex::new(SchemaCache {
            entries: std::collections::VecDeque::new(),
            bytes: 0,
        })
    });
const VALIDATOR_CAPACITY: usize = 32;
const VALIDATOR_SOURCE_BYTES: usize = 1024 * 1024;

pub(super) fn compile_schema(schema: &Value) -> Result<Arc<jsonschema::Validator>, String> {
    if !schema.is_object() {
        return Err("schema must be a JSON Schema object.".into());
    }
    let key = serde_json::to_string(schema).expect("JSON schema serializes");
    if let Some((_, validator)) = VALIDATORS.lock().entries.iter().find(|(s, _)| s == &key) {
        return Ok(validator.clone());
    }
    // Compile outside the lock, since validation by other executions must not wait for this work.
    let validator = Arc::new(
        jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .build(schema)
            .map_err(|error| {
                format!("schema is not a JSON Schema this runtime can validate against: {error}")
            })?,
    );
    if key.len() <= VALIDATOR_SOURCE_BYTES {
        let mut cache = VALIDATORS.lock();
        if let Some((_, existing)) = cache.entries.iter().find(|(s, _)| s == &key) {
            return Ok(existing.clone());
        }
        while cache.entries.len() >= VALIDATOR_CAPACITY
            || cache.bytes + key.len() > VALIDATOR_SOURCE_BYTES
        {
            if let Some((oldest, _)) = cache.entries.pop_front() {
                cache.bytes -= oldest.len();
            } else {
                break;
            }
        }
        cache.bytes += key.len();
        cache.entries.push_back((key, validator.clone()));
    }
    Ok(validator)
}
