//! Default programs on Linux desktops, following the freedesktop.org specifications.
//!
//! The Linux release is an archive without an installer, so the desktop knows neither
//! the program nor, usually, the Parquet and JSON Lines types. Both are described in the
//! user's data folder before `xdg-mime` records RowGlide as their default.

/// Name of the desktop entry, which identifies RowGlide to `xdg-mime`.
const DESKTOP_FILE: &str = "dev.rowglide.app.desktop";

/// MIME types of Parquet, CSV and JSON Lines files.
const MIME_TYPES: [&str; 3] = [
    "application/vnd.apache.parquet",
    "text/csv",
    "application/jsonl",
];

/// Shared MIME-info package declaring the types desktops often lack. The weight exceeds
/// the default of 50, so these names win if the system maps the extensions elsewhere.
const MIME_PACKAGE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/vnd.apache.parquet">
    <comment>Apache Parquet file</comment>
    <glob pattern="*.parquet" weight="80"/>
    <glob pattern="*.pq" weight="80"/>
  </mime-type>
  <mime-type type="application/jsonl">
    <comment>JSON Lines file</comment>
    <sub-class-of type="text/plain"/>
    <glob pattern="*.jsonl" weight="80"/>
    <glob pattern="*.ndjson" weight="80"/>
  </mime-type>
</mime-info>
"#;

/// Desktop entry starting the executable at `path` with the opened files.
///
/// `path` is quoted for the `Exec` key: reserved characters are escaped inside double
/// quotes, backslashes once more for the string value, and `%` is doubled because it
/// introduces field codes.
fn desktop_entry(path: &str) -> String {
    let mut program = String::new();
    for character in path.chars() {
        match character {
            '\\' => program.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                program.push_str(r"\\");
                program.push(character);
            }
            '%' => program.push_str("%%"),
            _ => program.push(character),
        }
    }
    format!(
        "[Desktop Entry]\nType=Application\nName=RowGlide\n\
         Comment=Browse Parquet, CSV and JSON Lines files\n\
         Exec=\"{program}\" %F\nIcon=dev.rowglide.app\nTerminal=false\n\
         Categories=Office;Database;\nMimeType={};\n",
        MIME_TYPES.join(";")
    )
}

/// Describe the running executable and its file types in the user's data folder, then
/// make it their default program. Runs the desktop's command-line tools and waits.
///
/// # Errors
///
/// Returns `Location` when the executable's path is not usable text or no data folder
/// exists, `MissingTool` or `Tool` for the desktop tools, and file failures. Files
/// already written are kept; repeating the command replaces them.
#[cfg(target_os = "linux")]
pub(super) fn make_default() -> Result<(), rowglide_core::DefaultAppError> {
    use rowglide_core::DefaultAppError;
    use std::{ffi::OsStr, fs};

    let executable = std::env::current_exe()?;
    let path = executable
        .to_str()
        .filter(|path| !path.contains(char::is_control))
        .ok_or(DefaultAppError::Location)?;
    let data = dirs::data_dir().ok_or(DefaultAppError::Location)?;
    let mime = data.join("mime");
    for (folder, name, content) in [
        (
            data.join("icons/hicolor/scalable/apps"),
            "dev.rowglide.app.svg",
            include_str!("../../../../assets/logo/rowglide.svg"),
        ),
        (mime.join("packages"), "dev.rowglide.app.xml", MIME_PACKAGE),
        (
            data.join("applications"),
            DESKTOP_FILE,
            &desktop_entry(path),
        ),
    ] {
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(name), content)?;
    }
    run("update-mime-database", &[mime.as_os_str()])?;
    let mut arguments = vec!["default", DESKTOP_FILE];
    arguments.extend(MIME_TYPES);
    let arguments: Vec<&OsStr> = arguments.into_iter().map(OsStr::new).collect();
    run("xdg-mime", &arguments)
}

/// Run a desktop tool to completion.
///
/// # Errors
///
/// Returns `MissingTool` when `program` is not installed, `Tool` with its error output
/// when it exits unsuccessfully, and other start failures.
#[cfg(target_os = "linux")]
fn run(
    program: &'static str,
    arguments: &[&std::ffi::OsStr],
) -> Result<(), rowglide_core::DefaultAppError> {
    use rowglide_core::DefaultAppError;
    use std::{io::ErrorKind, process::Command};

    let output = Command::new(program)
        .args(arguments)
        .output()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => DefaultAppError::MissingTool(program),
            _ => DefaultAppError::Io(error),
        })?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(DefaultAppError::Tool {
        program,
        detail: if detail.is_empty() {
            output.status.to_string()
        } else {
            detail
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{DESKTOP_FILE, MIME_PACKAGE, MIME_TYPES, desktop_entry};

    /// The entry quotes unusual paths as the specification requires and lists each type;
    /// the types desktops lack are declared with their extensions.
    #[test]
    fn desktop_files_describe_the_program_and_types() {
        assert!(DESKTOP_FILE.ends_with(".desktop"));
        let entry = desktop_entry(r#"/opt/Row Glide/100%/a"b$c\d/rowglide"#);
        assert!(
            entry.contains(r#"Exec="/opt/Row Glide/100%%/a\\"b\\$c\\\\d/rowglide" %F"#),
            "{entry}"
        );
        for mime in MIME_TYPES {
            assert!(entry.contains(&format!("{mime};")), "{mime}");
        }
        for pattern in ["*.parquet", "*.pq", "*.jsonl", "*.ndjson"] {
            assert!(MIME_PACKAGE.contains(pattern), "{pattern}");
        }
    }
}
