//! Headless freshness lifecycle coverage without OS timers or real file scans.

use super::super::Workspace;
use gpui_kit::component::WindowExt;
use gpui_kit::test::TestAppContextExt;
use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext, WindowOptions};
use rowglide_core::{
    Backend, BatchCursor, CacheLimits, Cancellation, EncodingOrigin, FileProblem, MockBackend,
    Query, QueryError, ResultStore, Source, SourceEncoding, SourceFormat, TextEncoding,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Counts queries and simulates reload failure without blocking the deterministic executor.
#[derive(Default)]
struct ReloadBackend {
    /// True makes reload fail while preserving the fixture registration.
    fail: AtomicBool,
    /// Simulates an external change observed by the periodic metadata task.
    changed: AtomicBool,
    /// Number of requests actually sent to the backend.
    queries: AtomicUsize,
    /// True makes every query fail as a CSV value that does not fit its inferred type.
    misfit: AtomicBool,
    /// True lets the text fallback reread the first column as text and clear `misfit`.
    retype: AtomicBool,
    /// Number of text fallbacks requested.
    fallbacks: AtomicUsize,
    /// True makes every query fail as text that is not UTF-8, until a re-encoding.
    not_utf8: AtomicBool,
    /// True reports the fixtures' UTF-8 encoding as chosen by the user, not detected.
    chosen: AtomicBool,
    /// Every `reencode` request, in order (`None` asks for detection).
    reencodes: Mutex<Vec<Option<TextEncoding>>>,
}

/// GBK, which the fixture's detection finds.
fn gbk() -> Result<TextEncoding, QueryError> {
    TextEncoding::for_label("gbk").ok_or_else(|| QueryError::internal("GBK is unknown"))
}

impl Backend for ReloadBackend {
    /// Expose the standard mock sources, presented as UTF-8 CSV so repairs apply.
    fn sources(&self) -> Vec<Source> {
        let origin = if self.chosen.load(Ordering::Relaxed) {
            EncodingOrigin::Chosen
        } else {
            EncodingOrigin::Detected
        };
        MockBackend
            .sources()
            .into_iter()
            .map(|source| Source {
                format: SourceFormat::Csv,
                encoding: Some(SourceEncoding {
                    encoding: TextEncoding::UTF_8,
                    origin,
                    lossy: false,
                }),
                ..source
            })
            .collect()
    }

    /// Return the controlled freshness state to exercise the real periodic task.
    fn source_changed(&self, _source: usize) -> Result<bool, QueryError> {
        Ok(self.changed.load(Ordering::Relaxed))
    }

    /// Return a fixture source after observing cancellation or the requested failure.
    fn reload(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        cancel.check()?;
        if self.fail.load(Ordering::Relaxed) {
            return Err(QueryError::internal("Reload fixture failed"));
        }
        self.sources()
            .into_iter()
            .find(|file| file.id == source)
            .ok_or_else(|| QueryError::internal("Unknown fixture"))
    }

    /// Count fallbacks; with `retype`, list the first column as text and stop misfits,
    /// otherwise return the registration unchanged (nothing to reread).
    fn text_fallback(&self, source: usize, cancel: Cancellation) -> Result<Source, QueryError> {
        self.fallbacks.fetch_add(1, Ordering::Relaxed);
        let mut file = self.reload(source, cancel)?;
        if self.retype.load(Ordering::Relaxed) {
            self.misfit.store(false, Ordering::Relaxed);
            file.text_columns = file
                .schema
                .fields()
                .first()
                .map(|field| vec![field.name().clone()])
                .unwrap_or_default();
        }
        Ok(file)
    }

    /// Record the request and stop `not_utf8` failures; detection finds GBK, a choice
    /// is kept as chosen. Fails like `reload` when `fail` is set.
    fn reencode(
        &self,
        source: usize,
        encoding: Option<TextEncoding>,
        cancel: Cancellation,
    ) -> Result<Source, QueryError> {
        self.reencodes
            .lock()
            .map_err(|_| QueryError::internal("reencode log poisoned"))?
            .push(encoding);
        let mut file = self.reload(source, cancel)?;
        self.not_utf8.store(false, Ordering::Relaxed);
        file.encoding = Some(match encoding {
            Some(encoding) => SourceEncoding {
                encoding,
                origin: EncodingOrigin::Chosen,
                lossy: false,
            },
            None => SourceEncoding {
                encoding: gbk()?,
                origin: EncodingOrigin::Detected,
                lossy: true,
            },
        });
        Ok(file)
    }

    /// Count dispatches to verify changed tabs never start another query; while
    /// `misfit` is set, fail like a CSV scan meeting a value of the wrong type, and
    /// while `not_utf8` is set, like one meeting text that is not UTF-8.
    fn query(
        &self,
        query: Query,
        cancel: Cancellation,
    ) -> Result<Box<dyn BatchCursor>, QueryError> {
        self.queries.fetch_add(1, Ordering::Relaxed);
        if self.misfit.load(Ordering::Relaxed) {
            return Err(QueryError::Unreadable {
                problem: FileProblem::CsvValue { line: 7 },
                source: "misfit fixture".into(),
            });
        }
        if self.not_utf8.load(Ordering::Relaxed) {
            return Err(QueryError::Unreadable {
                problem: FileProblem::NotUtf8,
                source: "encoding fixture".into(),
            });
        }
        MockBackend.query(query, cancel)
    }
}

/// Own the window, live workspace and observable backend for a freshness scenario.
struct Fixture {
    /// Window used to dispatch production handlers.
    window: AnyWindowHandle,
    /// Workspace whose tabs and retained results are inspected.
    view: Entity<Workspace>,
    /// Simulated file reload behavior.
    backend: Arc<ReloadBackend>,
}

/// Initialize the production workspace and its regular initial Browse query.
fn fixture(cx: &mut TestAppContext) -> Result<Fixture, Box<dyn std::error::Error>> {
    fixture_with(cx, ReloadBackend::default())
}

/// Like `fixture`, with a preconfigured backend whose flags apply to the first query.
fn fixture_with(
    cx: &mut TestAppContext,
    backend: ReloadBackend,
) -> Result<Fixture, Box<dyn std::error::Error>> {
    let results = ResultStore::new(CacheLimits::default())?;
    let backend = Arc::new(backend);
    let (window, view) = cx.update(|cx| {
        gpui_kit::init(cx);
        super::super::init(cx);
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            cx.new(|cx| Workspace::new(backend.clone(), results, Vec::new(), None, window, cx))
        })
    })?;
    Ok(Fixture {
        window,
        view,
        backend,
    })
}

/// A changed active tab retains rows, blocks new queries and stays stale after failed reload.
/// Successful reload clears the warning, preserves SQL drafts and refreshes Browse normally.
#[gpui_kit::test]
async fn changed_tab_requires_successful_reload(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            !fixture.view.read(cx).busy()
        })
        .await;
        let before = fixture.backend.queries.load(Ordering::Relaxed);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                let source = view.current().source.id;
                view.sql
                    .update(cx, |editor, cx| editor.set_value("SELECT 42", window, cx));
                assert!(view.table.read(cx).delegate().has_result());
                view.mark_changed(&[source, usize::MAX], cx);
                assert!(view.current().changed);
                assert!(!view.tabs[1].changed);
                view.run(window, cx);
                assert!(!view.busy());
                assert!(view.table.read(cx).delegate().has_result());
                fixture.backend.fail.store(true, Ordering::Relaxed);
                view.reload_source(window, cx);
            });
        })?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            fixture.view.read(cx).reload.source.is_none()
        })
        .await;
        assert_eq!(fixture.backend.queries.load(Ordering::Relaxed), before);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                assert!(view.current().changed);
                assert!(view.table.read(cx).delegate().has_result());
                fixture.backend.fail.store(false, Ordering::Relaxed);
                view.reload_source(window, cx);
            });
        })?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            let view = fixture.view.read(cx);
            view.reload.source.is_none() && !view.busy()
        })
        .await;
        cx.update(|cx| {
            let view = fixture.view.read(cx);
            assert!(!view.current().changed);
            assert_eq!(view.current().sql, "SELECT 42");
            assert!(view.table.read(cx).delegate().has_result());
        });
        assert_eq!(fixture.backend.queries.load(Ordering::Relaxed), before + 1);
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A reload completion cannot recreate a closed tab, and neighboring warnings remain independent.
#[gpui_kit::test]
async fn closing_reloading_tab_ignores_completion(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            !fixture.view.read(cx).busy()
        })
        .await;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                let source = view.current().source.id;
                let neighbor = view.tabs[1].source.id;
                view.mark_changed(&[source, neighbor], cx);
                view.reload_source(window, cx);
                view.close_tab(source, window, cx);
                assert!(view.current().changed);
                assert!(view.reload.source.is_none());
            });
        })?;
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(fixture.view.read(cx).tabs.len(), 2));
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A periodic sample marks inactive tabs too, without dispatching another data query.
#[gpui_kit::test]
async fn periodic_check_marks_all_sources(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        cx.wait_for(fixture.window, Duration::from_secs(1), |_, cx| {
            !fixture.view.read(cx).busy()
        })
        .await;
        let queries = fixture.backend.queries.load(Ordering::Relaxed);
        fixture.backend.changed.store(true, Ordering::Relaxed);
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        cx.update(|cx| assert!(fixture.view.read(cx).tabs.iter().all(|tab| tab.changed)));
        assert_eq!(fixture.backend.queries.load(Ordering::Relaxed), queries);
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Wait until no reinspection or query is running in the fixture's active tab.
async fn settle(cx: &mut TestAppContext, fixture: &Fixture) {
    cx.wait_for(fixture.window, Duration::from_secs(5), |_, cx| {
        let view = fixture.view.read(cx);
        view.reload.source.is_none() && !view.busy()
    })
    .await;
}

/// A Browse page meeting a misfit CSV value rereads the failing column as text, rebuilds
/// the tab, loads the page again without an error and explains the change in a dialog.
#[gpui_kit::test]
async fn browse_misfit_rereads_columns_as_text(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture_with(
            cx,
            ReloadBackend {
                misfit: AtomicBool::new(true),
                retype: AtomicBool::new(true),
                ..ReloadBackend::default()
            },
        )?;
        cx.wait_for(fixture.window, Duration::from_secs(5), |_, cx| {
            let view = fixture.view.read(cx);
            !view.current().source.text_columns.is_empty() && !view.busy()
        })
        .await;
        settle(cx, &fixture).await;
        assert_eq!(fixture.backend.fallbacks.load(Ordering::Relaxed), 1);
        cx.update_window(fixture.window, |_, window, cx| {
            let view = fixture.view.read(cx);
            assert!(!view.error, "{}", view.status);
            assert!(view.table.read(cx).delegate().has_result());
            assert!(window.has_active_dialog(cx));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// When no column can be reread as text, the original scan failure is shown once, no
/// dialog opens and the fallback is not retried in a loop.
#[gpui_kit::test]
async fn misfit_without_text_columns_reports_the_error(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture_with(
            cx,
            ReloadBackend {
                misfit: AtomicBool::new(true),
                ..ReloadBackend::default()
            },
        )?;
        cx.wait_for(fixture.window, Duration::from_secs(5), |_, cx| {
            fixture.view.read(cx).error
        })
        .await;
        settle(cx, &fixture).await;
        cx.run_until_parked();
        assert_eq!(fixture.backend.fallbacks.load(Ordering::Relaxed), 1);
        cx.update_window(fixture.window, |_, window, cx| {
            let view = fixture.view.read(cx);
            assert!(view.error);
            assert!(view.status.to_string().contains('7'), "{}", view.status);
            assert!(view.current().source.text_columns.is_empty());
            assert!(!window.has_active_dialog(cx));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A SQL result failing on a misfit value triggers the same fallback once; the tab
/// stays in SQL mode with its draft, and the dialog asks to rerun it.
#[gpui_kit::test]
async fn sql_misfit_rereads_columns_as_text(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        settle(cx, &fixture).await;
        fixture.backend.misfit.store(true, Ordering::Relaxed);
        fixture.backend.retype.store(true, Ordering::Relaxed);
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.switch_mode(window, cx);
                view.sql.update(cx, |editor, cx| {
                    editor.set_value("SELECT * FROM current_file", window, cx)
                });
                view.run_sql(window, cx);
            });
        })?;
        cx.wait_for(fixture.window, Duration::from_secs(5), |_, cx| {
            !fixture
                .view
                .read(cx)
                .current()
                .source
                .text_columns
                .is_empty()
        })
        .await;
        settle(cx, &fixture).await;
        assert_eq!(fixture.backend.fallbacks.load(Ordering::Relaxed), 1);
        cx.update_window(fixture.window, |_, window, cx| {
            let view = fixture.view.read(cx);
            assert_eq!(view.current().mode, super::super::TabMode::Sql);
            assert_eq!(view.current().sql, "SELECT * FROM current_file");
            assert!(window.has_active_dialog(cx));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Copy the fixture's recorded `reencode` requests.
fn reencodes(fixture: &Fixture) -> Result<Vec<Option<TextEncoding>>, Box<dyn std::error::Error>> {
    Ok(fixture
        .backend
        .reencodes
        .lock()
        .map_err(|_| "reencode log poisoned")?
        .clone())
}

/// A Browse page meeting text that is not UTF-8 in a file detected as UTF-8 detects the
/// encoding again, rebuilds the tab in the found encoding, loads the page and explains
/// the change in a dialog.
#[gpui_kit::test]
async fn browse_non_utf8_detects_the_encoding(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture_with(
            cx,
            ReloadBackend {
                not_utf8: AtomicBool::new(true),
                ..ReloadBackend::default()
            },
        )?;
        let gbk = gbk()?;
        cx.wait_for(fixture.window, Duration::from_secs(5), |_, cx| {
            let view = fixture.view.read(cx);
            view.current().source.encoding.map(|found| found.encoding) == Some(gbk)
        })
        .await;
        settle(cx, &fixture).await;
        assert_eq!(reencodes(&fixture)?, [None]);
        cx.update_window(fixture.window, |_, window, cx| {
            let view = fixture.view.read(cx);
            assert!(!view.error, "{}", view.status);
            assert!(view.table.read(cx).delegate().has_result());
            assert!(window.has_active_dialog(cx));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// An encoding the user chose is never replaced by detection: the scan failure is
/// shown instead, without a dialog.
#[gpui_kit::test]
async fn chosen_encoding_is_not_redetected(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture_with(
            cx,
            ReloadBackend {
                not_utf8: AtomicBool::new(true),
                chosen: AtomicBool::new(true),
                ..ReloadBackend::default()
            },
        )?;
        cx.wait_for(fixture.window, Duration::from_secs(5), |_, cx| {
            fixture.view.read(cx).error
        })
        .await;
        settle(cx, &fixture).await;
        cx.run_until_parked();
        assert!(reencodes(&fixture)?.is_empty());
        cx.update_window(fixture.window, |_, window, cx| {
            let view = fixture.view.read(cx);
            assert!(view.error);
            assert_eq!(
                view.current().source.encoding.map(|found| found.encoding),
                Some(TextEncoding::UTF_8)
            );
            assert!(!window.has_active_dialog(cx));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Picking an encoding from the menu rereads the source in it, keeping the mode and SQL
/// draft without a dialog; picking it again does nothing, and a failed reread keeps the
/// previous encoding.
#[gpui_kit::test]
async fn menu_choice_rereads_in_the_chosen_encoding(cx: &mut TestAppContext) {
    let outcome = async {
        let fixture = fixture(cx)?;
        settle(cx, &fixture).await;
        let big5 = TextEncoding::for_label("big5").ok_or("Big5 is unknown")?;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.switch_mode(window, cx);
                view.sql
                    .update(cx, |editor, cx| editor.set_value("SELECT 1", window, cx));
                view.change_encoding(Some(big5), window, cx);
            });
        })?;
        settle(cx, &fixture).await;
        cx.update_window(fixture.window, |_, window, cx| {
            let view = fixture.view.read(cx);
            let current = view.current();
            assert_eq!(
                current
                    .source
                    .encoding
                    .map(|found| (found.encoding, found.origin)),
                Some((big5, EncodingOrigin::Chosen))
            );
            assert_eq!(current.mode, super::super::TabMode::Sql);
            assert_eq!(current.sql, "SELECT 1");
            assert!(!window.has_active_dialog(cx));
        })?;
        cx.update_window(fixture.window, |_, window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.change_encoding(Some(big5), window, cx);
                fixture.backend.fail.store(true, Ordering::Relaxed);
                view.change_encoding(Some(TextEncoding::UTF_8), window, cx);
            });
        })?;
        settle(cx, &fixture).await;
        assert_eq!(
            reencodes(&fixture)?,
            [Some(big5), Some(TextEncoding::UTF_8)]
        );
        cx.update(|cx| {
            let view = fixture.view.read(cx);
            assert_eq!(
                view.current().source.encoding.map(|found| found.encoding),
                Some(big5)
            );
            assert!(!view.current().changed);
        });
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Only value misfits and non-UTF-8 text are repaired by rereading the source.
#[test]
fn repairs_match_their_scan_failures() {
    use super::{Repair, repair_for};
    let unreadable = |problem| QueryError::Unreadable {
        problem,
        source: "fixture".into(),
    };
    assert_eq!(
        repair_for(&unreadable(FileProblem::CsvValue { line: 3 })),
        Some(Repair::Text)
    );
    assert_eq!(
        repair_for(&unreadable(FileProblem::NotUtf8)),
        Some(Repair::Encoding)
    );
    assert_eq!(
        repair_for(&unreadable(FileProblem::CsvRow { line: 3 })),
        None
    );
    assert_eq!(repair_for(&QueryError::Cancelled), None);
}
