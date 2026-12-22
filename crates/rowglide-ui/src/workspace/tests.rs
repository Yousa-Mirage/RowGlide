//! Headless regression tests dispatch production key bindings through a real window.

use super::{Workspace, state::TabMode};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext, Entity, Focusable, TestAppContext};
use rowglide_core::{Backend, CacheLimits, Cancellation, MockBackend, Preview, Query, ResultStore};
use std::sync::Arc;

/// Open a production workspace with deterministic retained mock rows and no pending query.
pub(super) fn fixture(
    cx: &mut TestAppContext,
) -> Result<(gpui_kit::AnyWindowHandle, Entity<Workspace>), Box<dyn std::error::Error>> {
    fixture_with(cx, Arc::new(MockBackend))
}

/// Open the [`fixture`] workspace over `backend`, which must expose the mock sources;
/// the retained rows still come from [`MockBackend`].
pub(super) fn fixture_with(
    cx: &mut TestAppContext,
    backend: Arc<dyn Backend>,
) -> Result<(gpui_kit::AnyWindowHandle, Entity<Workspace>), Box<dyn std::error::Error>> {
    let store = ResultStore::new(CacheLimits::default())?;
    let cancel = Cancellation::default();
    let preview = Preview::collect(
        MockBackend.query(Query::default(), cancel.clone())?,
        &cancel,
    )?;
    cx.update(|cx| {
        gpui_kit::init(cx);
        super::init(cx);
    });
    open_root_window(cx, |window, cx| {
        cx.new(|cx| {
            let mut view = Workspace::new(backend, store, Vec::new(), None, window, cx);
            let stamp = view.next_generation();
            view.current_mut().browse_result.request.stop(stamp);
            view.table.update(cx, |table, cx| {
                table.delegate_mut().preview = Some(preview);
                table.delegate_mut().loading = false;
                table.refresh(cx);
            });
            view
        })
    })
}

/// Open the view `build` returns in a test window wrapped in GPUI Kit's Base `Root`,
/// as `gpui_kit::open_window` does in the application.
///
/// `gpui_kit::open_window` opens its window on a later turn of the event loop and needs
/// a `'static` builder, while fixtures need the window at once and build from test
/// locals, so this uses the synchronous test window instead. The window has GPUI's
/// default size, as `WindowOptions::default()` gives, rather than the maximized test
/// display, so layouts such as overflowing tab strips match the application's first
/// window. Initialize GPUI Kit before calling. Returns the window handle and the
/// content view; fails only if the builder did not run.
pub(super) fn open_root_window<V: gpui_kit::Render>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut gpui_kit::Window, &mut gpui_kit::App) -> Entity<V>,
) -> Result<(gpui_kit::AnyWindowHandle, Entity<V>), Box<dyn std::error::Error>> {
    let mut content = None;
    let window = cx.open_window(gpui_kit::DEFAULT_WINDOW_SIZE, |window, cx| {
        let view = build(window, cx);
        content = Some(view.clone());
        gpui_kit::base::Root::new(view, window, cx)
    });
    let view = content.ok_or("the test window did not run its builder")?;
    Ok((window.into(), view))
}

/// Element ID gpui-kit gives the body cell at zero-based `row` and `column`.
fn cell(row: u64, column: u64) -> gpui_kit::ElementId {
    ("table-cell", (row << 32) | column).into()
}

/// Arrow keys select cells; Enter opens the selected value; Escape closes one layer at a time.
#[gpui_kit::test]
fn grid_navigation_and_inspector(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("down", cx);
            assert_eq!(view.read(cx).table.read(cx).selected_cell(), Some((0, 0)));
            window.press("right", cx);
            assert_eq!(view.read(cx).table.read(cx).selected_cell(), Some((0, 1)));
            window.press("enter", cx);
            assert!(view.read(cx).inspector.selected.is_some());
            window.press("escape", cx);
            assert!(view.read(cx).inspector.selected.is_none());
            assert_eq!(view.read(cx).table.read(cx).selected_cell(), Some((0, 1)));
            window.press("escape", cx);
            assert_eq!(view.read(cx).table.read(cx).selected_cell(), None);
            window.press("down", cx);
            window.press("space", cx);
            assert!(view.read(cx).inspector.selected.is_some());
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Find focuses the Browse input without executing drafts; closing all tabs restores Open files focus.
#[gpui_kit::test]
fn find_and_close_tabs(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let generation = view.read(cx).generation;
            window.press("secondary-f", cx);
            assert!(view.read(cx).search.focus_handle(cx).is_focused(window));
            assert_eq!(view.read(cx).generation, generation);
            window.press("secondary-enter", cx);
            assert_eq!(view.read(cx).generation, generation);
            assert_eq!(view.read(cx).current().mode, TabMode::Browse);
            for remaining in (0..3).rev() {
                window.press("secondary-w", cx);
                assert_eq!(view.read(cx).tabs.len(), remaining);
            }
            assert!(view.read(cx).open_focus.is_focused(window));
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Clipboard shortcuts serialize the retained cell, while focused inputs retain native text copying.
#[gpui_kit::test]
async fn copy_shortcuts_respect_focus(cx: &mut TestAppContext) {
    use gpui_kit::test::TestAppContextExt;
    let outcome = async {
        let (handle, view) = fixture(cx)?;
        let text = "Full value: 汉字 \"quoted\" ".repeat(200);
        let batch = arrow_array::RecordBatch::try_from_iter([(
            "value",
            Arc::new(arrow_array::StringArray::from(vec![text.as_str()])) as arrow_array::ArrayRef,
        )])?;
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |view, cx| {
                view.table.update(cx, |table, cx| {
                    table.delegate_mut().preview = Some(Preview {
                        schema: batch.schema(),
                        batches: vec![batch],
                        rows: 1,
                        total_rows: Some(1),
                        truncated: false,
                    });
                    table.refresh(cx);
                })
            });
        })?;
        let json = serde_json::to_string(&text)?;
        for (key, expected) in [
            ("secondary-c", text.as_str()),
            ("secondary-shift-c", json.as_str()),
        ] {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                view.update(cx, |view, cx| {
                    view.table
                        .update(cx, |table, cx| table.set_selected_cell(0, 0, cx));
                    view.focus_content(window, cx);
                });
                window.press(key, cx);
            })?;
            cx.wait_for(handle, std::time::Duration::from_secs(1), |_, cx| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some(expected)
            })
            .await;
        }
        cx.update_window(handle, |_, window, cx| {
            window.press("secondary-f", cx);
            view.update(cx, |view, cx| {
                view.search
                    .update(cx, |input, cx| input.set_value("input text", window, cx))
            });
            window.press("secondary-a", cx);
            window.press("secondary-c", cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("input text")
            );
            assert!(view.read(cx).search.focus_handle(cx).is_focused(window));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// SQL execution is mode-scoped and Find does not leave SQL or execute its draft.
#[gpui_kit::test]
fn sql_shortcuts_respect_mode(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.switch_mode(window, cx);
                view.sql.focus_handle(cx).focus(window, cx);
            });
            window.render_frame(cx);
            view.read(cx).sql.focus_handle(cx).focus(window, cx);
            let generation = view.read(cx).generation;
            window.press("secondary-f", cx);
            assert_eq!(view.read(cx).current().mode, TabMode::Sql);
            assert!(!view.read(cx).search.focus_handle(cx).is_focused(window));
            assert_eq!(view.read(cx).generation, generation);
            window.press("secondary-enter", cx);
            assert!(view.read(cx).generation > generation);
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Scrolling to the bottom moves a long query but keeps a three-line query at the top.
#[gpui_kit::test]
fn sql_scroll_respects_content_height(cx: &mut TestAppContext) {
    use gpui_kit::{point, px};
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.switch_mode(window, cx));
            let editor = view.read(cx).sql.clone();
            for (query, overflows) in [
                ("SELECT 1;\n".repeat(30), true),
                ("SELECT *\nFROM current_file\nLIMIT 100;".to_owned(), false),
            ] {
                editor.update(cx, |state, cx| state.set_value(query, window, cx));
                window.render_frame(cx);
                editor.update(cx, |state, cx| {
                    state.set_scroll_offset(point(px(0.), px(-1000.)), cx)
                });
                window.render_frame(cx);
                let y = editor.read(cx).scroll_offset().y;
                if overflows {
                    assert!(y < px(0.));
                } else {
                    assert_eq!(y, px(0.));
                }
            }
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// The tab group is one stop; arrows switch files and toolbar traversal exposes localized names.
#[gpui_kit::test]
fn tab_group_and_toolbar_focus(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt;
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.within("open-file-tabs").click(0usize, cx);
            window.press("right", cx);
            assert_eq!(view.read(cx).active_tab, 1);
            assert!(view.read(cx).tabs_focus.contains_focused(window, cx));
            window.press("home", cx);
            assert_eq!(view.read(cx).active_tab, 0);
            window.press("tab", cx);
            assert!(view.read(cx).open_focus.is_focused(window));
            window.press("tab", cx);
            assert_eq!(window.find("filters-toggle").focused(), Some(true));
            window.press("tab", cx);
            assert!(view.read(cx).limit.focus_handle(cx).is_focused(window));
            window.press("tab", cx);
            assert!(view.read(cx).offset.focus_handle(cx).is_focused(window));
            window.press("shift-tab", cx);
            assert!(view.read(cx).limit.focus_handle(cx).is_focused(window));
            window.press("secondary-f", cx);
            assert!(view.read(cx).search.focus_handle(cx).is_focused(window));
            assert!(
                window
                    .find_by_label(&crate::i18n::tr!("a11y.filter"))
                    .visible()
            );
            assert!(
                window
                    .find_by_label(&crate::i18n::tr!("a11y.data_table"))
                    .visible()
            );
            assert!(
                window
                    .find_by_label(&crate::i18n::tr!("files.close", name = "customers.parquet"))
                    .visible()
            );
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Inspector disclosures activate with Enter/Space and closing from a control restores grid focus.
#[gpui_kit::test]
fn inspector_disclosure_and_focus_restore(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |view, cx| {
                view.table
                    .update(cx, |table, cx| table.set_selected_cell(0, 6, cx))
            });
            window.press("enter", cx);
            window.press("tab", cx);
            assert_eq!(window.find("close-inspector").focused(), Some(true));
            window.press("tab", cx);
            assert_eq!(window.find("expand-value").focused(), Some(true));
            window.press("space", cx);
            assert!(!view.read(cx).inspector.expanded.contains("value"));
            window.press("enter", cx);
            assert!(view.read(cx).inspector.expanded.contains("value"));
            window.press("escape", cx);
            assert!(view.read(cx).inspector.selected.is_none());
            assert!(view.read(cx).table.focus_handle(cx).is_focused(window));
            window.press("enter", cx);
            window.click("close-inspector", cx);
            assert!(view.read(cx).table.focus_handle(cx).is_focused(window));
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// SQL Tab/Shift-Tab leave the editor and Escape from a text input dismisses the inspector.
#[gpui_kit::test]
fn editor_traversal_and_input_escape(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
            window.press("secondary-f", cx);
            window.press("escape", cx);
            assert!(view.read(cx).inspector.selected.is_none());
            assert!(view.read(cx).table.focus_handle(cx).is_focused(window));
            view.update(cx, |view, cx| view.switch_mode(window, cx));
            window.render_frame(cx);
            view.read(cx).sql.focus_handle(cx).focus(window, cx);
            window.press("tab", cx);
            assert!(view.read(cx).sql.focus_handle(cx).is_focused(window));
            // Tab opens completion, so Shift-Tab is the way out of the editor. Run query
            // follows the editor and precedes the result table in focus order.
            window.press("escape", cx);
            window.press("shift-tab", cx);
            assert!(!view.read(cx).sql.focus_handle(cx).is_focused(window));
            assert_eq!(window.find("run").focused(), Some(false));
            view.read(cx).table.focus_handle(cx).focus(window, cx);
            window.press("shift-tab", cx);
            assert_eq!(window.find("run").focused(), Some(true));
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A context menu consumes Escape before the workspace closes the visible inspector.
#[gpui_kit::test]
async fn escape_dismisses_menu_before_inspector(cx: &mut TestAppContext) {
    use gpui_kit::test::{ClickOptions, TestAppContextExt, TestEventExt};
    let outcome = async {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("down", cx);
            window.press("enter", cx);
            window.click_with_options(
                cell(0, 0),
                ClickOptions::new().with_button(gpui_kit::MouseButton::Right),
                cx,
            );
        })?;
        cx.wait_for(handle, std::time::Duration::from_secs(1), |window, _| {
            window.try_find("popup-menu").is_some()
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.key_down("escape", false, cx);
            assert!(view.read(cx).inspector.selected.is_some());
        })?;
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.key_up("escape", cx))?;
        cx.wait_for(handle, std::time::Duration::from_secs(1), |window, _| {
            window.try_find("popup-menu").is_none()
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            window.press("escape", cx);
            assert!(view.read(cx).inspector.selected.is_none());
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// File information has its own keyboard tab group; Escape restores the main table's focus.
#[gpui_kit::test]
fn file_info_keyboard_and_dismissal(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.current_mut().source.parquet = Some(rowglide_core::ParquetSummary {
                    file_bytes: 1024,
                    columns: 7,
                    created_by: None,
                    format_version: 2,
                });
                cx.notify();
            });
            window.render_frame(cx);
            window.click("file-info-toggle", cx);
            assert!(view.read(cx).current().info.open);
            window.within("file-info-sections").click(0usize, cx);
            window.press("right", cx);
            assert!(view.read(cx).info_tabs_focus.contains_focused(window, cx));
            window.press("home", cx);
            window.press("escape", cx);
            assert!(!view.read(cx).current().info.open);
            assert!(view.read(cx).table.focus_handle(cx).is_focused(window));
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Empty and replaced results do not allow stale keyboard selections to open or copy a cell.
#[gpui_kit::test]
fn empty_grid_keyboard_is_safe(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.table.update(cx, |table, cx| {
                    table.delegate_mut().preview = None;
                    table.clear_selection(cx);
                    table.refresh(cx);
                })
            });
            window.render_frame(cx);
            window.press("down", cx);
            window.press("right", cx);
            window.press("enter", cx);
            window.press("space", cx);
            window.press("secondary-c", cx);
            assert!(view.read(cx).inspector.selected.is_none());
            assert!(view.read(cx).clipboard.message.is_none());
            assert!(view.read(cx).table.read(cx).selected_cell().is_none());
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Keyboard selection reveals offscreen file tabs and returns to the beginning with Home.
#[gpui_kit::test]
fn tab_navigation_reveals_overflow(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                for tab in &mut view.tabs {
                    tab.source.name = tab.source.name.repeat(4);
                }
                cx.notify();
            });
            window.render_frame(cx);
            view.read(cx).tabs_focus.clone().focus(window, cx);
            window.press("end", cx);
            assert_eq!(view.read(cx).active_tab, 2);
            assert!(view.read(cx).tabs_scroll.offset().x < gpui_kit::px(0.));
            window.press("home", cx);
            assert_eq!(view.read(cx).active_tab, 0);
            let viewport = view.read(cx).tabs_scroll.bounds();
            let first = window.within("open-file-tabs").find(0usize).bounds();
            assert!(first.left() >= viewport.left());
            assert!(first.right() <= viewport.right());
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Invalid filter input never starts work; changing conditions resets deep offsets on success.
#[gpui_kit::test]
async fn filter_apply_preserves_old_page_until_success(cx: &mut TestAppContext) {
    use gpui_kit::test::TestAppContextExt;
    let outcome = async {
        let (window, view) = fixture(cx)?;
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.current_mut()
                    .drafts
                    .filters
                    .push(super::state::FilterDraft {
                        id: 1,
                        or: false,
                        column: 3,
                        data_type: arrow_schema::DataType::Float64,
                        op: Some(rowglide_core::CompareOp::GreaterThan),
                        negated: false,
                        value: "invalid".into(),
                    });
                let rows = view
                    .table
                    .read(cx)
                    .delegate()
                    .preview
                    .as_ref()
                    .map(|p| p.rows);
                view.apply_filter(window, cx);
                assert!(!view.busy());
                assert!(view.error);
                assert_eq!(
                    view.table
                        .read(cx)
                        .delegate()
                        .preview
                        .as_ref()
                        .map(|p| p.rows),
                    rows
                );
                assert!(view.current().browse.filters.is_empty());
                view.current_mut().drafts.filters[0].value = "100".into();
                view.offset
                    .update(cx, |state, cx| state.set_value("5000", window, cx));
                view.apply_filter(window, cx);
                assert!(view.busy());
                assert_eq!(view.query.offset, 0);
                assert_eq!(
                    view.table
                        .read(cx)
                        .delegate()
                        .preview
                        .as_ref()
                        .map(|p| p.rows),
                    rows
                );
                assert!(view.current().browse.filters.is_empty());
            });
        })?;
        cx.wait_for(window, std::time::Duration::from_secs(5), |_, cx| {
            !view.read(cx).busy()
        })
        .await;
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.error, "{}", view.status);
            assert_eq!(view.current().browse.filters.len(), 1);
            assert_eq!(view.current().browse.offset, 0);
            assert_eq!(view.offset.read(cx).value().as_ref(), "0");
        });
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Load all replaces a deep, short draft range with one page covering every source row.
#[gpui_kit::test]
async fn load_all_loads_every_row_in_one_page(cx: &mut TestAppContext) {
    use gpui_kit::test::TestAppContextExt;
    let outcome = async {
        let (window, view) = fixture(cx)?;
        let total = cx.update(|cx| view.read(cx).current().source.rows);
        assert_eq!(total, Some(50000));
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.limit
                    .update(cx, |state, cx| state.set_value("10", window, cx));
                view.offset
                    .update(cx, |state, cx| state.set_value("700", window, cx));
                view.load_all(window, cx);
                assert!(view.busy());
                assert_eq!(view.query.limit, Some(50000));
                assert_eq!(view.query.offset, 0);
            });
        })?;
        cx.wait_for(window, std::time::Duration::from_secs(10), |_, cx| {
            !view.read(cx).busy()
        })
        .await;
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(!view.error, "{}", view.status);
            assert_eq!(view.limit.read(cx).value().as_ref(), "50000");
            assert_eq!(view.offset.read(cx).value().as_ref(), "0");
            let page = view.current().browse_result.page;
            assert_eq!(
                page.map(|page| (page.rows, page.has_next)),
                Some((50000, false))
            );
        });
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Cancellation and backend errors retain the last page and its applied predicates.
#[gpui_kit::test]
async fn browse_failure_and_cancel_retain_results(cx: &mut TestAppContext) {
    use gpui_kit::test::TestAppContextExt;
    let outcome = async {
        let (handle, view) = fixture(cx)?;
        let rows = cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                let rows = view
                    .table
                    .read(cx)
                    .delegate()
                    .preview
                    .as_ref()
                    .map(|p| p.rows);
                view.search
                    .update(cx, |input, cx| input.set_value("London", window, cx));
                view.apply_filter(window, cx);
                view.cancel(cx);
                assert!(view.current().browse.search.is_empty());
                assert_eq!(
                    view.table
                        .read(cx)
                        .delegate()
                        .preview
                        .as_ref()
                        .map(|p| p.rows),
                    rows
                );
                view.query.source = usize::MAX;
                view.run(window, cx);
                rows
            })
        })?;
        cx.wait_for(handle, std::time::Duration::from_secs(5), |_, cx| {
            !view.read(cx).busy()
        })
        .await;
        cx.update_window(handle, |_, _, cx| {
            let view = view.read(cx);
            assert!(view.error);
            assert!(view.current().browse.search.is_empty());
            assert_eq!(
                view.table
                    .read(cx)
                    .delegate()
                    .preview
                    .as_ref()
                    .map(|p| p.rows),
                rows
            );
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Completion and sorting preserve edits made after submission; only applied predicates execute.
#[gpui_kit::test]
async fn browse_completion_preserves_new_drafts(cx: &mut TestAppContext) {
    use gpui_kit::test::TestAppContextExt;
    let outcome = async {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.search
                    .update(cx, |input, cx| input.set_value(" London ", window, cx));
                view.apply_filter(window, cx);
                view.search
                    .update(cx, |input, cx| input.set_value("Tokyo", window, cx));
                view.offset
                    .update(cx, |input, cx| input.set_value("5000", window, cx));
            });
        })?;
        cx.wait_for(handle, std::time::Duration::from_secs(5), |_, cx| {
            !view.read(cx).busy()
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.current().browse.search, "London");
                assert_eq!(view.browse_draft(cx).search, "Tokyo");
                assert!(!view.can_turn_page(true, cx));
                view.query = view.current().browse.clone();
                view.query.sort = Some(rowglide_core::Sort {
                    column: 0,
                    descending: true,
                });
                view.query.offset = 0;
                view.run(window, cx);
            });
        })?;
        cx.wait_for(handle, std::time::Duration::from_secs(5), |_, cx| {
            !view.read(cx).busy()
        })
        .await;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.browse_draft(cx).search, "Tokyo");
                assert_eq!(view.browse_draft(cx).offset, "5000");
                assert_eq!(view.current().browse.search, "London");
                view.discard_filter_drafts(window, cx);
                view.offset
                    .update(cx, |input, cx| input.set_value("12", window, cx));
                view.apply_filter(window, cx);
                assert_eq!(view.query.offset, 12);
                view.cancel(cx);
            });
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Hiding every field keeps restoration available; inspecting a restored field uses its Arrow index.
#[gpui_kit::test]
fn restore_hidden_columns_in_schema_order(cx: &mut TestAppContext) {
    use crate::table::ColumnVisibility;
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            let grid = view.read(cx).table.read(cx).delegate();
            let schema = grid.schema().ok_or("missing preview schema")?;
            let view_id = grid.view_id;
            view.update(cx, |view, cx| {
                for column in 0..schema.fields().len() {
                    view.change_column_visibility(
                        &ColumnVisibility {
                            view_id,
                            columns: [column].into(),
                            show: false,
                        },
                        cx,
                    );
                }
            });
            window.render_frame(cx);
            assert!(window.find("hidden-columns").visible());
            assert!(
                view.read(cx)
                    .table
                    .read(cx)
                    .delegate()
                    .copy_target(0, 0)
                    .is_none()
            );
            view.update(cx, |view, cx| {
                view.change_column_visibility(
                    &ColumnVisibility {
                        view_id,
                        columns: [1].into(),
                        show: true,
                    },
                    cx,
                );
                view.inspect_cell(0, 0, cx);
                assert_eq!(
                    view.inspector.selected.as_ref().map(|value| &value.0),
                    Some(schema.field(1).name())
                );
                view.change_column_visibility(
                    &ColumnVisibility {
                        view_id,
                        columns: [0].into(),
                        show: true,
                    },
                    cx,
                );
                let grid = view.table.read(cx).delegate();
                assert_eq!(grid.visible.as_deref(), Some([0, 1].as_slice()));
            });
            Ok::<_, Box<dyn std::error::Error>>(())
        })??;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A right click on a real table header exposes both directions and the field actions.
#[gpui_kit::test]
async fn right_click_header_opens_field_menu(cx: &mut TestAppContext) {
    use gpui_kit::test::{TestAppContextExt, TestQueryExt};
    let outcome = async {
        let (handle, _) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("col-header", 0usize), cx);
        })?;
        cx.wait_for(handle, std::time::Duration::from_secs(1), |window, _| {
            window.try_find("popup-menu").is_some()
        })
        .await;
        cx.update_window(handle, |_, window, _| {
            for key in [
                "copy.table",
                "copy.json",
                "table.ascending",
                "table.descending",
                "table.copy_name",
                "table.hide_column",
            ] {
                assert!(window.find_by_label(&crate::i18n::tr!(key)).visible());
            }
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Select backwards, toggle out the middle field, then use both batch menu actions.
#[gpui_kit::test]
async fn multiselect_header_actions(cx: &mut TestAppContext) {
    use crate::i18n::tr;
    use gpui_kit::{
        Modifiers, MouseButton,
        test::{TestAppContextExt, TestEventExt, TestQueryExt},
    };
    let outcome = async {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("col-header", 2usize), cx);
            window.click_with_modifiers(
                ("col-header", 0usize),
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
                cx,
            );
            let grid = view.read(cx).table.read(cx).delegate();
            assert_eq!(grid.header_columns, [0, 1, 2].into());
            let mac = cx.platform_info().is_mac();
            window.click_with_modifiers(
                ("col-header", 1usize),
                Modifiers {
                    platform: mac,
                    control: !mac,
                    ..Default::default()
                },
                cx,
            );
            assert_eq!(
                view.read(cx).table.read(cx).delegate().header_columns,
                [0, 2].into()
            );
        })?;
        // Right-clicking a data cell in a selected column keeps both nonadjacent columns.
        cx.update_window(handle, |_, window, cx| window.right_click(cell(0, 2), cx))?;
        cx.wait_for(handle, std::time::Duration::from_secs(1), |window, _| {
            window.try_find_by_label(&tr!("copy.json")).is_some()
        })
        .await;
        let rows = cx.update_window(handle, |_, window, cx| {
            let point = window.find_by_label(&tr!("copy.json")).bounds().center();
            window.pointer_move(point, None, cx);
            window.pointer_down(point, MouseButton::Left, cx);
            window.pointer_up(point, MouseButton::Left, cx);
            view.read(cx)
                .table
                .read(cx)
                .delegate()
                .preview
                .as_ref()
                .map_or(0, |preview| preview.rows)
        })?;
        cx.wait_for(handle, std::time::Duration::from_secs(3), |_, cx| {
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| text.starts_with("{\"id\":"))
        })
        .await;
        cx.update_window(
            handle,
            |_, _, cx| -> Result<(), Box<dyn std::error::Error>> {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .ok_or("missing selection")?;
                let data: serde_json::Value = serde_json::from_str(&text)?;
                assert_eq!(data.as_object().map(|map| map.len()), Some(2));
                assert_eq!(data["id"].as_array().map(Vec::len), Some(rows));
                assert_eq!(data["city"].as_array().map(Vec::len), Some(rows));
                assert_eq!(data["id"][0], 10001);
                assert_eq!(data["city"][0], "Shanghai");
                Ok(())
            },
        )??;
        for action in [tr!("table.copy_names"), tr!("table.hide_columns")] {
            cx.update_window(handle, |_, window, cx| {
                window.right_click(("col-header", 0usize), cx)
            })?;
            cx.wait_for(handle, std::time::Duration::from_secs(1), |window, _| {
                window.try_find("popup-menu").is_some()
            })
            .await;
            cx.update_window(handle, |_, window, cx| {
                assert!(window.try_find_by_label(&tr!("table.ascending")).is_none());
                assert!(window.try_find_by_label(&tr!("table.descending")).is_none());
                let point = window.find_by_label(&action).bounds().center();
                window.pointer_move(point, None, cx);
                window.pointer_down(point, MouseButton::Left, cx);
                window.pointer_up(point, MouseButton::Left, cx);
            })?;
            cx.run_until_parked();
        }
        cx.update_window(handle, |_, _, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("id\ncity")
            );
            let grid = view.read(cx).table.read(cx).delegate();
            assert_eq!(grid.schema_index(0), Some(1));
            assert_eq!(grid.schema_index(1), Some(3));
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Drag and Shift-click both select typed rectangles and publish the appropriate clipboard format.
#[gpui_kit::test]
async fn rectangular_cell_copy(cx: &mut TestAppContext) {
    use crate::i18n::tr;
    use gpui_kit::{
        Modifiers, MouseButton,
        test::{TestAppContextExt, TestEventExt, TestQueryExt},
    };
    let outcome = async {
        let (handle, view) = fixture(cx)?;
        for (drag, label, expected) in [
            (
                true,
                tr!("copy.table"),
                "id\tname\n10001\tOlivia Chen\n10002\tNoah Williams",
            ),
            (
                false,
                tr!("copy.json"),
                r#"{"id":[10001,10002],"name":["Olivia Chen","Noah Williams"]}"#,
            ),
        ] {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                if drag {
                    window.drag_to(cell(1, 1), cell(0, 0), cx);
                } else {
                    window.click(cell(0, 0), cx);
                    window.click_with_modifiers(
                        cell(1, 1),
                        Modifiers {
                            shift: true,
                            ..Default::default()
                        },
                        cx,
                    );
                }
                let table = view.read(cx).table.read(cx);
                assert_eq!(
                    table.selected_cell(),
                    Some(if drag { (1, 1) } else { (0, 0) })
                );
                let range = table.delegate().cell_range;
                assert!(
                    range.is_some_and(|r| r.includes(0, 1) && r.includes(1, 0)),
                    "drag={drag}"
                );
                window.right_click(cell(0, 1), cx);
                assert!(
                    view.read(cx)
                        .table
                        .read(cx)
                        .delegate()
                        .cell_range
                        .is_some_and(|r| r.includes(0, 1)),
                    "after right click drag={drag}"
                );
            })?;
            cx.wait_for(handle, std::time::Duration::from_secs(2), |w, _| {
                w.try_find_by_label(&label).is_some()
            })
            .await;
            cx.update_window(handle, |_, window, cx| {
                assert!(
                    window.try_find_by_label(&tr!("copy.value")).is_none(),
                    "menu drag={drag}"
                );
                let point = window.find_by_label(&label).bounds().center();
                window.pointer_move(point, None, cx);
                window.pointer_down(point, MouseButton::Left, cx);
                window.pointer_up(point, MouseButton::Left, cx);
            })?;
            cx.wait_for(handle, std::time::Duration::from_secs(2), |_, cx| {
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref()
                    == Some(expected)
            })
            .await;
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Paging after a mode round trip during an Apply pages the newly applied query.
///
/// Switching restores the previous applied query as the pending candidate; the page
/// that arrives afterwards becomes the applied query, and Next must page that one.
#[gpui_kit::test]
fn paging_after_switch_uses_applied_query(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.limit
                    .update(cx, |state, cx| state.set_value("5", window, cx));
                view.apply_filter(window, cx);
                view.switch_mode(window, cx);
                view.switch_mode(window, cx);
            });
        })?;
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert_eq!(view.current().browse.limit, Some(5));
                assert!(view.can_turn_page(true, cx));
                view.turn_page(true, window, cx);
                assert_eq!((view.query.limit, view.query.offset), (Some(5), 5));
            });
        })?;
        cx.run_until_parked();
        cx.update(|cx| {
            let browse = &view.read(cx).current().browse;
            assert_eq!((browse.limit, browse.offset), (Some(5), 5));
        });
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A first Browse page still loading keeps the table in its loading state after a mode
/// round trip instead of showing the empty-source text.
#[gpui_kit::test]
fn pending_page_stays_loading_after_switch(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                // No earlier page: the table has nothing to keep showing while loading.
                view.table
                    .update(cx, |table, _| table.delegate_mut().preview = None);
                view.limit
                    .update(cx, |state, cx| state.set_value("5", window, cx));
                view.apply_filter(window, cx);
                view.switch_mode(window, cx);
                view.switch_mode(window, cx);
                assert!(view.busy());
                assert!(view.table.read(cx).delegate().loading);
            });
        })?;
        cx.run_until_parked();
        cx.update(|cx| assert!(!view.read(cx).table.read(cx).delegate().loading));
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Run is ignored while the file is being repaired: the statement does not become the
/// executed one that export and statistics would rerun.
#[gpui_kit::test]
fn run_during_repair_keeps_executed_sql(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.switch_mode(window, cx);
                view.reload.source = Some(view.current().source.id);
                view.sql
                    .update(cx, |editor, cx| editor.set_value("SELECT 2", window, cx));
                view.run_sql(window, cx);
                assert_eq!(view.current().last_sql, None);
                assert!(!view.busy());
                view.reload.source = None;
                view.run_sql(window, cx);
                assert_eq!(view.current().last_sql.as_deref(), Some("SELECT 2"));
            });
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Tab-specific handlers are no-ops once no tab remains, instead of panicking on an index.
///
/// Late events (sort clicks, completions, shortcuts) can arrive after the last tab closes.
#[gpui_kit::test]
fn empty_workspace_ignores_tab_actions(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.tabs.clear();
                view.active_tab = 0;
                view.run(window, cx);
                view.apply_filter(window, cx);
                view.turn_page(true, window, cx);
                view.cancel(cx);
                view.switch_mode(window, cx);
                view.run_sql(window, cx);
                view.toggle_file_info(cx);
                view.close_file_info(cx);
                view.add_filter(window, cx);
                view.discard_filter_drafts(window, cx);
                view.save_session(cx);
                view.restore_session(window, cx);
                view.dismiss(window, cx);
                assert!(view.tabs.is_empty());
                assert!(!view.busy());
                assert!(view.applied_filters_label().is_empty());
            });
            window.render_frame(cx);
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A file change stops the active tab's background mode as well as its displayed one.
///
/// Work running in the hidden mode would otherwise hold an engine slot until the
/// end-of-stream file check failed.
#[gpui_kit::test]
fn changed_file_stops_both_modes_of_active_tab(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, _, cx| {
            view.update(cx, |view, cx| {
                let stamp = view.next_generation();
                let tab = view.current_mut();
                // The tab shows SQL while a Browse page is still loading in the background.
                tab.mode = TabMode::Sql;
                let browse = tab.browse_result.request.restart(stamp);
                let source = tab.source.id;
                view.mark_changed(&[source], cx);
                assert!(browse.check().is_err());
                assert!(!view.current().browse_result.request.busy);
                assert!(view.current().changed);
            });
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Zooming rescales dragged panel sizes and saved column widths by the level ratio,
/// scales table row heights, and returning to actual size restores the originals.
#[gpui_kit::test]
fn zoom_rescales_layout_sizes(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        let before = cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |view, cx| {
                view.table.update(cx, |table, _| {
                    table.delegate_mut().widths = Some(vec![gpui_kit::px(100.); 3]);
                });
                view.current_mut().sql_result.widths = Some(vec![gpui_kit::px(80.)]);
                (view.inspector.width, view.file_info_width, view.sql_height)
            })
        })?;
        // Global observers run when the update's effects flush.
        cx.update(|cx| crate::zoom::set(200, cx));
        cx.update_window(handle, |_, window, cx| {
            let state = view.read(cx);
            assert_eq!(state.zoom_percent, 200);
            assert_eq!(state.inspector.width, before.0 * 2.);
            assert_eq!(state.file_info_width, before.1 * 2.);
            assert_eq!(state.sql_height, before.2 * 2.);
            assert_eq!(
                state.table.read(cx).delegate().widths,
                Some(vec![gpui_kit::px(200.); 3])
            );
            assert_eq!(
                state.current().sql_result.widths,
                Some(vec![gpui_kit::px(160.)])
            );
            assert_eq!(
                crate::zoom::table_size(cx),
                gpui_kit::component::Size::Size(gpui_kit::px(60.))
            );
            window.render_frame(cx);
        })?;
        cx.update(|cx| crate::zoom::set(crate::zoom::ACTUAL, cx));
        cx.update(|cx| {
            let state = view.read(cx);
            assert_eq!(
                (
                    state.inspector.width,
                    state.file_info_width,
                    state.sql_height
                ),
                before
            );
            assert_eq!(
                state.table.read(cx).delegate().widths,
                Some(vec![gpui_kit::px(100.); 3])
            );
        });
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// The platform zoom shortcuts (Cmd on macOS, Ctrl elsewhere) step through the levels
/// and reset to actual size, from the grid and from a focused text input; the View
/// menu's preset action sets a level directly.
#[gpui_kit::test]
fn zoom_shortcuts_and_presets_set_level(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update(crate::zoom::init);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("secondary-=", cx);
            assert_eq!(crate::zoom::percent_of(cx), 110);
            window.press("secondary-+", cx);
            assert_eq!(crate::zoom::percent_of(cx), 125);
            window.press("secondary--", cx);
            window.press("secondary--", cx);
            window.press("secondary--", cx);
            assert_eq!(crate::zoom::percent_of(cx), 90);
            view.update(cx, |view, cx| {
                view.limit.read(cx).focus_handle(cx).focus(window, cx)
            });
            window.press("secondary-0", cx);
            assert_eq!(crate::zoom::percent_of(cx), crate::zoom::ACTUAL);
        })?;
        // The View menu's preset items jump straight to their level.
        cx.dispatch_action(handle, crate::zoom::SetZoom(175));
        assert_eq!(cx.update(|cx| crate::zoom::percent_of(cx)), 175);
        cx.dispatch_action(handle, crate::zoom::SetZoom(75));
        assert_eq!(cx.update(|cx| crate::zoom::percent_of(cx)), 75);
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Release feed answering with a fixed outcome, so update checks never use the network.
/// Its releases cannot be installed.
struct FixedFeed(fn() -> Result<rowglide_core::Release, rowglide_core::UpdateError>);

impl rowglide_core::ReleaseFeed for FixedFeed {
    /// Return the fixed outcome.
    fn latest(&self) -> Result<rowglide_core::Release, rowglide_core::UpdateError> {
        (self.0)()
    }

    /// Refuse, as if the release had no file for this platform.
    fn installable(&self, _: &rowglide_core::Release) -> Result<(), rowglide_core::UpdateError> {
        Err(rowglide_core::UpdateError::NoPackage)
    }

    /// Refuse, as if the release had no file for this platform.
    fn stage(
        &self,
        _: &rowglide_core::Release,
        _: &dyn Fn(u64, u64),
        _: &Cancellation,
    ) -> Result<Box<dyn rowglide_core::StagedUpdate>, rowglide_core::UpdateError> {
        Err(rowglide_core::UpdateError::NoPackage)
    }
}

/// Record of what happened to staged updates: one entry per `install`, holding its
/// `relaunch` flag.
type Installs = Arc<std::sync::Mutex<Vec<bool>>>;

/// Release feed that installs any release: staging reports progress, honours
/// cancellation and yields a `RecordedUpdate`.
struct InstallingFeed(Installs);

impl rowglide_core::ReleaseFeed for InstallingFeed {
    /// The newer release.
    fn latest(&self) -> Result<rowglide_core::Release, rowglide_core::UpdateError> {
        newer_release()
    }

    /// Accept every release.
    fn installable(&self, _: &rowglide_core::Release) -> Result<(), rowglide_core::UpdateError> {
        Ok(())
    }

    /// Report the whole file as received and stage it unless cancelled.
    fn stage(
        &self,
        release: &rowglide_core::Release,
        progress: &dyn Fn(u64, u64),
        cancel: &Cancellation,
    ) -> Result<Box<dyn rowglide_core::StagedUpdate>, rowglide_core::UpdateError> {
        cancel
            .check()
            .map_err(|_| rowglide_core::UpdateError::Cancelled)?;
        progress(10, 10);
        Ok(Box::new(RecordedUpdate(
            release.version.clone(),
            self.0.clone(),
        )))
    }
}

/// Staged update that records its installation instead of replacing anything.
struct RecordedUpdate(rowglide_core::Version, Installs);

impl rowglide_core::StagedUpdate for RecordedUpdate {
    /// The staged version.
    fn version(&self) -> &rowglide_core::Version {
        &self.0
    }

    /// Record the `relaunch` flag.
    fn install(self: Box<Self>, relaunch: bool) -> Result<(), rowglide_core::UpdateError> {
        if let Ok(mut installs) = self.1.lock() {
            installs.push(relaunch);
        }
        Ok(())
    }
}

/// A release far newer than any build of this crate.
fn newer_release() -> Result<rowglide_core::Release, rowglide_core::UpdateError> {
    Ok(rowglide_core::Release {
        version: rowglide_core::Version::parse("999.0.0")?,
        name: "RowGlide v999.0.0".into(),
        page: "https://github.com/Yousa-Mirage/RowGlide/releases/tag/v999.0.0".into(),
        notes: "- Notes".into(),
        assets: Vec::new(),
    })
}

/// A release equal to the running build.
fn same_release() -> Result<rowglide_core::Release, rowglide_core::UpdateError> {
    Ok(rowglide_core::Release {
        version: rowglide_core::Version::parse(env!("CARGO_PKG_VERSION"))?,
        name: "current".into(),
        page: "https://github.com/Yousa-Mirage/RowGlide/releases/tag/current".into(),
        notes: String::new(),
        assets: Vec::new(),
    })
}

/// A lookup that timed out.
fn failed_lookup() -> Result<rowglide_core::Release, rowglide_core::UpdateError> {
    Err(rowglide_core::UpdateError::Timeout)
}

/// Whether a check started with `start` in a fresh workspace ends with a dialog open.
fn check_shows_dialog(
    feed: fn() -> Result<rowglide_core::Release, rowglide_core::UpdateError>,
    manual: bool,
    cx: &mut TestAppContext,
) -> Result<bool, Box<dyn std::error::Error>> {
    use gpui_kit::component::WindowExt;
    let (handle, _) = fixture(cx)?;
    cx.update(|cx| crate::updates::init(Arc::new(FixedFeed(feed)), cx));
    if manual {
        cx.dispatch_action(handle, crate::updates::CheckForUpdates);
    } else {
        cx.update_window(handle, |_, window, cx| {
            crate::updates::check(false, window, cx)
        })?;
    }
    cx.run_until_parked();
    let shown = cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))?;
    // Close the window so the next scenario's manual check reports in its own window.
    cx.update_window(handle, |_, window, _| window.remove_window())?;
    cx.run_until_parked();
    Ok(shown)
}

/// A newer release is always shown; "up to date" and failures only after a manual
/// check, so an automatic check at startup stays quiet unless there is an update.
#[gpui_kit::test]
fn update_checks_report_by_outcome_and_trigger(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        for (case, (feed, manual, shown)) in [
            (newer_release as fn() -> _, true, true),
            (newer_release, false, true),
            (same_release, true, true),
            (same_release, false, false),
            (failed_lookup, true, true),
            (failed_lookup, false, false),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(check_shows_dialog(feed, manual, cx)?, shown, "case {case}");
        }
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// The startup-check menu item toggles the choice, persists it and is reloaded; it
/// starts off without a saved choice.
#[gpui_kit::test]
fn startup_check_choice_persists(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let preferences = Arc::new(rowglide_core::Preferences::at(directory.path().into()));
        let (handle, _) = fixture(cx)?;
        cx.update(|cx| {
            crate::preferences::install(preferences.clone(), cx);
            crate::updates::init(Arc::new(FixedFeed(failed_lookup)), cx);
        });
        assert!(!cx.update(|cx| crate::updates::automatic(cx)));
        cx.dispatch_action(handle, crate::updates::ToggleAutomaticCheck);
        assert!(cx.update(|cx| crate::updates::automatic(cx)));
        assert_eq!(
            preferences
                .read(rowglide_core::Setting::UpdateCheck)
                .as_deref(),
            Some("on")
        );
        cx.update(|cx| crate::updates::init(Arc::new(FixedFeed(failed_lookup)), cx));
        assert!(cx.update(|cx| crate::updates::automatic(cx)));
        cx.dispatch_action(handle, crate::updates::ToggleAutomaticCheck);
        assert!(!cx.update(|cx| crate::updates::automatic(cx)));
        assert_eq!(
            preferences
                .read(rowglide_core::Setting::UpdateCheck)
                .as_deref(),
            Some("off")
        );
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Downloading stages the update and offers the restart; a manual check then shows
/// the ready update instead of checking again, and quitting installs it without
/// relaunching. A cancelled download returns to idle and installs nothing.
#[gpui_kit::test]
fn downloads_stage_updates_that_install_on_quit(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let installs = Installs::default();
        let (handle, _) = fixture(cx)?;
        cx.update(|cx| crate::updates::init(Arc::new(InstallingFeed(installs.clone())), cx));

        // Cancelled before the worker runs: back to idle, nothing staged.
        cx.update_window(handle, |_, window, cx| {
            crate::updates::start_download(newer_release()?, window, cx);
            crate::updates::cancel_download(cx);
            Ok::<_, rowglide_core::UpdateError>(())
        })??;
        assert_eq!(
            cx.update(|cx| crate::updates::install_state(cx)),
            "downloading"
        );
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| crate::updates::install_state(cx)), "idle");
        assert!(!cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))?);

        // A finished download replaces the progress dialog with the ready dialog.
        cx.update_window(handle, |_, window, cx| {
            crate::updates::start_download(newer_release()?, window, cx);
            Ok::<_, rowglide_core::UpdateError>(())
        })??;
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| crate::updates::install_state(cx)), "ready");
        assert!(cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))?);
        cx.update_window(handle, |_, window, cx| window.close_dialog(cx))?;

        // A manual check reopens the ready dialog without starting a lookup.
        cx.dispatch_action(handle, crate::updates::CheckForUpdates);
        cx.run_until_parked();
        assert!(cx.update_window(handle, |_, window, cx| window.has_active_dialog(cx))?);
        assert_eq!(cx.update(|cx| crate::updates::install_state(cx)), "ready");

        cx.update(crate::updates::install_on_quit);
        assert_eq!(cx.update(|cx| crate::updates::install_state(cx)), "idle");
        assert_eq!(
            installs.lock().map(|installs| installs.clone()).ok(),
            Some(vec![false])
        );
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// A cell's quick filter is offered only in Browse, appended once to the drafts and
/// applied from the first page; a request from a stale table session is ignored.
#[gpui_kit::test]
async fn cell_quick_filter_applies_exact_value(cx: &mut TestAppContext) {
    use gpui_kit::test::TestAppContextExt;
    use rowglide_core::{CompareOp, FilterCondition, FilterValue};
    let outcome = async {
        let (window, view) = fixture(cx)?;
        let condition = cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.offset
                    .update(cx, |state, cx| state.set_value("1000", window, cx));
                let grid = view.table.read(cx).delegate();
                let target = grid.copy_target(0, 2);
                let filters = grid
                    .quick_filters(2, target.as_ref())
                    .ok_or("Expected quick filters for a text cell")?;
                let [keep, exclude] = filters.conditions;
                let FilterCondition::Compare {
                    column: 2,
                    op: CompareOp::Equals,
                    value: FilterValue::Text(city),
                } = &keep
                else {
                    return Err(format!("Unexpected condition {keep:?}").into());
                };
                assert!(!city.is_empty());
                assert!(matches!(
                    exclude,
                    FilterCondition::Compare {
                        op: CompareOp::NotEquals,
                        ..
                    }
                ));
                // A request from an earlier table session changes nothing.
                view.quick_filter(
                    &crate::table::FilterRequested {
                        view_id: filters.view_id.wrapping_add(1),
                        condition: keep.clone(),
                    },
                    window,
                    cx,
                );
                assert!(view.current().drafts.filters.is_empty());
                assert!(!view.busy());
                let request = crate::table::FilterRequested {
                    view_id: filters.view_id,
                    condition: keep.clone(),
                };
                view.quick_filter(&request, window, cx);
                assert!(view.busy());
                assert_eq!(view.query.offset, 0);
                assert_eq!(view.current().drafts.filters.len(), 1);
                Ok::<_, Box<dyn std::error::Error>>(keep)
            })
        })??;
        cx.wait_for(window, std::time::Duration::from_secs(5), |_, cx| {
            !view.read(cx).busy()
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(!view.error, "{}", view.status);
                assert_eq!(
                    view.current().browse.filters,
                    vec![condition.clone().into()]
                );
                assert_eq!(view.current().browse.offset, 0);
                let grid = view.table.read(cx).delegate();
                let rows = grid.preview.as_ref().map_or(0, |preview| preview.rows);
                assert!(rows > 0);
                for row in 0..rows {
                    let target = grid.copy_target(row, 2);
                    let filters = grid.quick_filters(2, target.as_ref());
                    assert_eq!(
                        filters.map(|filters| filters.conditions[0].clone()),
                        Some(condition.clone())
                    );
                }
                // Choosing the same value again does not duplicate the condition.
                let request = crate::table::FilterRequested {
                    view_id: grid.view_id,
                    condition: condition.clone(),
                };
                view.quick_filter(&request, window, cx);
                assert_eq!(view.current().drafts.filters.len(), 1);
                // SQL results have no source columns to filter.
                view.table
                    .update(cx, |table, _| table.delegate_mut().sortable = false);
                let grid = view.table.read(cx).delegate();
                assert!(
                    grid.quick_filters(2, grid.copy_target(0, 2).as_ref())
                        .is_none()
                );
            });
        })?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Default-program access returning a fixed outcome and counting requests.
struct FixedDefaultApp {
    /// Produces the outcome of each request.
    outcome: fn() -> Result<rowglide_core::DefaultAppOutcome, rowglide_core::DefaultAppError>,
    /// Number of requests made.
    requests: Arc<std::sync::atomic::AtomicUsize>,
}

impl rowglide_core::DefaultApp for FixedDefaultApp {
    /// Count the request and return the fixed outcome.
    fn make_default(
        &self,
    ) -> Result<rowglide_core::DefaultAppOutcome, rowglide_core::DefaultAppError> {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        (self.outcome)()
    }
}

/// The menu command asks the system once even when repeated while running, explains
/// every kind of outcome in a dialog, and can be used again afterwards.
#[gpui_kit::test]
fn default_app_command_reports_every_outcome(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt;
    use rowglide_core::{DefaultAppError, DefaultAppOutcome};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let outcomes: [fn() -> Result<DefaultAppOutcome, DefaultAppError>; 3] = [
            || Ok(DefaultAppOutcome::Set),
            || {
                Ok(DefaultAppOutcome::ChooseInSettings {
                    page: "ms-settings:defaultapps".into(),
                })
            },
            || Err(DefaultAppError::Refused(vec!["CSV"])),
        ];
        for outcome in outcomes {
            let (handle, _) = fixture(cx)?;
            let requests = Arc::new(AtomicUsize::new(0));
            let system = Arc::new(FixedDefaultApp {
                outcome,
                requests: requests.clone(),
            });
            cx.update(|cx| crate::default_app::init(system, cx));
            for expected in [1, 2] {
                cx.update_window(handle, |_, window, cx| {
                    window.dispatch_action(Box::new(crate::default_app::MakeDefaultApp), cx);
                    window.dispatch_action(Box::new(crate::default_app::MakeDefaultApp), cx);
                })?;
                cx.run_until_parked();
                let shown = cx.update_window(handle, |_, window, cx| {
                    let shown = window.has_active_dialog(cx);
                    window.close_all_dialogs(cx);
                    shown
                })?;
                assert!(shown);
                assert_eq!(requests.load(Ordering::Relaxed), expected);
            }
            cx.update_window(handle, |_, window, _| window.remove_window())?;
            cx.run_until_parked();
        }
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}
