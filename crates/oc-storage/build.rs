use std::fmt::Write;

fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/sql");
    let ids = std::fs::read_to_string(root.join("migration_ids.txt"))
        .expect("assets/sql/migration_ids.txt must be readable at build time");
    let mut out = String::from("pub const MIGRATIONS: &[(&str, &str)] = &[\n");
    for id in ids.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let file = root.join("migration").join(format!("{id}.sql"));
        writeln!(
            out,
            "    ({id:?}, include_str!({:?})),",
            file.canonicalize()
                .expect("every id in migration_ids.txt must have a migration/<id>.sql file")
                .display()
                .to_string()
        )
        .expect("writing to a String cannot fail");
    }
    out.push_str("];\n");
    std::fs::write(
        std::path::Path::new(
            &std::env::var("OUT_DIR").expect("cargo sets OUT_DIR for build scripts"),
        )
        .join("migrations.rs"),
        out,
    )
    .expect("OUT_DIR must be writable");
    println!("cargo:rerun-if-changed=../../assets/sql");
}
