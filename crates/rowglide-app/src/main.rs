//! Application entry point and concrete backend composition.
//!
//! The executable chooses the query engine and delegates native presentation to
//! `rowglide-ui`. Shared models and backend behavior live in `rowglide-core`.

// Windows release builds use the GUI subsystem so launching the app opens no console
// window; such builds also have no console for `--help`, `--version` and argument
// errors. Debug builds keep the console for diagnostics. Other platforms ignore it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod arguments;
#[cfg(any(windows, test))]
mod associations;
mod config;
mod default_app;
mod launch;

use rowglide_core::{
    DuckDbBackend, GitHubReleases, Preferences, QueryError, ResultStore, cleanup_temporary_storage,
    cleanup_update_leftovers,
};
use std::sync::Arc;

/// Fatal startup failure reported before the GUI opens.
///
/// Configuration and result-store failures remain separately typed so the process
/// exit message preserves the original cause instead of a flattened query error.
#[derive(Debug, thiserror::Error)]
enum StartupError {
    /// An environment override for result-cache budgets was malformed.
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    /// The shared SQL result store rejected its budgets or could not start.
    #[error(transparent)]
    Results(#[from] QueryError),
}

/// Construct the local-file DuckDB backend and start the native UI on the main thread.
///
/// The UI's update check reads RowGlide's GitHub releases; it contacts the network
/// only when the user checks from the Help menu or enabled the startup check.
///
/// Backend selection happens here so the UI can also be launched with another
/// implementation of the same contract, such as the deterministic mock backend.
/// Startup cache recovery runs in the background and preserves other live instances;
/// on Windows, release builds also register their file types for the current user there.
/// Parse startup paths first so help, version and argument errors do not initialize
/// the backend or GUI. Typed paths are resolved against the current and home
/// directories. From a terminal, missing paths are reported on stderr and skipped
/// (exit status 1 without a window when none remain), and Unix release builds continue
/// in a detached background process so the prompt returns. Format checks, dataset
/// folders and loading belong to the UI's background opener.
fn main() -> Result<(), StartupError> {
    let typed = match arguments::files(std::env::args_os()) {
        Ok(files) => files,
        Err(exit) if exit.status.is_ok() => {
            println!("{}", exit.output);
            return Ok(());
        }
        Err(exit) => {
            eprintln!("{}", exit.output);
            std::process::exit(2);
        }
    };
    let mut files = launch::resolve_all(typed.clone());
    if launch::from_terminal() {
        let (found, missing) = launch::existing(&typed, files);
        for problem in &missing {
            eprintln!("{problem}");
        }
        if found.is_empty() && !missing.is_empty() {
            std::process::exit(1);
        }
        files = found;
        if launch::detaches() {
            match launch::relaunch(&files) {
                Ok(()) => std::process::exit(i32::from(!missing.is_empty())),
                Err(error) => eprintln!("rowglide: cannot start in the background: {error}"),
            }
        }
    }
    let limits = config::limits()?;
    let results = ResultStore::new(limits.cache)?;
    if let Err(error) = std::thread::Builder::new()
        .name("cache-recovery".into())
        .spawn(|| {
            if let Err(error) = cleanup_temporary_storage() {
                eprintln!("Cannot reclaim temporary cache: {error}");
            }
            cleanup_update_leftovers();
            // A development build must not replace the installed release's commands.
            #[cfg(all(windows, not(debug_assertions)))]
            if let Err(error) = associations::register() {
                eprintln!("Cannot register file types: {error}");
            }
        })
    {
        eprintln!("Cannot start temporary cache recovery: {error}");
    }
    rowglide_ui::run(
        Arc::new(DuckDbBackend::new(limits.engine, results.disk_quota())),
        results,
        Arc::new(Preferences::for_user()),
        Arc::new(GitHubReleases::default()),
        Arc::new(default_app::SystemDefaultApp),
        files,
    );
    Ok(())
}
