fn main() {
    if let Err(error) = oc_codemode::jsc_worker::run_stdio() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
