// The JavaScriptCore worker exists only on macOS (Apple's framework); the bin target is
// feature-gated, so on other platforms it must still compile — as a stub that says so.
#[cfg(target_os = "macos")]
fn main() {
    if let Err(error) = oc_codemode::jsc_worker::run_stdio() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("the JavaScriptCore Code Mode worker is only available on macOS");
    std::process::exit(1);
}
