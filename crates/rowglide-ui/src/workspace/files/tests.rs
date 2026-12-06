//! Native file-drop dispatch tests using a deterministic backend registry.

use super::super::Workspace;
use gpui_kit::test::{TestAppContextExt, TestWindowExt};
use gpui_kit::{
    AnyWindowHandle, AppContext, Entity, ExternalPaths, FileDropEvent, Focusable, InputEvent,
    TestAppContext, WindowOptions,
};
use rowglide_core::{
    Backend, BatchCursor, BrowseQuery, CacheLimits, Cancellation, MockBackend, Query, QueryError,
    ResultStore, Source,
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

/// Records attempted paths and exposes successful registrations without filesystem access.
#[derive(Default)]
struct OpeningBackend {
    /// Registered fixture sources, identified by their original path.
    files: Mutex<Vec<(PathBuf, Source)>>,
    /// Calls that passed cancellation, used to distinguish hovering from submitting.
    calls: Mutex<Vec<PathBuf>>,
}

impl Backend for OpeningBackend {
    /// Return a snapshot of fixture registrations, recovering poisoned test-only storage.
    fn sources(&self) -> Vec<Source> {
        self.files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(_, source)| source.clone())
            .collect()
    }

    /// Report two fixed columns; the workspace decides when to ask for a choice.
    fn columns(&self, _: &Path, _: &Cancellation) -> Result<Vec<String>, QueryError> {
        Ok(vec!["id".into(), "city".into()])
    }

    /// Accept only the subset selected by the headless interaction test.
    fn open_columns(
        &self,
        path: &Path,
        names: Vec<String>,
        cancel: Cancellation,
    ) -> Result<Source, QueryError> {
        assert_eq!(names, ["city"]);
        self.open(path, cancel)
    }

    /// Register a named fixture, reuse duplicates and reject the designated invalid paths.
    /// Files whose names start with `long` are reported with one extra column for
    /// fields past the header.
    fn open(&self, path: &Path, cancel: Cancellation) -> Result<Source, QueryError> {
        cancel.check()?;
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(path.to_owned());
        if path.extension().is_none() || path.file_name().is_some_and(|name| name == "bad.parquet")
        {
            return Err(QueryError::internal("Fixture cannot read this file"));
        }
        let mut files = self
            .files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, source)) = files.iter().find(|(registered, _)| registered == path) {
            return Ok(source.clone());
        }
        let source = Source {
            schema: Arc::new(arrow_schema::Schema::empty()),
            schema_revision: 0,
            id: files.len(),
            name: path.display().to_string(),
            path: path.canonicalize().ok(),
            format: rowglide_core::SourceFormat::Parquet,
            rows: Some(0),
            parquet: None,
            dataset: None,
            text_columns: Vec::new(),
            encoding: None,
            null_padding: false,
            extra_columns: usize::from(
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("long")),
            ),
            widest_row_scanned: false,
            long_lines: false,
            whole_types: false,
        };
        files.push((path.to_owned(), source.clone()));
        Ok(source)
    }

    /// Return the empty mock result so tests exercise the normal post-open query completion.
    fn query(
        &self,
        query: Query,
        cancel: Cancellation,
    ) -> Result<Box<dyn BatchCursor>, QueryError> {
        let query = match query {
            Query::Browse(browse) => Query::Browse(BrowseQuery {
                source: 2,
                ..browse
            }),
            Query::Sql(sql) => Query::sql(2, sql.text),
        };
        MockBackend.query(query, cancel)
    }
}

/// Owns the headless window, actual workspace and observable backend for one drop scenario.
struct Fixture {
    /// Native-event dispatch destination.
    window: AnyWindowHandle,
    /// Production workspace under test.
    view: Entity<Workspace>,
    /// Deterministic file opener shared with the workspace's background tasks.
    backend: Arc<OpeningBackend>,
}

/// Create an empty production workspace with no startup files or pre-registered sources.
fn fixture(cx: &mut TestAppContext) -> Result<Fixture, Box<dyn std::error::Error>> {
    fixture_with_history(None, cx)
}

/// Build an empty workspace with optional isolated recent-file preferences.
fn fixture_with_history(
    history: Option<Arc<rowglide_core::RecentFiles>>,
    cx: &mut TestAppContext,
) -> Result<Fixture, Box<dyn std::error::Error>> {
    let results = ResultStore::new(CacheLimits::default())?;
    let backend = Arc::new(OpeningBackend::default());
    let (window, view) = cx.update(|cx| {
        gpui_kit::init(cx);
        super::super::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new(backend.clone(), results, Vec::new(), history, window, cx))
        })
    })?;
    Ok(Fixture {
        window,
        view,
        backend,
    })
}

/// Dispatch the same enter and submit events produced by the platform file-manager bridge.
fn drop_paths(fixture: &Fixture, paths: &[&str], cx: &mut TestAppContext) -> gpui_kit::Result<()> {
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        let position = gpui_kit::point(gpui_kit::px(100.), gpui_kit::px(100.));
        window.dispatch_event(
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(paths.iter().map(PathBuf::from).collect()),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
        window.dispatch_event(FileDropEvent::Ended.to_platform_input(), cx);
        window.render_frame(cx);
    })
}

/// Entering and leaving shows transient feedback without opening anything; empty drops are inert.
#[gpui_kit::test]
fn hover_exit_and_empty_drop(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let fixture = fixture(cx)?;
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(!cx.has_active_drag());
            assert!(!window.find("file-drop-hint").visible());
            window.dispatch_event(
                FileDropEvent::Entered {
                    position: gpui_kit::point(gpui_kit::px(100.), gpui_kit::px(100.)),
                    paths: ExternalPaths([PathBuf::from("hover.parquet")].into_iter().collect()),
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            assert!(cx.has_active_drag());
            assert!(window.find("file-drop-hint").visible());
            window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
            window.render_frame(cx);
            assert!(!cx.has_active_drag());
            assert!(!window.find("file-drop-hint").visible());
        })?;
        drop_paths(&fixture, &[], cx)?;
        cx.run_until_parked();
        assert!(
            fixture
                .backend
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty()
        );
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Empty and populated layouts accept multiple files, preserve path text and reuse duplicate tabs.
#[gpui_kit::test]
async fn files_open_and_duplicates_reuse_tabs(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["中文 file.parquet", "second.pq"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).tabs.len() == 2 && !fixture.view.read(cx).busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(fixture.view.read(cx).active_tab, 1);
            assert!(!cx.has_active_drag());
            assert!(!window.find("file-drop-hint").visible());
        })?;
        drop_paths(&fixture, &["third.parquet", "中文 file.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 3 && view.active_tab == 0 && !view.busy()
        })
        .await;
        assert_eq!(
            fixture
                .backend
                .calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            4
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Opening a file whose long rows got extra columns explains them in a dialog; files
/// without extra columns open without one.
#[gpui_kit::test]
async fn extra_columns_at_open_are_explained_in_a_dialog(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["plain.csv"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 1 && !view.busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(!window.has_active_dialog(cx));
        })?;
        drop_paths(&fixture, &["long.csv"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 2 && !view.busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(window.has_active_dialog(cx));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Backend failures use the existing error display without creating a tab or dropping earlier files.
#[gpui_kit::test]
async fn invalid_drop_preserves_existing_tabs(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["good.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).tabs.len() == 1 && !fixture.view.read(cx).busy()
        })
        .await;
        drop_paths(&fixture, &["folder", "bad.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).error
        })
        .await;
        cx.update_window(fixture.window, |_, _, cx| {
            let view = fixture.view.read(cx);
            assert_eq!(view.tabs.len(), 1);
            assert!(view.status.to_string().contains("folder"));
            assert!(view.status.to_string().contains("bad.parquet"));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A newer submitted batch cancels the previous opener before its completion can replace the tabs.
#[gpui_kit::test]
async fn newer_drop_supersedes_pending_open(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["old.parquet"], cx)?;
        let old = cx.update(|cx| fixture.view.read(cx).opening_cancel.clone());
        drop_paths(&fixture, &["new.parquet"], cx)?;
        assert!(matches!(old.check(), Err(QueryError::Cancelled)));
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 1 && !view.busy()
        })
        .await;
        cx.update(|cx| assert_eq!(fixture.view.read(cx).tabs[0].source.name, "new.parquet"));
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A failed file remains reported after a successful sibling's first query completes.
#[gpui_kit::test]
async fn mixed_drop_keeps_failure_notification(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["bad.parquet", "good.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 1 && !view.busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert!(!fixture.view.read(cx).error);
            assert_eq!(fixture.view.read(cx).tabs[0].source.name, "good.parquet");
            assert!(
                fixture
                    .view
                    .read(cx)
                    .table
                    .focus_handle(cx)
                    .is_focused(window)
            );
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// An open-failure notification closes itself after five seconds; the status keeps the report.
#[gpui_kit::test]
async fn open_failure_notification_fades_out(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["bad.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |window, cx| {
            window.notifications(cx).len() == 1
        })
        .await;
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        cx.update_window(fixture.window, |_, window, cx| {
            assert!(window.notifications(cx).is_empty());
            let view = fixture.view.read(cx);
            assert!(view.error);
            assert!(view.status.to_string().starts_with("bad.parquet: "));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Dispatch the installed recent-file item and check close availability across the last tab.
#[gpui_kit::test]
async fn file_menu_reopens_and_closes_recent(cx: &mut TestAppContext) {
    use gpui_kit::OwnedMenuItem;
    let outcome = async {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("recent.parquet");
        std::fs::write(&path, "fixture")?;
        let path = path.canonicalize()?;
        let history = Arc::new(rowglide_core::RecentFiles::at(
            directory.path().join("history.json"),
        ));
        history.record(&path)?;
        let fixture = fixture_with_history(Some(history), cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            !fixture.view.read(cx).recent.files.is_empty()
        })
        .await;
        let file_items = |cx: &gpui_kit::App| {
            let menus = if cfg!(target_os = "macos") {
                cx.get_menus().unwrap_or_default()
            } else {
                gpui_kit::base::GlobalState::global(cx).app_menus().to_vec()
            };
            menus
                .into_iter()
                .find(|menu| menu.name == crate::i18n::tr!("menu.file"))
                .map(|menu| menu.items)
                .unwrap_or_default()
        };
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let items = file_items(cx);
            // Open files, Open folder, Recent, Close tab, …
            assert!(matches!(
                items.get(3),
                Some(OwnedMenuItem::Action { disabled: true, .. })
            ));
            let Some(OwnedMenuItem::Submenu(recent)) = items.get(2) else {
                return Err("Missing recent submenu");
            };
            let [OwnedMenuItem::Action { name, action, .. }] = recent.items.as_slice() else {
                return Err("Missing recent file");
            };
            assert!(name.starts_with("recent.parquet — "));
            window.dispatch_action(action.boxed_clone(), cx);
            Ok(())
        })??;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).tabs.len() == 1
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            let items = file_items(cx);
            let Some(OwnedMenuItem::Action {
                action,
                disabled: false,
                ..
            }) = items.get(3)
            else {
                return Err("Close tab unavailable");
            };
            window.dispatch_action(action.boxed_clone(), cx);
            Ok(())
        })??;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).tabs.is_empty()
        })
        .await;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Startup history renders five entries; clicking one reuses opening, and closing returns home.
#[gpui_kit::test]
async fn welcome_recent_files_reopen_and_return_home(cx: &mut TestAppContext) {
    let outcome = async {
        let directory = tempfile::tempdir()?;
        let destination = directory.path().join("history.json");
        let history = Arc::new(rowglide_core::RecentFiles::at(destination.clone()));
        for index in 0..7 {
            let path = directory.path().join(format!("{index}.parquet"));
            std::fs::write(&path, "fixture")?;
            history.record(&path)?;
        }
        // Use another store to exercise a real persisted-history load on startup.
        let fixture = fixture_with_history(
            Some(Arc::new(rowglide_core::RecentFiles::at(
                destination.clone(),
            ))),
            cx,
        )?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).recent.files.len() == 5
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(("recent-file", 2usize), cx);
        })?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 1 && !view.busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                assert_eq!(
                    view.recent.files[0]
                        .file_name()
                        .and_then(|name| name.to_str()),
                    Some("4.parquet")
                );
                assert_eq!(view.recent.files.len(), 5);
                view.close_tab(view.tabs[0].source.id, window, cx);
                assert!(view.tabs.is_empty());
                assert_eq!(view.recent.files.len(), 5);
            });
            window.render_frame(cx);
            assert!(window.find("open-files").visible());
            assert!(window.find(("recent-file", 4usize)).visible());
        })?;
        let invalid = directory.path().join("bad.parquet");
        std::fs::write(&invalid, "invalid fixture")?;
        let invalid_text = invalid.to_str().ok_or("Non-UTF-8 fixture")?;
        drop_paths(&fixture, &[invalid_text], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).error
        })
        .await;
        let saved = rowglide_core::RecentFiles::at(destination).entries()?;
        assert_eq!(saved.len(), 5);
        assert!(!saved.contains(&invalid.canonicalize()?));
        assert_eq!(
            saved[0].file_name().and_then(|name| name.to_str()),
            Some("4.parquet")
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A queued large file is not registered until confirmation; skipping it continues the batch.
#[gpui_kit::test]
async fn large_file_confirmation_precedes_registration(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        let directory = tempfile::tempdir()?;
        let large = directory.path().join("large.parquet");
        let small = directory.path().join("small.pq");
        std::fs::write(&large, [0_u8; 16])?;
        std::fs::write(&small, [])?;
        let large_name = large.to_str().ok_or("Non-UTF-8 temporary path")?;
        let small_name = small.to_str().ok_or("Non-UTF-8 temporary path")?;
        // Real files with a lowered threshold exercise the size policy without 1 GiB fixtures.
        cx.update(|cx| fixture.view.update(cx, |view, _| view.large_file_bytes = 8));
        for apply in [false, true] {
            drop_paths(&fixture, &[large_name, small_name], cx)?;
            cx.wait_for(fixture.window, Duration::from_secs(2), |_, cx| {
                fixture.view.read(cx).column_picker.is_some()
            })
            .await;
            assert!(
                !fixture
                    .backend
                    .sources()
                    .iter()
                    .any(|s| s.name.ends_with("large.parquet"))
            );
            cx.update_window(fixture.window, |_, window, cx| {
                window.render_frame(cx);
                if apply {
                    window.click(("column-checkbox", 0usize), cx);
                    window.click("columns-apply", cx);
                } else {
                    window.click("columns-cancel", cx);
                }
            })?;
            cx.wait_for(fixture.window, Duration::from_secs(2), |_, cx| {
                fixture.view.read(cx).tabs.len() == if apply { 2 } else { 1 }
            })
            .await;
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A Browse request keeps running after its tab is hidden and lands in that tab.
///
/// Switching tabs used to cancel the active query; now each tab owns its request, so the
/// hidden completion updates the original tab and the visible tab stays idle.
#[gpui_kit::test]
async fn hidden_tab_browse_completes_in_its_tab(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["first.parquet", "second.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 2 && !view.busy() && !view.tabs[0].browse_result.running()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                assert_eq!(view.active_tab, 1);
                view.query.search = "hidden".into();
                view.run(window, cx);
                assert!(view.busy());
                view.switch_tab(0, window, cx);
                // Hiding the tab neither cancels nor finishes its request.
                assert!(view.tabs[1].browse_result.request.busy);
                assert!(view.tabs[1].browse_result.request.cancel.check().is_ok());
            });
        })?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            !view.busy() && !view.tabs[1].browse_result.request.busy
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                let hidden = &view.tabs[1];
                assert_eq!(hidden.browse.search, "hidden");
                assert!(hidden.browse_result.page.is_some());
                assert!(matches!(
                    hidden.browse_result.status,
                    super::super::Status::Browse(..)
                ));
                assert_eq!(view.tabs[0].browse.search, "");
                view.switch_tab(1, window, cx);
                assert_eq!(view.query.search, "hidden");
                assert!(view.table.read(cx).delegate().has_result());
            });
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A SQL result keeps generating after its tab is hidden and finishes complete, not cancelled.
#[gpui_kit::test]
async fn hidden_tab_sql_keeps_generating(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        drop_paths(&fixture, &["first.parquet", "second.parquet"], cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.tabs.len() == 2 && !view.busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.switch_mode(window, cx);
                // The editor's default text is a supported mock SQL preset.
                view.run_sql(window, cx);
                view.switch_tab(0, window, cx);
                let hidden = &view.tabs[1].sql_result;
                assert!(hidden.sql_result.is_some());
                assert!(hidden.request.cancel.check().is_ok());
            });
        })?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).tabs[1]
                .sql_result
                .sql_result
                .as_ref()
                .is_some_and(|result| {
                    result.snapshot().phase != rowglide_core::ResultPhase::Running
                })
        })
        .await;
        cx.update_window(fixture.window, |_, _, cx| {
            let view = fixture.view.read(cx);
            let snapshot = view.tabs[1]
                .sql_result
                .sql_result
                .as_ref()
                .map(|result| result.snapshot());
            // The fixture's mock source is empty; the point is Complete, not Cancelled.
            assert!(
                snapshot
                    .is_some_and(|snapshot| snapshot.phase == rowglide_core::ResultPhase::Complete)
            );
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}
