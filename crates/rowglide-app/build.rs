//! Supply the native application name when running without a macOS bundle.

use std::{env, path::PathBuf};

/// Embed bundle metadata in the standalone Mach-O binary used by Cargo and just.
fn main() -> Result<(), env::VarError> {
    println!("cargo:rerun-if-changed=Info.plist");
    if env::var("CARGO_CFG_TARGET_OS")? == "macos" {
        let plist = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("Info.plist");
        for argument in ["-sectcreate", "__TEXT", "__info_plist"] {
            println!("cargo:rustc-link-arg-bin=rowglide=-Xlinker");
            println!("cargo:rustc-link-arg-bin=rowglide={argument}");
        }
        println!("cargo:rustc-link-arg-bin=rowglide=-Xlinker");
        println!("cargo:rustc-link-arg-bin=rowglide={}", plist.display());
    }
    Ok(())
}
