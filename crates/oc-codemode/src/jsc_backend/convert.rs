//! Conversions between JavaScriptCore values, JSON, and host values.

use std::ptr;
use std::rc::Rc;

use objc2_javascript_core::{
    JSContextRef, JSObjectMake, JSObjectMakeArray, JSObjectMakeDate, JSObjectMakeError,
    JSObjectMakeRegExp, JSObjectRef, JSObjectSetProperty, JSValueIsUndefined, JSValueMakeBoolean,
    JSValueMakeFromJSONString, JSValueMakeNumber, JSValueMakeString, JSValueMakeUndefined,
    JSValueRef,
};
use serde_json::{Value as Json, json};

use super::natives::host_error_text;
use super::runtime::{JsString, Protected, stringify_value, wrap_promise};
use super::{Bridge, FunctionData, Target};
use crate::host::{HostKey, HostProperty, HostValue};

pub(super) fn js_to_host(context: JSContextRef, value: JSValueRef) -> Result<HostValue, String> {
    // SAFETY: `context` is the live context this conversion was called with and `value` belongs to it.
    if unsafe { JSValueIsUndefined(context, value) } {
        return Ok(HostValue::Undefined);
    }
    let json_text = stringify_value(context, value)?;
    let json: Json = serde_json::from_str(&json_text).map_err(|error| error.to_string())?;
    Ok(json_to_host(json))
}

fn json_to_host(value: Json) -> HostValue {
    match value {
        Json::Null => HostValue::Null,
        Json::Bool(value) => HostValue::Bool(value),
        Json::Number(value) => HostValue::Number(value.as_f64().unwrap_or(f64::NAN)),
        Json::String(value) => HostValue::String(value),
        Json::Array(values) => HostValue::Array(values.into_iter().map(json_to_host).collect()),
        Json::Object(values) => HostValue::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, json_to_host(value)))
                .collect(),
        ),
    }
}

pub(super) fn host_to_json(value: &HostValue) -> Option<Json> {
    match value {
        HostValue::Undefined | HostValue::Function(_) | HostValue::Unrepresentable(_) => None,
        HostValue::Null => Some(Json::Null),
        HostValue::Bool(value) => Some(Json::Bool(*value)),
        HostValue::Number(value) => serde_json::Number::from_f64(*value).map(Json::Number),
        HostValue::String(value) => Some(Json::String(value.clone())),
        HostValue::Array(values) => Some(Json::Array(
            values
                .iter()
                .map(|value| host_to_json(value).unwrap_or(Json::Null))
                .collect(),
        )),
        HostValue::SparseArray { length, entries } => {
            let mut values = vec![Json::Null; *length];
            for (index, value) in entries {
                if *index < *length {
                    values[*index] = host_to_json(value).unwrap_or(Json::Null);
                }
            }
            Some(Json::Array(values))
        }
        HostValue::Object(values) => Some(Json::Object(
            values
                .iter()
                .filter_map(|(key, value)| host_to_json(value).map(|value| (key.clone(), value)))
                .collect(),
        )),
        HostValue::GetterThrows(value) => host_to_json(value),
        HostValue::Date(value) => Some(json!({"__jsc_date": value})),
        HostValue::RegExp { source, flags } => {
            Some(json!({"__jsc_regexp": source, "flags": flags}))
        }
        HostValue::Url(value) => Some(Json::String(value.clone())),
        HostValue::SearchParams(values) => Some(Json::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), Json::String(value.clone())))
                .collect(),
        )),
        HostValue::Headers(values) => Some(Json::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), Json::String(value.clone())))
                .collect(),
        )),
        HostValue::Map(values) => Some(Json::Array(
            values
                .iter()
                .map(|(key, value)| {
                    Json::Array(vec![
                        host_to_json(key).unwrap_or(Json::Null),
                        host_to_json(value).unwrap_or(Json::Null),
                    ])
                })
                .collect(),
        )),
        HostValue::Set(values) => Some(Json::Array(
            values
                .iter()
                .map(|value| host_to_json(value).unwrap_or(Json::Null))
                .collect(),
        )),
        HostValue::Bytes(values) | HostValue::Buffer(values) => Some(Json::Array(
            values.iter().map(|value| Json::from(*value)).collect(),
        )),
        HostValue::Error {
            name,
            message,
            fields,
            ..
        } => {
            let mut map = serde_json::Map::new();
            map.insert("name".into(), Json::String(name.clone()));
            map.insert("message".into(), Json::String(message.clone()));
            for (key, value) in fields {
                if let Some(value) = host_to_json(value) {
                    map.insert(key.clone(), value);
                }
            }
            Some(Json::Object(map))
        }
        HostValue::Live(values) => Some(Json::Object(
            values
                .iter()
                .filter_map(|(key, property)| {
                    if let HostKey::String(key) = key {
                        let value = match property {
                            HostProperty::Value(value) => host_to_json(value),
                            HostProperty::Getter(getter) => host_to_json(&getter()),
                        }?;
                        Some((key.clone(), value))
                    } else {
                        None
                    }
                })
                .collect(),
        )),
    }
}

pub(super) fn json_to_js(context: JSContextRef, value: &Json) -> Result<JSValueRef, String> {
    let source = serde_json::to_string(value).map_err(|error| error.to_string())?;
    let source = JsString::new(&source)?;
    // SAFETY: `context` is the live context this conversion was called with, and `source.0` is a live JsString owned by `source` for the call.
    let result = unsafe { JSValueMakeFromJSONString(context, source.0) };
    if result.is_null() {
        Err("JavaScriptCore could not decode a host result.".into())
    } else {
        Ok(result)
    }
}

pub(super) fn host_to_js(
    context: JSContextRef,
    bridge: &Rc<Bridge>,
    extension: &str,
    name: &str,
    value: HostValue,
) -> Result<JSValueRef, String> {
    match value {
        // SAFETY: `context` is the live context this conversion was called with; making a primitive value has no other preconditions.
        HostValue::Undefined => Ok(unsafe { JSValueMakeUndefined(context) }),
        HostValue::Null => {
            // SAFETY: `context` is the live context this conversion was called with; the temporary JsString lives until the end of this statement, after the call returns.
            Ok(unsafe { JSValueMakeFromJSONString(context, JsString::new("null")?.0) })
        }
        // SAFETY: `context` is the live context this conversion was called with; making a primitive value has no other preconditions.
        HostValue::Bool(value) => Ok(unsafe { JSValueMakeBoolean(context, value) }),
        // SAFETY: `context` is the live context this conversion was called with; making a primitive value has no other preconditions.
        HostValue::Number(value) => Ok(unsafe { JSValueMakeNumber(context, value) }),
        HostValue::String(value) => {
            let value = JsString::new(&value)?;
            // SAFETY: `context` is the live context this conversion was called with, and `value.0` is a live JsString owned by `value`.
            Ok(unsafe { JSValueMakeString(context, value.0) })
        }
        HostValue::Function(function) => {
            let asynchronous = function.asynchronous();
            let properties = function.properties();
            let data = Box::new(FunctionData {
                bridge: bridge.clone(),
                target: Target::Extension {
                    extension: extension.to_string(),
                    name: name.to_string(),
                    function,
                },
            });
            // SAFETY: `bridge.class` is a live class created for this runtime. The boxed `FunctionData` is leaked into the object as its private data and reclaimed by `finalize_native` when the object is collected.
            let object = unsafe { JSObjectMake(context, bridge.class, Box::into_raw(data).cast()) };
            let object = object as JSValueRef;
            for (key, value) in properties {
                let value =
                    host_to_js(context, bridge, extension, &format!("{name}.{key}"), value)?;
                set_property(context, object as JSObjectRef, &key, value, 0)?;
            }
            if asynchronous {
                wrap_promise(
                    context,
                    bridge.promise_wrapper,
                    // SAFETY: `context` is the live context this conversion was called with; fetching its global object has no other preconditions.
                    unsafe { objc2_javascript_core::JSContextGetGlobalObject(context) },
                    object,
                )
            } else {
                Ok(object)
            }
        }
        HostValue::Object(values) => {
            // SAFETY: `context` is the live context this conversion was called with; a null class and null private data request a plain object.
            let object = unsafe { JSObjectMake(context, ptr::null_mut(), ptr::null_mut()) };
            for (key, value) in values {
                let value =
                    host_to_js(context, bridge, extension, &format!("{name}.{key}"), value)?;
                set_property(context, object, &key, value, 0)?;
            }
            Ok(object as JSValueRef)
        }
        HostValue::Live(values) => {
            // SAFETY: `context` is the live context this conversion was called with; a null class and null private data request a plain object.
            let object = unsafe { JSObjectMake(context, ptr::null_mut(), ptr::null_mut()) };
            for (key, property) in values {
                if let HostKey::String(key) = key {
                    let (value, attributes) = match property {
                        HostProperty::Value(value) => (value, 0),
                        HostProperty::Getter(getter) => (getter(), 2),
                    };
                    let value =
                        host_to_js(context, bridge, extension, &format!("{name}.{key}"), value)?;
                    set_property(context, object, &key, value, attributes)?;
                }
            }
            Ok(object as JSValueRef)
        }
        HostValue::Array(values) => {
            // Each converted element lives only in this Vec until the array exists: protect them so converting later
            // elements cannot let the collector free earlier ones.
            let mut kept = Protected::new(context);
            let mut values = values
                .into_iter()
                .map(|value| {
                    host_to_js(context, bridge, extension, name, value).map(|v| kept.keep(v))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut exception = ptr::null();
            // SAFETY: `context` is the live context this conversion was called with; `values` is a live Vec whose pointer and length describe `values.len()` initialized refs, and `exception` is a valid out-pointer.
            let object = unsafe {
                JSObjectMakeArray(context, values.len(), values.as_mut_ptr(), &mut exception)
            };
            if !exception.is_null() || object.is_null() {
                Err("JavaScriptCore could not create a host array.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::SparseArray { length, entries } => {
            // SAFETY: `context` is the live context this conversion was called with; making an undefined value has no other preconditions.
            let mut values = vec![unsafe { JSValueMakeUndefined(context) }; length];
            // As for `Array`: keep converted entries alive until the array holds them.
            let mut kept = Protected::new(context);
            for (index, value) in entries {
                if index < length {
                    values[index] = kept.keep(host_to_js(context, bridge, extension, name, value)?);
                }
            }
            let mut exception = ptr::null();
            // SAFETY: `context` is the live context this conversion was called with; `values` is a live Vec whose pointer and length describe `values.len()` initialized refs, and `exception` is a valid out-pointer.
            let object = unsafe {
                JSObjectMakeArray(context, values.len(), values.as_mut_ptr(), &mut exception)
            };
            if !exception.is_null() || object.is_null() {
                Err("JavaScriptCore could not create a host array.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::Date(value) => {
            // SAFETY: `context` is the live context this conversion was called with; making a number has no other preconditions.
            let mut argument = unsafe { JSValueMakeNumber(context, value) };
            let mut exception = ptr::null();
            // SAFETY: `context` is the live context this conversion was called with; `argument` is a live local and the count passed is 1, matching it; `exception` is a valid out-pointer.
            let object = unsafe { JSObjectMakeDate(context, 1, &mut argument, &mut exception) };
            if object.is_null() || !exception.is_null() {
                Err("JavaScriptCore could not create a host date.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::RegExp { source, flags } => {
            let source = JsString::new(&source)?;
            let flags = JsString::new(&flags)?;
            // SAFETY: `context` is the live context this conversion was called with; `source.0` and `flags.0` are live JsStrings owned by their bindings.
            let mut arguments = unsafe {
                [
                    JSValueMakeString(context, source.0),
                    JSValueMakeString(context, flags.0),
                ]
            };
            let mut exception = ptr::null();
            let object =
                // SAFETY: `context` is the live context this conversion was called with; `arguments` holds exactly the 2 initialized refs the count says, and `exception` is a valid out-pointer.
                unsafe { JSObjectMakeRegExp(context, 2, arguments.as_mut_ptr(), &mut exception) };
            if object.is_null() || !exception.is_null() {
                Err("JavaScriptCore could not create a host regular expression.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::Error {
            name: error_name,
            message,
            ..
        } => {
            // SAFETY: `context` is the live context this conversion was called with; the temporary JsString lives until the end of this statement, after the call returns.
            let mut argument = unsafe { JSValueMakeString(context, JsString::new(&message)?.0) };
            let mut exception = ptr::null();
            // SAFETY: `context` is the live context this conversion was called with; `argument` is a live local and the count passed is 1, matching it; `exception` is a valid out-pointer.
            let object = unsafe { JSObjectMakeError(context, 1, &mut argument, &mut exception) };
            if object.is_null() || !exception.is_null() {
                return Err("JavaScriptCore could not create a host error.".into());
            }
            // SAFETY: `context` is the live context this conversion was called with; the temporary JsString lives until the end of this statement, after the call returns.
            let name_value = unsafe { JSValueMakeString(context, JsString::new(&error_name)?.0) };
            set_property(context, object, "name", name_value, 0)?;
            Ok(object as JSValueRef)
        }
        HostValue::Unrepresentable(description) => Err(format!(
            "{name} produced {description}, which the program cannot hold."
        )),
        HostValue::GetterThrows(value) => Err(host_error_text(&value)),
        other => json_to_js(context, &host_to_json(&other).unwrap_or(Json::Null)),
    }
}

fn set_property(
    context: JSContextRef,
    object: JSObjectRef,
    key: &str,
    value: JSValueRef,
    attributes: u32,
) -> Result<(), String> {
    let key = JsString::new(key)?;
    let mut exception = ptr::null();
    // SAFETY: `context` is the live context this conversion was called with, `object` and `value` are JS refs from it, `key.0` is a live JsString, and `exception` is a valid out-pointer.
    unsafe { JSObjectSetProperty(context, object, key.0, value, attributes, &mut exception) };
    if exception.is_null() {
        Ok(())
    } else {
        Err("JavaScriptCore rejected a host property.".into())
    }
}
