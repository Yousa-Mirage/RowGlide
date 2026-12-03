//! Access to the preference store injected by the application entry point.

use gpui_kit::{App, Global};
use rowglide_core::Preferences;
use std::sync::Arc;

/// Application-global handle to the injected preference store.
struct StoredPreferences(Arc<Preferences>);

impl Global for StoredPreferences {}

/// Install the store before any setting is read; later calls replace it.
pub(crate) fn install(preferences: Arc<Preferences>, cx: &mut App) {
    cx.set_global(StoredPreferences(preferences));
}

/// Return the injected store, or a disabled one in headless sessions without `install`.
/// Tests therefore never read or write the real user configuration.
pub(crate) fn get(cx: &App) -> Arc<Preferences> {
    cx.try_global::<StoredPreferences>().map_or_else(
        || Arc::new(Preferences::disabled()),
        |stored| stored.0.clone(),
    )
}
