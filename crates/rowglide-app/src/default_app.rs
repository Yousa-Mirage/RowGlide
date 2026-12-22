//! Making RowGlide the default program for Parquet, CSV and JSON Lines files.
//!
//! macOS and Linux let a program change the current user's defaults. Windows reserves
//! that choice for the user, so there RowGlide registers itself and names the settings
//! page where it can be picked.

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

use rowglide_core::{DefaultApp, DefaultAppError, DefaultAppOutcome};

/// The running operating system's default-program settings.
pub(super) struct SystemDefaultApp;

impl DefaultApp for SystemDefaultApp {
    /// Hand the formats to the running executable using the platform's own mechanism.
    /// Blocks; see the trait for the error contract.
    fn make_default(&self) -> Result<DefaultAppOutcome, DefaultAppError> {
        #[cfg(target_os = "macos")]
        return macos::make_default().map(|()| DefaultAppOutcome::Set);
        #[cfg(target_os = "linux")]
        return linux::make_default().map(|()| DefaultAppOutcome::Set);
        #[cfg(windows)]
        {
            crate::associations::register()?;
            Ok(DefaultAppOutcome::ChooseInSettings {
                page: crate::associations::SETTINGS_PAGE.to_owned(),
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        Err(DefaultAppError::Unsupported)
    }
}
