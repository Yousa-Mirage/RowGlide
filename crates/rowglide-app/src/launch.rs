//! Command-line launch: resolve startup paths, report missing ones in the terminal, and
//! release the terminal by continuing in a background process.
//!
//! File inspection, dataset detection and format errors stay in the UI's background
//! opener; this module only turns what was typed into absolute paths and checks that
//! they exist when a terminal is there to show the result.

use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Turn one typed path into an absolute path without touching the filesystem.
///
/// A leading `~` component expands to `home`; other relative paths are joined to
/// `cwd`. Absolute paths are kept. Without the needed directory the path is returned
/// unchanged, and the backend later reports it. `..` and symlinks are left for the
/// backend's canonicalization, so a dataset folder keeps the name the user typed.
pub(super) fn resolve(path: &Path, cwd: Option<&Path>, home: Option<&Path>) -> PathBuf {
    if let (Ok(rest), Some(home)) = (path.strip_prefix("~"), home) {
        return home.join(rest);
    }
    match cwd {
        Some(cwd) if path.is_relative() => cwd.join(path),
        _ => path.to_path_buf(),
    }
}

/// Resolve every typed path against the process's current and home directories.
///
/// Order and duplicates are preserved; the opener reuses tabs for duplicates.
pub(super) fn resolve_all(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let cwd = std::env::current_dir().ok();
    let home = std::env::home_dir();
    paths
        .iter()
        .map(|path| resolve(path, cwd.as_deref(), home.as_deref()))
        .collect()
}

/// A typed path that does not exist or cannot be read, with the original spelling.
#[derive(Debug)]
pub(super) struct Missing {
    /// The path as the user typed it, shown in the terminal message.
    typed: PathBuf,
    /// Why its metadata could not be read, e.g. not found or permission denied.
    error: io::Error,
}

impl std::fmt::Display for Missing {
    /// Format as `rowglide: <typed path>: <reason>`, the usual terminal error style.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rowglide: {}: {}", self.typed.display(), self.error)
    }
}

/// Split resolved paths into those that exist and those that cannot be read.
///
/// `typed` and `resolved` are parallel lists from [`resolve_all`]. Only existence is
/// checked; whether a file or folder is a supported data source is decided by the
/// backend when the UI opens it. Blocks on one metadata call per path.
pub(super) fn existing(typed: &[PathBuf], resolved: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<Missing>) {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for (typed, path) in typed.iter().zip(resolved) {
        match std::fs::metadata(&path) {
            Ok(_) => found.push(path),
            Err(error) => missing.push(Missing {
                typed: typed.clone(),
                error,
            }),
        }
    }
    (found, missing)
}

/// Whether this process was started from an interactive terminal.
///
/// Processes started by Finder, `open`, a desktop launcher or a background relaunch
/// have no terminal on stdin or stderr, so they never relaunch again.
pub(super) fn from_terminal() -> bool {
    io::stdin().is_terminal() || io::stderr().is_terminal()
}

/// Whether a terminal launch should continue in a background process.
///
/// Only release builds on Unix do: Windows release builds use the GUI subsystem and
/// already return to the prompt, and debug builds stay in the foreground so `just dev`
/// keeps its logs.
pub(super) fn detaches() -> bool {
    cfg!(all(unix, not(debug_assertions)))
}

/// Start this executable again in its own process group with the resolved `files`,
/// detached from the terminal, and return once it has been spawned.
///
/// The child gets no terminal on stdin, stdout or stderr, so it opens the window
/// instead of relaunching; Ctrl-C and closing the terminal do not reach it. The
/// executable path is canonicalized so a symlinked `rowglide` command still starts the
/// binary inside the macOS app bundle. Fails if the executable cannot be found or
/// spawned; the caller then runs the UI in the foreground.
pub(super) fn relaunch(files: &[PathBuf]) -> io::Result<()> {
    let executable = std::env::current_exe()?.canonicalize()?;
    let mut command = Command::new(executable);
    command
        .arg("--")
        .args(files)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::{existing, resolve};
    use std::path::{Path, PathBuf};

    /// Relative paths join the working directory, `~` expands to home, and absolute
    /// paths, `~name` and paths without the needed directory stay as typed.
    /// Unix-only because the fixture paths are not absolute on Windows.
    #[cfg(unix)]
    #[test]
    fn typed_paths_resolve_without_io() {
        let cwd = Path::new("/work/data");
        let home = Path::new("/home/me");
        let cases = [
            ("a.parquet", "/work/data/a.parquet"),
            ("../b.csv", "/work/data/../b.csv"),
            ("./sales", "/work/data/./sales"),
            ("~", "/home/me"),
            ("~/x/y.parquet", "/home/me/x/y.parquet"),
            ("~other/z.parquet", "/work/data/~other/z.parquet"),
            ("/abs/c.parquet", "/abs/c.parquet"),
        ];
        for (typed, expected) in cases {
            assert_eq!(
                resolve(Path::new(typed), Some(cwd), Some(home)),
                PathBuf::from(expected),
                "{typed}"
            );
        }
        assert_eq!(
            resolve(Path::new("a.parquet"), None, None),
            PathBuf::from("a.parquet")
        );
        assert_eq!(
            resolve(Path::new("~/a.parquet"), Some(cwd), None),
            PathBuf::from("/work/data/~/a.parquet")
        );
    }

    /// Existing files and folders are kept in order; missing paths are reported with
    /// the spelling the user typed.
    #[test]
    fn missing_paths_are_reported_and_others_kept() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("a.parquet");
        std::fs::write(&file, b"")?;
        let folder = root.path().join("dataset");
        std::fs::create_dir(&folder)?;
        let typed = ["a.parquet", "missing.parquet", "dataset"].map(PathBuf::from);
        let resolved = typed
            .iter()
            .map(|path| resolve(path, Some(root.path()), None))
            .collect();

        let (found, missing) = existing(&typed, resolved);
        assert_eq!(found, vec![file, folder]);
        assert_eq!(missing.len(), 1);
        let message = missing[0].to_string();
        assert!(
            message.starts_with("rowglide: missing.parquet: "),
            "{message}"
        );
        Ok(())
    }
}
