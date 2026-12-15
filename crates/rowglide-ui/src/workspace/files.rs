//! Native file selection, external drops, startup paths and shared background inspection.

#[cfg(test)]
mod tests;

use super::Status;
use crate::i18n::tr;

use super::{Workspace, state::TabState};
use gpui_kit::base::TestSupportExt;
use gpui_kit::component::{
    ActiveTheme, Sizable, WindowExt, button::Button, notification::Notification,
};
use gpui_kit::*;
use rowglide_core::Cancellation;
use std::path::PathBuf;

/// Identifies the latest file-opening failure notification independently of query status.
struct OpenFailure;

impl Workspace {
    /// Forward OS file paths to the shared asynchronous opener without inspecting the filesystem.
    /// Empty payloads are harmless; backend validation reports directories and unsupported files.
    /// GPUI invokes this only when an external file drag is submitted inside the workspace.
    pub(super) fn drop_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_paths(paths.paths().to_vec(), window, cx);
    }

    /// Open the paths the operating system sends, for as long as the window lives.
    ///
    /// Requests queued before the window existed are handled first. Requests waiting
    /// together are merged into one batch, because each `open_paths` call cancels the
    /// inspection started by the previous one. Each batch brings the window to the
    /// front. The loop ends when the queue's sender is dropped or the workspace closes.
    pub(crate) fn follow_open_requests(
        &mut self,
        requests: async_channel::Receiver<Vec<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(mut paths) = requests.recv().await {
                while let Ok(more) = requests.try_recv() {
                    paths.extend(more);
                }
                let opened = this.update_in(cx, |this, window, cx| {
                    window.activate_window();
                    this.open_paths(paths, window, cx);
                });
                if opened.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Render a layout-neutral hint only while OS file paths hover over the workspace.
    /// GPUI owns drag lifetime, so leaving or ending a drag clears this without retained UI state.
    /// Internal divider drags use another payload type and never activate this overlay.
    pub(super) fn render_file_drop_hint(&self, cx: &App) -> impl IntoElement {
        div()
            .id("file-drop-hint")
            .test_support()
            .absolute()
            .inset_0()
            .border_2()
            .border_color(cx.theme().ring)
            .opacity(0.)
            .drag_over::<ExternalPaths>(|style, _, _, _| style.opacity(1.))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(cx.theme().popover)
                    .text_color(cx.theme().popover_foreground)
                    .child(tr!("files.drop")),
            )
    }

    /// Close one source tab, cancelling active work and releasing its retained results.
    /// Closing an inactive tab preserves the current query and drafts. The active tab
    /// falls forward to its right neighbor, then left, or back to the empty view.
    /// Independent clipboard work may retain its captured value until copying finishes.
    pub(super) fn close_tab(&mut self, source: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| tab.source.id == source) else {
            return;
        };
        if let Err(error) = self.backend.close(source) {
            self.status = Status::Close(error.into());
            self.error = true;
            cx.notify();
            return;
        }

        self.reload.revision += 1;
        if self.reload.source == Some(source) {
            self.reload.cancel.cancel();
            self.reload.task = None;
            self.reload.source = None;
        }
        let was_active = index == self.active_tab;
        if was_active {
            // The removed tab's requests cancel themselves when dropped below.
            self.sizing_task = None;
            self.close_file_info(cx);
            self.inspector.selected = None;
            self.inspector.pending_cell = None;
            self.inspector.expanded.clear();
            self.table.update(cx, |table, cx| {
                table.delegate_mut().clear_cell_range();
                table.clear_selection(cx);
                let grid = table.delegate_mut();
                grid.visible = None;
                grid.clear_headers();
                grid.view_id += 1;
                grid.widths = None;
                grid.preview = None;
                grid.sql_result = None;
                grid.sql_snapshot = None;
                grid.loading = false;
                grid.sort = None;
                table.refresh(cx);
            });
        }

        super::state::remove_tab(&mut self.tabs, &mut self.active_tab, index);
        if self.tabs.is_empty() {
            self.refresh_file_menu(cx);
            self.filter_editors.clear();
            self.query = Default::default();
            self.sql_open = false;
            self.error = false;
            self.status = Status::Message("common.ready");
            self.search
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.limit
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.offset
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.sql
                .update(cx, |state, cx| state.set_value("", window, cx));
        } else if was_active {
            self.restore_session(window, cx);
            self.refresh_file_info(cx);
        }
        if was_active {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    /// Build the shared Open files button and wire it to native path selection.
    pub(super) fn render_open_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Button::new("open-files")
            .track_focus(&self.open_focus)
            .small()
            .label(tr!("files.open"))
            .on_click(cx.listener(|this, _, window, cx| this.open_files(window, cx)))
    }

    /// Choose local files; each accepted file opens in its own tab.
    pub(super) fn open_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_and_open(false, window, cx);
    }

    /// Choose folders; each accepted folder opens as one Parquet dataset tab.
    pub(super) fn open_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt_and_open(true, window, cx);
    }

    /// Show the native picker for files or, when `folders`, folders only, and pass the
    /// accepted paths to the shared background opener.
    ///
    /// The two kinds are never mixed in one picker: what the user picks decides whether
    /// a path is a single file or a dataset. Opening a picker cancels earlier inspection;
    /// cancelled or superseded pickers do not change tabs. Picker failures are displayed
    /// only for the current request.
    fn prompt_and_open(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.column_picker = None;
        self.opening_cancel.cancel();
        cx.notify();
        self.opening_cancel = Cancellation::default();
        let cancel = self.opening_cancel.clone();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some(if folders {
                tr!("files.folder_prompt")
            } else {
                tr!("files.prompt")
            }),
        });
        cx.spawn_in(window, async move |this, cx| {
            let selected = paths.await;
            if cancel.check().is_err() {
                return;
            }
            let paths = match selected {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => return,
                error => {
                    let _ = this.update(cx, |this, cx| {
                        this.status = Status::Picker(format!("{error:?}"));
                        this.error = true;
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.open_paths(paths, window, cx);
            });
        })
        .detach();
    }

    /// Inspect picker, dropped or startup paths off the GUI thread, then activate the last success.
    ///
    /// Empty input is a no-op. New work cancels previous inspection and ignores stale
    /// completion. Canonical duplicate sources reuse tabs; per-file failures are
    /// collected for display without preventing other files from opening. Activation
    /// saves the current session and uses its normal query-cancellation lifecycle.
    /// Successful activation reveals the tab and focuses the grid. Failures remain in a
    /// notification that fades out after five seconds, so a sibling file's query cannot
    /// overwrite their report while it is shown.
    pub(super) fn open_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.column_picker = None;
        self.opening_cancel.cancel();
        cx.notify();
        self.opening_cancel = Cancellation::default();
        let cancel = self.opening_cancel.clone();
        let backend = self.backend.clone();
        let recent = self.recent.store.clone();
        let large_file_bytes = self.large_file_bytes;
        let selections = crate::preferences::get(cx).column_selections();
        if self.tabs.is_empty() {
            self.status = Status::Message("files.inspecting");
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let mut results = Vec::new();
            for path in paths {
                if cancel.check().is_err() {
                    return;
                }
                let worker_backend = backend.clone();
                let worker_cancel = cancel.clone();
                let input = path.clone();
                let document = selections.clone();
                let choices = cx
                    .background_executor()
                    .spawn(async move {
                        let open = worker_backend.sources();
                        if !super::columns::needs_choice(&input, &open, large_file_bytes) {
                            return Ok(None);
                        }
                        let names = worker_backend.columns(&input, &worker_cancel)?;
                        let settings = super::columns::Preference::for_path(&input, document);
                        let saved = settings.as_ref().and_then(|s| s.read());
                        Ok::<_, rowglide_core::QueryError>(Some((names, settings, saved)))
                    })
                    .await;
                if cancel.check().is_err() {
                    return;
                }
                let decision = match choices {
                    Err(error) => {
                        results.push((path, Err(error)));
                        continue;
                    }
                    Ok(None) => None,
                    Ok(Some((names, settings, saved))) => {
                        let (send, receive) = tokio::sync::oneshot::channel();
                        if this
                            .update(cx, |view, cx| {
                                view.column_picker = Some(super::columns::ColumnPicker::new(
                                    &path, names, saved, send,
                                ));
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        match cancel.until_cancelled(receive).await {
                            Ok(Ok(Some(choice))) => Some((choice, settings)),
                            Ok(_) => continue,
                            Err(_) => return,
                        }
                    }
                };
                let worker_backend = backend.clone();
                let worker_cancel = cancel.clone();
                let history = recent.clone();
                let input = path.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let source = match decision {
                            Some(((names, remember), settings)) => {
                                let source = worker_backend.open_columns(
                                    &input,
                                    names.clone(),
                                    worker_cancel.clone(),
                                )?;
                                worker_cancel.check()?;
                                if let Some(settings) = settings
                                    && let Err(error) = settings.write(remember.then_some(names))
                                {
                                    eprintln!("{error}");
                                }
                                source
                            }
                            None => worker_backend.open(&input, worker_cancel.clone())?,
                        };
                        if worker_cancel.check().is_ok()
                            && let Some(history) = history
                            && let Err(error) = history.record(&input)
                        {
                            eprintln!("{error}");
                        }
                        Ok(source)
                    })
                    .await;
                results.push((path, result));
            }
            let recent_files = cx
                .background_executor()
                .spawn(async move {
                    recent.and_then(|recent| recent.entries().map_err(|e| eprintln!("{e}")).ok())
                })
                .await;
            if cancel.check().is_err() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.recent.revision += 1;
                let history_changed = recent_files.is_some_and(|entries| {
                    if this.recent.files == entries {
                        return false;
                    }
                    this.recent.files = entries;
                    true
                });
                let had_tabs = !this.tabs.is_empty();
                let mut opened = None;
                let mut errors = Vec::new();
                let mut widened = Vec::new();
                // A duplicate open may finish after its tab was explicitly closed.
                let registered = this.backend.sources();
                for (path, result) in results {
                    match result {
                        Ok(source) => {
                            if !registered.iter().any(|file| file.id == source.id) {
                                continue;
                            }
                            let index = if let Some(index) =
                                this.tabs.iter().position(|tab| tab.source.id == source.id)
                            {
                                index
                            } else {
                                if source.extra_columns > 0 {
                                    widened.push(source.name.clone());
                                }
                                this.tabs.push(TabState::new(source));
                                this.tabs.len() - 1
                            };
                            opened = Some(index);
                        }
                        Err(error) => errors.push((path, error)),
                    }
                }
                if let Some(index) = opened {
                    if !had_tabs {
                        this.active_tab = index;
                        this.restore_session(window, cx);
                    } else if index != this.active_tab {
                        this.switch_tab(index, window, cx);
                    } else if this
                        .active_tab()
                        .is_some_and(|tab| !tab.browse_result.initialized)
                    {
                        this.restore_session(window, cx);
                    }
                    this.tabs_scroll.scroll_to_item(index);
                    this.focus_content(window, cx);
                }
                if !widened.is_empty() {
                    super::freshness::show_extra_columns(&widened, false, window, cx);
                }
                if history_changed || (!had_tabs && opened.is_some()) {
                    this.refresh_file_menu(cx);
                }
                if !errors.is_empty() {
                    let (title, message) = super::status::open_failure(&errors);
                    if !this.busy() {
                        this.status = Status::Open(errors.into());
                        this.error = true;
                    }
                    // Keep opening failures independent of an in-flight query's status.
                    // The notification fades out after gpui-kit's 5 s autohide delay; the
                    // status line keeps the failure afterwards when no query is running.
                    window.push_notification(
                        Notification::error(message)
                            .title(title)
                            .id::<OpenFailure>(),
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }
}
