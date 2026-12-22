//! Interface for making RowGlide the default program of its main formats.
//!
//! Associations belong to the operating system and differ completely between platforms,
//! so the application supplies the implementation and the UI only reports its outcome.

/// How far a request to become the default program got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DefaultAppOutcome {
    /// RowGlide now opens every requested format.
    Set,
    /// Only the user may change the choice; RowGlide is registered and can be picked on
    /// this system settings page.
    ChooseInSettings {
        /// URL of the settings page, opened like a web address.
        page: String,
    },
}

/// Why RowGlide could not become the default program.
#[derive(Debug, thiserror::Error)]
pub enum DefaultAppError {
    /// macOS associates files with application bundles, and this program is not in one.
    #[error("RowGlide is not running from an application bundle")]
    NotBundled,
    /// The system or the user refused these formats; the others were changed.
    #[error("the default app was not changed for {}", .0.join(", "))]
    Refused(Vec<&'static str>),
    /// A command-line tool the desktop provides is not installed.
    #[error("{0} is not installed")]
    MissingTool(&'static str),
    /// A desktop tool ran and failed.
    #[error("{program} failed: {detail}")]
    Tool {
        /// Name of the tool.
        program: &'static str,
        /// Its error output, or its exit status when it printed nothing.
        detail: String,
    },
    /// The user's data folder or the executable's path cannot be used.
    #[error("the location of RowGlide or of the user's data folder cannot be used")]
    Location,
    /// This operating system has no supported way to choose default programs.
    #[error("default apps are not supported on this system")]
    Unsupported,
    /// Registry or file access failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Makes the running program the default for Parquet, CSV and JSON Lines files.
pub trait DefaultApp: Send + Sync {
    /// Change the current user's default program for these formats, or prepare the
    /// choice where only the user can make it.
    ///
    /// Blocks on system calls and possibly on a system confirmation; call it off the GUI
    /// thread. There is no rollback: formats changed before a failure stay changed.
    ///
    /// # Errors
    ///
    /// Returns why some or all formats keep their previous default program.
    fn make_default(&self) -> Result<DefaultAppOutcome, DefaultAppError>;
}
