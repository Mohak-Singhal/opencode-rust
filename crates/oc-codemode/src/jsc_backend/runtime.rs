//! The JavaScriptCore context wrapper: global context lifetime, property access, evaluation, and JSON round-trips.

use std::ffi::CString;
use std::ptr;
use std::rc::Rc;

use objc2_javascript_core::{
    JSClassCreate, JSClassRef, JSClassRelease, JSContextRef, JSEvaluateScript,
    JSGlobalContextCreate, JSGlobalContextRef, JSGlobalContextRelease, JSObjectCallAsFunction,
    JSObjectMake, JSObjectRef, JSObjectSetProperty, JSStringCreateWithUTF8CString,
    JSStringGetMaximumUTF8CStringSize, JSStringGetUTF8CString, JSStringRef, JSStringRelease,
    JSValueCreateJSONString, JSValueMakeFromJSONString, JSValueRef, kJSClassDefinitionEmpty,
};
use serde_json::Value as Json;

use super::natives::{call_native, finalize_native};
use super::{Bridge, FunctionData, Target};

pub(super) struct Runtime {
    pub(super) context: JSGlobalContextRef,
    pub(super) class: JSClassRef,
    pub(super) promise_wrapper: JSObjectRef,
    pub(super) native_promise_settler: JSObjectRef,
}

impl Runtime {
    pub(super) fn new() -> Result<Self, String> {
        // SAFETY: a null global object asks JavaScriptCore for a default one; the returned context is checked for null below.
        let context = unsafe { JSGlobalContextCreate(ptr::null_mut()) };
        if context.is_null() {
            return Err("JavaScriptCore could not create a global context.".into());
        }
        // SAFETY: `kJSClassDefinitionEmpty` is an immutable C constant of plain data; copying it out is a read.
        let mut definition = unsafe { kJSClassDefinitionEmpty };
        definition.callAsFunction = Some(call_native);
        definition.finalize = Some(finalize_native);
        // SAFETY: `definition` is a live, fully initialized class definition whose callbacks have the signatures JavaScriptCore expects.
        let class = unsafe { JSClassCreate(&definition) };
        if class.is_null() {
            // SAFETY: `context` was created above and is released exactly once on this error path, before the Runtime that would otherwise release it exists.
            unsafe { JSGlobalContextRelease(context) };
            return Err("JavaScriptCore could not create the host function class.".into());
        }
        let mut runtime = Self {
            context,
            class,
            promise_wrapper: ptr::null_mut(),
            native_promise_settler: ptr::null_mut(),
        };
        let wrapper = runtime.evaluate(
            "(() => { globalThis.__opencode_rs_pending = new Map(); globalThis.__opencode_rs_make_pending = id => new Promise((resolve, reject) => __opencode_rs_pending.set(id, {resolve, reject})); globalThis.__opencode_rs_settle_pending = (id, result) => { const p = __opencode_rs_pending.get(id); if (!p) return; __opencode_rs_pending.delete(id); if (result.ok) p.resolve(result.has_value ? result.value : undefined); else { const e = new Error(result.error || 'Host call failed.'); if (result.name) e.name = result.name; if (result.kind) e.__opencode_rs_kind = result.kind; p.reject(e); } }; globalThis.__opencode_rs_settle_native = (id, ok, value) => { const p = __opencode_rs_pending.get(id); if (!p) return; __opencode_rs_pending.delete(id); if (ok) p.resolve(value); else p.reject(value); }; return (fn) => (...args) => { try { return Promise.resolve(fn(...args)); } catch (error) { return Promise.reject(error); } }; })()",
        )?;
        runtime.promise_wrapper = wrapper as JSObjectRef;
        // The wrapper is reachable only through this field, which JavaScriptCore's collector cannot see: keep it alive
        // until `Drop`.
        protect(runtime.context as JSContextRef, wrapper);
        runtime.native_promise_settler =
            runtime.get(runtime.global(), "__opencode_rs_settle_native") as JSObjectRef;
        Ok(runtime)
    }

    pub(super) fn global(&self) -> JSObjectRef {
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`); fetching its global object has no other preconditions.
        unsafe { objc2_javascript_core::JSContextGetGlobalObject(self.context as JSContextRef) }
    }

    pub(super) fn get(&self, object: JSObjectRef, name: &str) -> JSValueRef {
        let key = JsString::new(name).expect("static JavaScript property name");
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`), `object` is a JS object of that context, `key.0` is a live JsString, and a null exception pointer is allowed.
        unsafe {
            objc2_javascript_core::JSObjectGetProperty(
                self.context as JSContextRef,
                object,
                key.0,
                ptr::null_mut(),
            )
        }
    }

    pub(super) fn function(&self, bridge: Rc<Bridge>, target: Target) -> JSValueRef {
        let data = Box::new(FunctionData { bridge, target });
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`), `self.class` is the live class created in `new`, and the leaked `Box<FunctionData>` pointer is reclaimed by `finalize_native` when the object is collected.
        let object = unsafe {
            JSObjectMake(
                self.context as JSContextRef,
                self.class,
                Box::into_raw(data).cast(),
            )
        };
        object as JSValueRef
    }

    pub(super) fn promise_wrap(&self, function: JSValueRef) -> Result<JSValueRef, String> {
        wrap_promise(
            self.context as JSContextRef,
            self.promise_wrapper,
            self.global(),
            function,
        )
    }

    pub(super) fn object(&self) -> JSObjectRef {
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`), and a null class and null private data request a plain object.
        unsafe {
            JSObjectMake(
                self.context as JSContextRef,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    pub(super) fn set(
        &self,
        object: JSObjectRef,
        key: &str,
        value: JSValueRef,
    ) -> Result<(), String> {
        let key = JsString::new(key)?;
        let mut exception = ptr::null();
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`), `object` and `value` are JS refs of that context, `key.0` is a live JsString, and `exception` is a valid out-pointer.
        unsafe {
            JSObjectSetProperty(
                self.context as JSContextRef,
                object,
                key.0,
                value,
                0,
                &mut exception,
            );
        }
        if exception.is_null() {
            Ok(())
        } else {
            Err(self
                .stringify(exception)
                .unwrap_or_else(|_| "JavaScriptCore rejected a host property.".into()))
        }
    }

    pub(super) fn json_value(&self, value: &Json) -> Result<JSValueRef, String> {
        let source = serde_json::to_string(value).map_err(|error| error.to_string())?;
        let source = JsString::new(&source)?;
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`), and `source.0` is a live JsString owned by `source`.
        let value = unsafe { JSValueMakeFromJSONString(self.context as JSContextRef, source.0) };
        if value.is_null() {
            Err("JavaScriptCore could not create a value from JSON.".into())
        } else {
            Ok(value)
        }
    }

    pub(super) fn stringify(&self, value: JSValueRef) -> Result<String, String> {
        stringify_value(self.context as JSContextRef, value)
    }

    pub(super) fn evaluate(&self, source: &str) -> Result<JSValueRef, String> {
        let source = JsString::new(source)?;
        let mut exception = ptr::null();
        // SAFETY: `self.context` is the live global context owned by this `Runtime` (released only in `Drop`), `source.0` is a live JsString, and `exception` is a valid out-pointer.
        let value = unsafe {
            JSEvaluateScript(
                self.context as JSContextRef,
                source.0,
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                &mut exception,
            )
        };
        if !exception.is_null() {
            Err(self
                .stringify(exception)
                .unwrap_or_else(|_| "JavaScriptCore raised an exception.".into()))
        } else if value.is_null() {
            Err("JavaScriptCore returned no value.".into())
        } else {
            Ok(value)
        }
    }
}

pub(super) fn wrap_promise(
    context: JSContextRef,
    wrapper: JSObjectRef,
    this_object: JSObjectRef,
    function: JSValueRef,
) -> Result<JSValueRef, String> {
    let mut argument = function;
    let mut exception = ptr::null();
    // SAFETY: `context`, `wrapper` and `this_object` are refs of one live context supplied by the caller, `argument` is a live local matching the count of 1, and `exception` is a valid out-pointer.
    let wrapped = unsafe {
        JSObjectCallAsFunction(
            context,
            wrapper,
            this_object,
            1,
            &mut argument,
            &mut exception,
        )
    };
    if wrapped.is_null() || !exception.is_null() {
        Err("JavaScriptCore could not create a Promise-backed host function.".into())
    } else {
        Ok(wrapped as JSValueRef)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        if !self.promise_wrapper.is_null() {
            unprotect(
                self.context as JSContextRef,
                self.promise_wrapper as JSValueRef,
            );
        }
        // SAFETY: `self.context` and `self.class` were created in `new` and are released exactly once, here.
        unsafe {
            JSGlobalContextRelease(self.context);
            JSClassRelease(self.class);
        }
    }
}

/// Keep `value` alive until a matching [`unprotect`]. JavaScriptCore's collector scans the native stack but not Rust
/// heap memory, so a value held only in a struct field or a `Vec` must be protected.
pub(super) fn protect(context: JSContextRef, value: JSValueRef) {
    // reason: the binding crate renamed this to a method on its `JSValue` type, which needs crate features this
    // backend does not enable.
    #[allow(deprecated)]
    // SAFETY: `context` is a live context and `value` belongs to it; protecting only bumps a GC root count.
    unsafe {
        objc2_javascript_core::JSValueProtect(context, value)
    }
}

/// Undo one [`protect`] of `value`.
pub(super) fn unprotect(context: JSContextRef, value: JSValueRef) {
    // reason: as for `protect`.
    #[allow(deprecated)]
    // SAFETY: `context` is a live context and `value` was protected once by `protect` in that context.
    unsafe {
        objc2_javascript_core::JSValueUnprotect(context, value)
    }
}

/// Values protected for the lifetime of this guard (see [`protect`]); unprotected on drop, including on early return.
pub(super) struct Protected {
    context: JSContextRef,
    values: Vec<JSValueRef>,
}

impl Protected {
    pub(super) fn new(context: JSContextRef) -> Self {
        Self {
            context,
            values: Vec::new(),
        }
    }

    /// Protect `value` and return it.
    pub(super) fn keep(&mut self, value: JSValueRef) -> JSValueRef {
        protect(self.context, value);
        self.values.push(value);
        value
    }
}

impl Drop for Protected {
    fn drop(&mut self) {
        for value in self.values.drain(..) {
            unprotect(self.context, value);
        }
    }
}

pub(super) fn stringify_value(context: JSContextRef, value: JSValueRef) -> Result<String, String> {
    let mut exception = ptr::null();
    // SAFETY: `context` is a live context supplied by the caller, `value` belongs to it, and `exception` is a valid out-pointer.
    let string = unsafe {
        // reason: calls an API that its binding crate marks deprecated.
        #[allow(deprecated)]
        JSValueCreateJSONString(context, value, 0, &mut exception)
    };
    if !exception.is_null() || string.is_null() {
        return Err("JavaScriptCore could not serialize a result.".into());
    }
    let string = JsString(string);
    // SAFETY: `string.0` is a live JSStringRef owned by the `JsString` wrapper.
    let capacity = unsafe { JSStringGetMaximumUTF8CStringSize(string.0) };
    let mut bytes = vec![0u8; capacity];
    let written =
        // SAFETY: `bytes` is a live buffer of the maximum size the call may write, and the length passed is `bytes.len()`.
        unsafe { JSStringGetUTF8CString(string.0, bytes.as_mut_ptr().cast(), bytes.len()) };
    if written == 0 {
        return Err("JavaScriptCore could not encode a result as UTF-8.".into());
    }
    bytes.truncate(written - 1);
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

pub(super) struct JsString(pub(super) JSStringRef);

impl JsString {
    pub(super) fn new(value: &str) -> Result<Self, String> {
        let value = CString::new(value).map_err(|error| error.to_string())?;
        // SAFETY: `value` is a NUL-terminated CString that outlives the call.
        let string = unsafe { JSStringCreateWithUTF8CString(value.as_ptr()) };
        if string.is_null() {
            Err("JavaScriptCore could not allocate a script string.".into())
        } else {
            Ok(Self(string))
        }
    }
}

impl Drop for JsString {
    fn drop(&mut self) {
        // SAFETY: the string was created by `JSStringCreateWithUTF8CString` and is released exactly once, here.
        unsafe { JSStringRelease(self.0) };
    }
}
