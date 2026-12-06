//! Records the compilation target so the updater can pick the matching release file.

/// Expose Cargo's target triple as `ROWGLIDE_TARGET` to the crate's code.
fn main() {
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=ROWGLIDE_TARGET={target}");
    println!("cargo:rerun-if-env-changed=TARGET");
}
