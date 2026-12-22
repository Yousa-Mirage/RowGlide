//! Native GPUI presentation and interaction for an injected query backend.
//!
//! `run` is the public launch boundary. Workspace, table and cell implementation
//! modules stay private; concrete engine selection belongs to `rowglide-app`.

rust_i18n::i18n!("locales", fallback = "en");

mod cells;
mod clipboard;
mod default_app;
mod i18n;
mod menu;
mod opened;
mod preferences;
mod sql_completion;
mod sql_help;
mod table;
mod theme;
mod updates;
mod workspace;
mod zoom;

use gpui_kit::*;
use std::{path::PathBuf, sync::Arc};

/// Initialize GPUI Kit with the supplied backend and application-wide SQL result store.
///
/// Theme, language, zoom, remembered column choices and recent files persist only through
/// the injected `preferences`; this crate never resolves platform directories itself.
///
/// Selects Chinese or English from the system language, synchronizes GPUI Kit,
/// follows the window's system light/dark appearance, creates the workspace and
/// quits when the last window closes. The caller selects and constructs the
/// backend; this layer depends only on its shared interface. Invoke from the
/// application's main thread. Window creation failures are printed to stderr
/// before quitting. Startup files are inspected after controls are created using
/// the same background path as the file picker; an empty list leaves the normal
/// initial view unchanged.
///
/// Files the operating system asks to open later (on macOS, documents opened from
/// Finder, whether or not that launched the app) go through the same opener as
/// startup paths and bring the window to the front.
///
/// `releases` answers the Help menu's update check; when the user enabled the startup
/// check, it is also asked once after the window opens. Its outcome only offers the
/// release page; nothing is downloaded.
///
/// `default_app` carries out the File menu's command that makes RowGlide the default
/// program for its main formats; it is used only when the user picks that command.
pub fn run(
    backend: Arc<dyn rowglide_core::Backend>,
    results: Arc<rowglide_core::ResultStore>,
    preferences: Arc<rowglide_core::Preferences>,
    releases: Arc<dyn rowglide_core::ReleaseFeed>,
    default_app: Arc<dyn rowglide_core::DefaultApp>,
    files: Vec<PathBuf>,
) {
    let (opened, requests) = opened::queue();
    let app = application().with_assets(assets::Assets);
    app.on_open_urls(move |urls| {
        let paths = opened::file_paths(&urls);
        if !paths.is_empty() {
            // Fails only once the workspace has closed and the app is quitting.
            let _ = opened.try_send(paths);
        }
    });
    app.run(move |cx| {
        // Install the store, then load the persisted language before creating controls.
        let recent = preferences.recent_files().map(Arc::new);
        preferences::install(preferences, cx);
        i18n::initialize(cx);
        updates::init(releases, cx);
        default_app::init(default_app, cx);
        init(cx);
        workspace::init(cx);
        menu::init(cx);
        theme::initialize(cx);
        zoom::init(cx);

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(820.)),
                cx,
            ))),
            window_min_size: Some(size(px(920.), px(600.))),
            titlebar: Some(TitlebarOptions {
                title: Some("RowGlide".into()),
                ..Default::default()
            }),
            ..Default::default()
        };

        // GPUI opens the window on a later turn of the event loop; dropping the
        // returned task would cancel it, so a detached task waits for the outcome.
        let opening = open_window(options, cx, move |window, cx| {
            // Apply the OS appearance before constructing the view so the first
            // frame already uses the correct light or dark palette.
            theme::sync_selected_theme(window, cx);
            let view = cx.new(|cx| {
                let mut workspace =
                    workspace::Workspace::new(backend, results, files, recent, window, cx);
                workspace.follow_open_requests(requests, window, cx);
                workspace
            });
            if updates::automatic(cx) {
                updates::check(false, window, cx);
            }
            view
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opening.await {
                eprintln!("{}", i18n::tr!("errors.open_window", error = error));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();

        cx.activate(true);
    });
}
