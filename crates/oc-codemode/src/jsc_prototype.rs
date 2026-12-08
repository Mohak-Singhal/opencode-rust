use std::ffi::CString;
use std::ptr;

use objc2_javascript_core::{
    JSContextRef, JSEvaluateScript, JSGlobalContextCreate, JSGlobalContextRef,
    JSGlobalContextRelease, JSStringCreateWithUTF8CString, JSStringGetMaximumUTF8CStringSize,
    JSStringGetUTF8CString, JSStringRef, JSStringRelease, JSValueCreateJSONString, JSValueRef,
};
use serde_json::Value;

pub struct Runtime {
    context: JSGlobalContextRef,
}

impl Runtime {
    pub fn new() -> Result<Self, String> {
        let context = unsafe { JSGlobalContextCreate(ptr::null_mut()) };
        if context.is_null() {
            return Err("JavaScriptCore could not create a global context.".into());
        }
        Ok(Self { context })
    }

    pub fn evaluate_json(&self, code: &str) -> Result<Value, String> {
        let wrapped = format!("(() => {{\n{code}\n}})()");
        let script = JsString::new(&wrapped)?;
        let mut exception = ptr::null();
        let value = unsafe {
            JSEvaluateScript(
                self.context as JSContextRef,
                script.0,
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                &mut exception,
            )
        };
        if !exception.is_null() {
            return Err(self
                .stringify(exception)
                .unwrap_or_else(|_| "JavaScriptCore raised an exception.".into()));
        }
        if value.is_null() {
            return Err("JavaScriptCore returned no value.".into());
        }
        let serialized = self.stringify(value)?;
        serde_json::from_str(&serialized).map_err(|error| error.to_string())
    }

    fn stringify(&self, value: JSValueRef) -> Result<String, String> {
        let mut exception = ptr::null();
        let string = unsafe {
            JSValueCreateJSONString(self.context as JSContextRef, value, 0, &mut exception)
        };
        if !exception.is_null() || string.is_null() {
            return Err("JavaScriptCore could not serialize the result.".into());
        }
        let string = JsString(string);
        let capacity = unsafe { JSStringGetMaximumUTF8CStringSize(string.0) };
        let mut bytes = vec![0u8; capacity];
        let written =
            unsafe { JSStringGetUTF8CString(string.0, bytes.as_mut_ptr().cast(), bytes.len()) };
        if written == 0 {
            return Err("JavaScriptCore could not encode the result as UTF-8.".into());
        }
        bytes.truncate(written - 1);
        String::from_utf8(bytes).map_err(|error| error.to_string())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { JSGlobalContextRelease(self.context) };
    }
}

struct JsString(JSStringRef);

impl JsString {
    fn new(value: &str) -> Result<Self, String> {
        let value = CString::new(value).map_err(|error| error.to_string())?;
        let string = unsafe { JSStringCreateWithUTF8CString(value.as_ptr()) };
        if string.is_null() {
            return Err("JavaScriptCore could not allocate a script string.".into());
        }
        Ok(Self(string))
    }
}

impl Drop for JsString {
    fn drop(&mut self) {
        unsafe { JSStringRelease(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::Runtime;

    #[test]
    fn evaluates_a_wrapped_program_and_returns_json() {
        let runtime = Runtime::new().unwrap();
        assert_eq!(runtime.evaluate_json("return 2 + 2;").unwrap(), 4);
    }

    #[test]
    fn returns_javascript_exceptions_as_errors() {
        let runtime = Runtime::new().unwrap();
        assert!(
            runtime
                .evaluate_json("throw new Error('jsc-prototype-test');")
                .is_err()
        );
    }
}
