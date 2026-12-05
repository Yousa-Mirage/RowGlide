//! Embed native application metadata: the macOS Info.plist for unbundled runs and
//! the Windows icon resource.

use std::{env, error::Error, path::PathBuf};

/// Embed bundle metadata in the standalone Mach-O binary used by Cargo and just, and
/// compile `rowglide.rc` into the Windows executable so windows, the taskbar and
/// Explorer show the application icon.
///
/// # Errors
///
/// Fails when Cargo's build environment is missing or, for Windows targets, when the
/// resource compiler is unavailable or rejects the resource file, so a release never
/// silently ships without its icon.
fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=Info.plist");
    println!("cargo:rerun-if-changed=rowglide.rc");
    println!("cargo:rerun-if-changed=../../assets/icons/rowglide.ico");
    match env::var("CARGO_CFG_TARGET_OS")?.as_str() {
        "macos" => {
            let plist = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("Info.plist");
            for argument in ["-sectcreate", "__TEXT", "__info_plist"] {
                println!("cargo:rustc-link-arg-bin=rowglide=-Xlinker");
                println!("cargo:rustc-link-arg-bin=rowglide={argument}");
            }
            println!("cargo:rustc-link-arg-bin=rowglide=-Xlinker");
            println!("cargo:rustc-link-arg-bin=rowglide={}", plist.display());
        }
        "windows" => {
            embed_resource::compile_for("rowglide.rc", ["rowglide"], embed_resource::NONE)
                .manifest_required()?;
        }
        _ => {}
    }
    Ok(())
}
