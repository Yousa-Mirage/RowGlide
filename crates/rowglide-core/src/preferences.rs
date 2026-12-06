//! Single owner of every persisted user preference location.
//!
//! The application resolves locations once and injects this value; nothing else looks
//! up platform directories. Small settings are replaced atomically so a crash never
//! leaves a truncated file. No query data, schemas or results are persisted here.

use crate::RecentFiles;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

/// Largest small-setting file read back; larger files are treated as invalid.
const MAX_SETTING_BYTES: u64 = 4096;

/// A small text setting stored as one file in the configuration directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    /// Interface language locale identifier.
    Language,
    /// Light, dark or system appearance policy.
    Theme,
    /// Interface zoom level in percent, such as `110`.
    Zoom,
    /// Whether to look for a newer release at startup: `on`, otherwise off.
    UpdateCheck,
}

impl Setting {
    /// File name of this setting inside the configuration directory.
    const fn file_name(self) -> &'static str {
        match self {
            Self::Language => "language",
            Self::Theme => "theme-mode",
            Self::Zoom => "zoom",
            Self::UpdateCheck => "check-updates",
        }
    }
}

/// Resolved preference locations; `None` disables persistence for that category.
///
/// Settings and per-file column choices live in the configuration directory; the
/// recent-file history lives in the local data directory. Both are application-specific
/// subdirectories. A disabled store reads nothing and silently skips writes.
#[derive(Clone, Debug, Default)]
pub struct Preferences {
    /// Application configuration directory for settings and column choices.
    config: Option<PathBuf>,
    /// Application local-data directory for recent-file history.
    data: Option<PathBuf>,
}

impl Preferences {
    /// Resolve the platform's per-user locations without touching the filesystem.
    /// A missing platform directory disables only the affected category.
    pub fn for_user() -> Self {
        Self {
            config: dirs::config_dir().map(|dir| dir.join("rowglide")),
            data: dirs::data_local_dir().map(|dir| dir.join("rowglide")),
        }
    }

    /// Keep every category under one explicit directory, for isolated tests and tools.
    pub fn at(root: PathBuf) -> Self {
        Self {
            config: Some(root.clone()),
            data: Some(root),
        }
    }

    /// A store that persists nothing, for headless and test sessions.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// Read a small setting; missing, oversized or unreadable files yield `None`.
    /// Blocking but bounded to a few kilobytes.
    pub fn read(&self, setting: Setting) -> Option<String> {
        let path = self.config.as_ref()?.join(setting.file_name());
        let file = fs::File::open(path).ok()?;
        let mut text = String::new();
        file.take(MAX_SETTING_BYTES + 1)
            .read_to_string(&mut text)
            .ok()?;
        (text.len() as u64 <= MAX_SETTING_BYTES).then(|| text.trim().to_owned())
    }

    /// Atomically replace a small setting. Disabled stores succeed without writing.
    ///
    /// # Errors
    ///
    /// Returns directory creation, write or atomic-replacement failures.
    pub fn write(&self, setting: Setting, value: &str) -> io::Result<()> {
        let Some(config) = &self.config else {
            return Ok(());
        };
        write_atomically(&config.join(setting.file_name()), value.as_bytes())
    }

    /// JSON document holding remembered column choices, or `None` when disabled.
    pub fn column_selections(&self) -> Option<PathBuf> {
        Some(self.config.as_ref()?.join("column-selections.json"))
    }

    /// Lazy recent-file history, or `None` when the data directory is unavailable.
    pub fn recent_files(&self) -> Option<RecentFiles> {
        Some(RecentFiles::at(
            self.data.as_ref()?.join("recent-files.json"),
        ))
    }
}

/// Write `bytes` to a sibling temporary file and atomically move it over `path`.
///
/// # Errors
///
/// Returns parent-directory, write or replacement failures; on failure the previous
/// file, if any, is left intact.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Preference path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Preferences, Setting};

    /// Settings round-trip under one root, and a disabled store neither reads nor writes.
    #[test]
    fn settings_round_trip_and_disable() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let preferences = Preferences::at(directory.path().join("prefs"));
        assert_eq!(preferences.read(Setting::Theme), None);
        preferences.write(Setting::Theme, "dark")?;
        preferences.write(Setting::Language, " zh-CN\n")?;
        assert_eq!(preferences.read(Setting::Theme).as_deref(), Some("dark"));
        assert_eq!(
            preferences.read(Setting::Language).as_deref(),
            Some("zh-CN")
        );
        assert!(
            preferences
                .column_selections()
                .is_some_and(|path| path.starts_with(directory.path()))
        );
        std::fs::write(directory.path().join("prefs/theme-mode"), "x".repeat(8192))?;
        assert_eq!(preferences.read(Setting::Theme), None);

        let disabled = Preferences::disabled();
        disabled.write(Setting::Theme, "light")?;
        assert_eq!(disabled.read(Setting::Theme), None);
        assert!(disabled.column_selections().is_none());
        assert!(disabled.recent_files().is_none());
        Ok(())
    }
}
