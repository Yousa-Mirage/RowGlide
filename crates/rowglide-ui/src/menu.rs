//! Application commands shared by the native macOS menu and the in-window menu bar.

use crate::i18n::Language;
use crate::i18n::tr;
use crate::theme::ThemePreference;
use gpui_kit::*;
use std::path::{Path, PathBuf};

/// Show the workspace's native multi-file picker.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct OpenFiles;

/// Show the workspace's native folder picker to open Parquet dataset folders.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct OpenFolder;

/// Reopen the exact path represented by a recent-file menu item.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct OpenRecent(
    /// Canonical source path passed to the shared asynchronous file opener.
    pub(crate) PathBuf,
);

/// Close the active file while leaving the application window open.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct CloseTab;

/// Select the application's light, dark, or system-following appearance policy.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct SetTheme(
    /// Appearance policy requested by the user.
    pub(crate) ThemePreference,
);

/// Select the interface language used by menus and translated controls.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct SetLanguage(
    /// Language selected by the user.
    pub(crate) Language,
);

/// Open the built-in SQL reference window.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
pub(crate) struct OpenSqlHelp;

/// Exit the entire application, including all open file tabs.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
struct Quit;

/// Open the RowGlide repository in the system's default browser.
#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = rowglide, no_json)]
struct OpenRepository;

/// Register application-wide menu actions and keyboard shortcuts.
pub(crate) fn init(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &OpenRepository, cx| cx.open_url("https://github.com/Yousa-Mirage/RowGlide"));
    let open_key = if cfg!(target_os = "macos") {
        "cmd-o"
    } else {
        "ctrl-o"
    };
    let folder_key = if cfg!(target_os = "macos") {
        "cmd-shift-o"
    } else {
        "ctrl-shift-o"
    };
    cx.bind_keys([
        KeyBinding::new(open_key, OpenFiles, Some("Rowglide")),
        KeyBinding::new(folder_key, OpenFolder, Some("Rowglide")),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    }
}

/// Publish the workspace's current file commands to the platform menu presenter.
pub(crate) fn refresh(paths: &[PathBuf], has_tabs: bool, cx: &mut App) {
    let recent = Menu::new(tr!("menu.recent"))
        .items(
            paths
                .iter()
                .take(5)
                .map(|path| MenuItem::action(recent_label(path), OpenRecent(path.clone()))),
        )
        .disabled(paths.is_empty());
    let selected = crate::theme::preference(cx);
    let selected_language = crate::i18n::language(cx);
    let themes = Menu::new(tr!("menu.theme")).items([
        MenuItem::action(tr!("menu.theme_group"), NoAction).disabled(true),
        MenuItem::action(tr!("menu.follow_system"), SetTheme(ThemePreference::System))
            .checked(selected == ThemePreference::System),
        MenuItem::action(tr!("menu.light"), SetTheme(ThemePreference::Light))
            .checked(selected == ThemePreference::Light),
        MenuItem::action(tr!("menu.dark"), SetTheme(ThemePreference::Dark))
            .checked(selected == ThemePreference::Dark),
        MenuItem::separator(),
        MenuItem::action(tr!("menu.language_group"), NoAction).disabled(true),
        MenuItem::action(tr!("menu.english"), SetLanguage(Language::English))
            .checked(selected_language == Language::English),
        MenuItem::action(tr!("menu.chinese"), SetLanguage(Language::Chinese))
            .checked(selected_language == Language::Chinese),
    ]);
    let percent = crate::zoom::percent_of(cx);
    let commands = [
        MenuItem::action(tr!("menu.zoom_level", percent = percent), NoAction).disabled(true),
        MenuItem::action(tr!("menu.zoom_in"), crate::zoom::ZoomIn)
            .disabled(crate::zoom::step(percent, true) == percent),
        MenuItem::action(tr!("menu.zoom_out"), crate::zoom::ZoomOut)
            .disabled(crate::zoom::step(percent, false) == percent),
        MenuItem::action(tr!("menu.actual_size"), crate::zoom::ResetZoom)
            .disabled(percent == crate::zoom::ACTUAL),
        MenuItem::separator(),
    ];
    // `Menu::items` replaces earlier items, so the presets join the commands first.
    let presets = crate::zoom::PRESETS.map(|level| {
        MenuItem::action(format!("{level}%"), crate::zoom::SetZoom(level)).checked(level == percent)
    });
    let view = Menu::new(tr!("menu.view")).items(commands.into_iter().chain(presets));
    let menus = [
        Menu::new(tr!("menu.file")).items([
            MenuItem::action(tr!("files.open"), OpenFiles),
            MenuItem::action(tr!("files.open_folder"), OpenFolder),
            MenuItem::submenu(recent),
            MenuItem::action(tr!("menu.close_tab"), CloseTab).disabled(!has_tabs),
            MenuItem::separator(),
            MenuItem::action(
                tr!("menu.make_default_app"),
                crate::default_app::MakeDefaultApp,
            ),
            MenuItem::separator(),
            MenuItem::action(tr!("menu.quit"), Quit),
        ]),
        view,
        themes,
        Menu::new(tr!("menu.help")).items([
            MenuItem::action(tr!("menu.sql_help"), OpenSqlHelp),
            MenuItem::action("GitHub", OpenRepository),
            MenuItem::separator(),
            MenuItem::action(tr!("menu.check_updates"), crate::updates::CheckForUpdates),
            MenuItem::action(
                tr!("menu.check_at_startup"),
                crate::updates::ToggleAutomaticCheck,
            )
            .checked(crate::updates::automatic(cx)),
        ]),
    ];

    if cfg!(target_os = "macos") {
        // AppKit uses the first submenu as the application menu; keep File in its own slot.
        cx.set_menus(std::iter::once(Menu::new("RowGlide")).chain(menus));
    } else {
        base::GlobalState::global_mut(cx)
            .set_app_menus(menus.into_iter().map(Menu::owned).collect());
    }
}

/// Identify a recent file by its name and parent directory in a compact menu label.
fn recent_label(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let parent = path.parent().map(|parent| parent.display().to_string());
    match parent {
        Some(parent) if !parent.is_empty() => format!("{name} — {parent}"),
        _ => name.into_owned(),
    }
}
