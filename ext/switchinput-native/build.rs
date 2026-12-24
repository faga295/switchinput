use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=SWITCHINPUT_HOST_BIN");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
    let generated_path = out_dir.join("embedded_host.rs");

    let contents = match env::var_os("SWITCHINPUT_HOST_BIN") {
        Some(raw) if !raw.is_empty() => {
            let candidate = PathBuf::from(&raw);
            if !candidate.is_file() {
                panic!(
                    "SWITCHINPUT_HOST_BIN points to a missing file: {}",
                    candidate.display()
                );
            }
            let canonical = fs::canonicalize(&candidate).unwrap_or(candidate);
            println!("cargo:rerun-if-changed={}", canonical.display());
            let path_literal = canonical.to_string_lossy();
            format!(
                "pub const EMBEDDED_HOST_BYTES: &[u8] = include_bytes!({path_literal:?});\n"
            )
        }
        _ => "pub const EMBEDDED_HOST_BYTES: &[u8] = &[];\n".to_owned(),
    };

    fs::write(&generated_path, contents).unwrap_or_else(|err| {
        panic!(
            "Failed to write generated file {}: {err}",
            generated_path.display()
        )
    });
}
