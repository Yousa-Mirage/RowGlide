//! System-driven light/dark appearance for the Rowglide window.

use gpui_kit::component::Theme;
use gpui_kit::{App, Subscription, Window};
use std::fs;
use std::path::PathBuf;

/// User-selected policy for choosing the active light or dark appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemePreference {
    /// Follow the operating system appearance for the current window.
    #[default]
    System,
    /// Always use the light palette.
    Light,
    /// Always use the dark palette.
    Dark,
}

/// Application-global theme preference shared by menus and appearance observers.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ThemeSettings {
    /// The persisted user policy currently in effect.
    pub(crate) preference: ThemePreference,
}

impl gpui_kit::Global for ThemeSettings {}

fn settings_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("rowglide").join("theme-mode"))
}

/// Load the saved theme policy, falling back to system following when absent or invalid.
pub(crate) fn initialize(cx: &mut App) {
    let preference = settings_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|value| match value.trim() {
            "light" => ThemePreference::Light,
            "dark" => ThemePreference::Dark,
            _ => ThemePreference::System,
        })
        .unwrap_or_default();
    cx.set_global(ThemeSettings { preference });
}

/// Return the currently selected theme policy, defaulting safely for headless callers.
pub(crate) fn preference(cx: &App) -> ThemePreference {
    cx.try_global::<ThemeSettings>()
        .map(|settings| settings.preference)
        .unwrap_or_default()
}

/// Persist a theme policy and update the application-global value.
pub(crate) fn set_preference(preference: ThemePreference, cx: &mut App) {
    cx.set_global(ThemeSettings { preference });
    if let Some(path) = settings_path() {
        if let Some(parent) = path.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            eprintln!("failed to create theme settings directory: {error}");
            return;
        }
        if let Err(error) = fs::write(path, preference.as_str()) {
            eprintln!("failed to persist theme preference: {error}");
        }
    }
}

impl ThemePreference {
    /// Return the stable on-disk representation of this preference.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// Apply the current system appearance of `window` to GPUI Kit's global theme.
///
/// Uses the window's appearance rather than the application-wide snapshot because
/// GPUI recommends the window value on Linux. Loading the matching light or dark
/// theme also refreshes the Base scrollbar and resize-handle projection and every
/// open window; no separate view notification is required.
///
/// GPUI Kit 0.9.1's default dark table header is too dim on the table background.
/// Dark mode therefore uses the muted surface plus the normal foreground for the
/// header; light mode keeps the upstream palette.
pub(crate) fn sync_system_theme(window: &mut Window, cx: &mut App) {
    Theme::sync_system_appearance(Some(window), cx);
    if Theme::global(cx).is_dark() {
        Theme::update(cx, |theme| {
            theme.table_head = theme.muted;
            theme.table_head_foreground = theme.foreground;
        });
    }
}

/// Apply the selected policy to the active window and global GPUI Kit theme.
pub(crate) fn sync_selected_theme(window: &mut Window, cx: &mut App) {
    match preference(cx) {
        ThemePreference::System => sync_system_theme(window, cx),
        ThemePreference::Light => {
            Theme::change(gpui_kit::component::ThemeMode::Light, Some(window), cx);
            refresh_table_tokens(cx);
        }
        ThemePreference::Dark => {
            Theme::change(gpui_kit::component::ThemeMode::Dark, Some(window), cx);
            refresh_table_tokens(cx);
        }
    }
}

fn refresh_table_tokens(cx: &mut App) {
    if Theme::global(cx).is_dark() {
        Theme::update(cx, |theme| {
            theme.table_head = theme.muted;
            theme.table_head_foreground = theme.foreground;
        });
    }
}

/// Observe future system appearance changes for `window`.
///
/// The caller must retain the returned subscription for as long as the window's
/// view should follow the system. The callback reapplies the global theme and does
/// not retain the window or view; dropping the subscription stops future updates.
pub(crate) fn observe_system_theme(window: &mut Window) -> Subscription {
    window.observe_window_appearance(|window, cx| {
        if preference(cx) == ThemePreference::System {
            sync_system_theme(window, cx);
        }
    })
}

#[cfg(test)]
mod tests {
    use gpui_kit::WindowAppearance;
    use gpui_kit::component::ThemeMode;

    /// Vibrant macOS appearances must follow their base light or dark mode.
    #[test]
    fn vibrant_appearances_map_to_base_modes() {
        assert_eq!(ThemeMode::from(WindowAppearance::Light), ThemeMode::Light);
        assert_eq!(
            ThemeMode::from(WindowAppearance::VibrantLight),
            ThemeMode::Light
        );
        assert_eq!(ThemeMode::from(WindowAppearance::Dark), ThemeMode::Dark);
        assert_eq!(
            ThemeMode::from(WindowAppearance::VibrantDark),
            ThemeMode::Dark
        );
    }
}
