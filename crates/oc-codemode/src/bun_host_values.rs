use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value as Json, json};

use crate::host::{HostFunction, HostKey, HostProperty, HostValue};

#[derive(Default)]
pub(crate) struct FunctionRegistry {
    pub(crate) functions: HashMap<u64, Arc<dyn HostFunction>>,
    pub(crate) getters: HashMap<u64, Arc<dyn Fn() -> HostValue + Send + Sync>>,
    pub(crate) next_id: u64,
}

pub(crate) fn encode(
    value: &HostValue,
    functions: &mut HashMap<u64, Arc<dyn HostFunction>>,
    getters: &mut HashMap<u64, Arc<dyn Fn() -> HostValue + Send + Sync>>,
    next_function: &mut u64,
) -> Json {
    match value {
        HostValue::Undefined => tagged("undefined", Json::Null),
        HostValue::Null => Json::Null,
        HostValue::Bool(value) => Json::Bool(*value),
        HostValue::Number(value) if value.is_finite() => json!(value),
        HostValue::Number(value) => tagged("number", json!(value.to_string())),
        HostValue::String(value) => Json::String(value.clone()),
        HostValue::Array(items) => Json::Array(
            items
                .iter()
                .map(|item| encode(item, functions, getters, next_function))
                .collect(),
        ),
        HostValue::SparseArray { length, entries } => tagged(
            "sparse_array",
            json!({
                "length": length,
                "entries": entries.iter().map(|(index, value)| (index, encode(value, functions, getters, next_function))).collect::<Vec<_>>(),
            }),
        ),
        HostValue::Object(fields) => Json::Object(
            fields
                .iter()
                .map(|(name, value)| {
                    (
                        name.clone(),
                        encode(value, functions, getters, next_function),
                    )
                })
                .collect(),
        ),
        HostValue::GetterThrows(value) => tagged(
            "getter_throws",
            encode(value, functions, getters, next_function),
        ),
        HostValue::Date(value) => tagged("date", json!(value)),
        HostValue::RegExp { source, flags } => {
            tagged("regexp", json!({ "source": source, "flags": flags }))
        }
        HostValue::Url(value) => tagged("url", json!(value)),
        HostValue::SearchParams(value) => tagged("search_params", json!(value)),
        HostValue::Headers(value) => tagged("headers", json!(value)),
        HostValue::Map(entries) => tagged(
            "map",
            Json::Array(
                entries
                    .iter()
                    .map(|(key, value)| {
                        Json::Array(vec![
                            encode(key, functions, getters, next_function),
                            encode(value, functions, getters, next_function),
                        ])
                    })
                    .collect(),
            ),
        ),
        HostValue::Set(items) => tagged(
            "set",
            Json::Array(
                items
                    .iter()
                    .map(|item| encode(item, functions, getters, next_function))
                    .collect(),
            ),
        ),
        HostValue::Bytes(bytes) => tagged("bytes", json!(bytes)),
        HostValue::Buffer(bytes) => tagged("buffer", json!(bytes)),
        HostValue::Error {
            name,
            message,
            cause,
            fields,
        } => tagged(
            "error",
            json!({
                "name": name,
                "message": message,
                "cause": cause.as_ref().map(|value| encode(value, functions, getters, next_function)),
                "fields": fields.iter().map(|(name, value)| (name, encode(value, functions, getters, next_function))).collect::<Vec<_>>(),
            }),
        ),
        HostValue::Function(function) => {
            let id = *next_function;
            *next_function = next_function.saturating_add(1);
            functions.insert(id, function.clone());
            let properties = function
                .properties()
                .into_iter()
                .map(|(key, value)| {
                    let value = encode(&value, functions, getters, next_function);
                    (key, value)
                })
                .collect::<Vec<_>>();
            tagged(
                "host_function",
                json!({
                    "id": id,
                    "name": function.name(),
                    "length": function.length(),
                    "asynchronous": function.asynchronous(),
                    "constructible": function.constructible(),
                    "properties": properties,
                }),
            )
        }
        HostValue::Unrepresentable(value) => tagged("unrepresentable", json!(value)),
        HostValue::Live(properties) => {
            let mut entries = Vec::with_capacity(properties.len());
            for (key, property) in properties {
                let (name, value) = match (key, property) {
                    (HostKey::String(name), HostProperty::Value(value)) => (
                        json!({ "key": name, "symbol": false }),
                        encode(value, functions, getters, next_function),
                    ),
                    (HostKey::String(name), HostProperty::Getter(getter)) => {
                        let id = *next_function;
                        *next_function = next_function.saturating_add(1);
                        getters.insert(id, getter.clone());
                        (
                            json!({ "key": name, "symbol": false }),
                            tagged("host_getter", json!({ "id": id })),
                        )
                    }
                    (HostKey::AsyncIterator, HostProperty::Value(value)) => (
                        json!({ "key": "asyncIterator", "symbol": true }),
                        encode(value, functions, getters, next_function),
                    ),
                    (HostKey::AsyncIterator, HostProperty::Getter(getter)) => {
                        let id = *next_function;
                        *next_function = next_function.saturating_add(1);
                        getters.insert(id, getter.clone());
                        (
                            json!({ "key": "asyncIterator", "symbol": true }),
                            tagged("host_getter", json!({ "id": id })),
                        )
                    }
                };
                entries.push(json!([name, value]));
            }
            tagged("live", Json::Array(entries))
        }
    }
}

pub(crate) fn decode(
    value: &Json,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<HostValue, String> {
    if let Some(tag) = value.get("$opencode-rs").and_then(Json::as_str) {
        let data = value.get("value").unwrap_or(&Json::Null);
        return match tag {
            "undefined" => Ok(HostValue::Undefined),
            "number" => data
                .as_str()
                .and_then(|value| match value {
                    "NaN" => Some(f64::NAN),
                    "Infinity" => Some(f64::INFINITY),
                    "-Infinity" => Some(f64::NEG_INFINITY),
                    _ => None,
                })
                .map(HostValue::Number)
                .ok_or_else(|| "invalid non-finite number".to_string()),
            "sparse_array" => decode_sparse_array(data, functions),
            "host_function" => {
                let id = data
                    .get("id")
                    .and_then(Json::as_u64)
                    .ok_or_else(|| "invalid host function id".to_string())?;
                functions
                    .get(&id)
                    .cloned()
                    .map(HostValue::Function)
                    .ok_or_else(|| "unknown host function id".to_string())
            }
            "date" => data
                .as_f64()
                .map(HostValue::Date)
                .ok_or_else(|| "invalid date value".to_string()),
            "regexp" => Ok(HostValue::RegExp {
                source: data
                    .get("source")
                    .and_then(Json::as_str)
                    .ok_or_else(|| "invalid regular expression source".to_string())?
                    .into(),
                flags: data
                    .get("flags")
                    .and_then(Json::as_str)
                    .ok_or_else(|| "invalid regular expression flags".to_string())?
                    .into(),
            }),
            "url" => data
                .as_str()
                .map(|value| HostValue::Url(value.into()))
                .ok_or_else(|| "invalid URL value".to_string()),
            "search_params" => Ok(HostValue::SearchParams(decode_pairs(data, functions)?)),
            "headers" => Ok(HostValue::Headers(decode_pairs(data, functions)?)),
            "map" => decode_map(data, functions),
            "set" => data
                .as_array()
                .ok_or_else(|| "invalid set values".to_string())?
                .iter()
                .map(|item| decode(item, functions))
                .collect::<Result<Vec<_>, _>>()
                .map(HostValue::Set),
            "bytes" | "buffer" => {
                let bytes = decode_bytes(data)?;
                Ok(if tag == "buffer" {
                    HostValue::Buffer(bytes)
                } else {
                    HostValue::Bytes(bytes)
                })
            }
            "error" => decode_error(data, functions),
            "unrepresentable" => data
                .as_str()
                .map(|value| HostValue::Unrepresentable(value.into()))
                .ok_or_else(|| "invalid unrepresentable value".to_string()),
            "live" => decode_live(data, functions),
            _ => Err(format!("unknown host value tag '{tag}'")),
        };
    }
    match value {
        Json::Null => Ok(HostValue::Null),
        Json::Bool(value) => Ok(HostValue::Bool(*value)),
        Json::Number(value) => value
            .as_f64()
            .map(HostValue::Number)
            .ok_or_else(|| "invalid number".to_string()),
        Json::String(value) => Ok(HostValue::String(value.clone())),
        Json::Array(items) => items
            .iter()
            .map(|item| decode(item, functions))
            .collect::<Result<Vec<_>, _>>()
            .map(HostValue::Array),
        Json::Object(fields) => fields
            .iter()
            .map(|(name, value)| decode(value, functions).map(|value| (name.clone(), value)))
            .collect::<Result<Vec<_>, _>>()
            .map(HostValue::Object),
    }
}

fn decode_sparse_array(
    data: &Json,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<HostValue, String> {
    let length = data
        .get("length")
        .and_then(Json::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "invalid sparse array length".to_string())?;
    let mut entries = Vec::new();
    for entry in data
        .get("entries")
        .and_then(Json::as_array)
        .ok_or_else(|| "invalid sparse array entries".to_string())?
    {
        let pair = entry
            .as_array()
            .filter(|pair| pair.len() == 2)
            .ok_or_else(|| "invalid sparse array entry".to_string())?;
        let index = pair[0]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| "invalid sparse array index".to_string())?;
        if index >= length {
            return Err("sparse array index is outside its length".into());
        }
        entries.push((index, decode(&pair[1], functions)?));
    }
    Ok(HostValue::SparseArray { length, entries })
}

fn decode_map(
    data: &Json,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<HostValue, String> {
    let items = data
        .as_array()
        .ok_or_else(|| "invalid map entries".to_string())?;
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let pair = item
            .as_array()
            .filter(|pair| pair.len() == 2)
            .ok_or_else(|| "invalid map entry".to_string())?;
        entries.push((decode(&pair[0], functions)?, decode(&pair[1], functions)?));
    }
    Ok(HostValue::Map(entries))
}

fn decode_error(
    data: &Json,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<HostValue, String> {
    let name = data
        .get("name")
        .and_then(Json::as_str)
        .ok_or_else(|| "invalid error name".to_string())?
        .into();
    let message = data
        .get("message")
        .and_then(Json::as_str)
        .ok_or_else(|| "invalid error message".to_string())?
        .into();
    let cause = data
        .get("cause")
        .filter(|value| !value.is_null())
        .map(|value| decode(value, functions).map(Box::new))
        .transpose()?;
    let fields = decode_fields(data.get("fields"), functions)?;
    Ok(HostValue::Error {
        name,
        message,
        cause,
        fields,
    })
}

fn decode_pairs(
    value: &Json,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<Vec<(String, String)>, String> {
    value
        .as_array()
        .ok_or_else(|| "invalid key/value pairs".to_string())?
        .iter()
        .map(|item| {
            let pair = item
                .as_array()
                .filter(|pair| pair.len() == 2)
                .ok_or_else(|| "invalid key/value pair".to_string())?;
            let key = decode(&pair[0], functions)?;
            let value = decode(&pair[1], functions)?;
            match (key, value) {
                (HostValue::String(key), HostValue::String(value)) => Ok((key, value)),
                _ => Err("key/value pairs must contain strings".into()),
            }
        })
        .collect()
}

fn decode_fields(
    value: Option<&Json>,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<Vec<(String, HostValue)>, String> {
    value
        .and_then(Json::as_array)
        .ok_or_else(|| "invalid object fields".to_string())?
        .iter()
        .map(|item| {
            let pair = item
                .as_array()
                .filter(|pair| pair.len() == 2)
                .ok_or_else(|| "invalid object field".to_string())?;
            let name = pair[0]
                .as_str()
                .ok_or_else(|| "invalid object field name".to_string())?
                .into();
            Ok((name, decode(&pair[1], functions)?))
        })
        .collect()
}

fn decode_live(
    value: &Json,
    functions: &HashMap<u64, Arc<dyn HostFunction>>,
) -> Result<HostValue, String> {
    let properties = value
        .as_array()
        .ok_or_else(|| "invalid live properties".to_string())?
        .iter()
        .map(|item| {
            let pair = item
                .as_array()
                .filter(|pair| pair.len() == 2)
                .ok_or_else(|| "invalid live property".to_string())?;
            let key = if pair[0].get("symbol").and_then(Json::as_bool) == Some(true) {
                HostKey::AsyncIterator
            } else {
                HostKey::String(
                    pair[0]
                        .get("key")
                        .and_then(Json::as_str)
                        .ok_or_else(|| "invalid live property key".to_string())?
                        .into(),
                )
            };
            Ok((key, HostProperty::Value(decode(&pair[1], functions)?)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(HostValue::Live(properties))
}

fn decode_bytes(value: &Json) -> Result<Vec<u8>, String> {
    value
        .as_array()
        .ok_or_else(|| "invalid byte array".to_string())?
        .iter()
        .map(|value| {
            value
                .as_u64()
                .and_then(|value| u8::try_from(value).ok())
                .ok_or_else(|| "invalid byte value".to_string())
        })
        .collect()
}

fn tagged(name: &str, value: Json) -> Json {
    json!({ "$opencode-rs": name, "value": value })
}
