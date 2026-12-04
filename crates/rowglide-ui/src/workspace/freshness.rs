//! Low-frequency metadata checks and explicit, transactional source reloads.

#[cfg(test)]
mod tests;

use super::{
    Workspace,
    state::{TabMode, TabState},
};
use crate::i18n::tr;
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable, WindowExt, button::Button, notification::Notification,
};
use gpui_kit::*;
use rowglide_core::Cancellation;
use std::time::Duration;

/// Explicit source reload lifecycle plus invalidation of background metadata samples.
#[derive(Default)]
pub(super) struct ReloadState {
    /// Reload completion; old visible results survive until it succeeds.
    pub(super) task: Option<Task<()>>,
    /// Cancels pending engine admission when reloading stops or the workspace closes.
    pub(super) cancel: Cancellation,
    /// Source ID being reloaded; prevents duplicate reloads and handles tab closure.
    pub(super) source: Option<usize>,
    /// Invalidates metadata samples started before a reload or source closure.
    pub(super) revision: u64,
}

/// Stable notification identity for a failed explicit reload.
struct ReloadFailure;

impl Workspace {
    /// Check all live, unchanged sources serially every three seconds off the GUI thread.
    /// No engine permit, file reads or per-tab task is required. Revision checks discard
    /// samples that overlap reload/closure. Dropping the workspace stops future polls.
    pub(super) fn watch_sources(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let Ok((backend, sources, revision)) = this.update(cx, |this, _| {
                    (
                        this.backend.clone(),
                        this.tabs
                            .iter()
                            .filter(|tab| !tab.changed)
                            .map(|tab| tab.source.id)
                            .collect::<Vec<_>>(),
                        this.reload.revision,
                    )
                }) else {
                    break;
                };
                let changed = cx
                    .background_executor()
                    .spawn(async move {
                        sources
                            .into_iter()
                            .filter(|id| {
                                // A failed check also means freshness cannot be guaranteed.
                                backend.source_changed(*id).unwrap_or(true)
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if this.reload.revision == revision {
                            this.mark_changed(&changed, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    /// Latch warnings per source and cancel reads while preserving retained data.
    ///
    /// The active tab's displayed mode cancels through the normal UI path; its other
    /// mode and hidden changed tabs stop their requests directly. Closed IDs and repeated
    /// samples do nothing; inactive tabs keep their own warning.
    pub(super) fn mark_changed(&mut self, sources: &[usize], cx: &mut Context<Self>) {
        let mut active_changed = false;
        let stamp = self.next_generation();
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if sources.contains(&tab.source.id) && !tab.changed {
                tab.changed = true;
                if index == self.active_tab {
                    active_changed = true;
                    tab.stop_mode(tab.mode.other(), stamp);
                } else {
                    tab.stop_mode(TabMode::Browse, stamp);
                    tab.stop_mode(TabMode::Sql, stamp);
                }
            }
        }
        if active_changed {
            if self.busy() {
                self.cancel(cx);
            }
            self.close_file_info(cx);
        }
        if !sources.is_empty() {
            cx.notify();
        }
    }

    /// Display a persistent, nonmodal freshness warning independent of query/clipboard status.
    pub(super) fn render_source_warning(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_4()
            .py_1()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_3()
            .bg(cx.theme().muted)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(div().flex_1().child(tr!("files.changed")))
            .child(
                Button::new("reload-source")
                    .small()
                    .label(if self.reload.source.is_some() {
                        tr!("files.reload.source")
                    } else {
                        tr!("files.reload")
                    })
                    .disabled(self.reload.source.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.reload_source(window, cx))),
            )
    }

    /// Reinspect the active source in the background and replace its sessions only on success.
    /// Failure preserves old results and the warning and shows a short notification that
    /// fades out after five seconds. Successful reload starts a fresh Browse
    /// page and keeps the SQL draft, but never automatically reruns user SQL. Closed tabs and
    /// cancelled reloads cannot be recreated by a late completion.
    pub(super) fn reload_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() || self.reload.source.is_some() {
            return;
        }
        window.remove_notification::<ReloadFailure>(cx);
        self.save_session(cx);
        // Work against the old registration must not land after the source is replaced.
        self.stop_requests(self.active_tab);
        self.close_file_info(cx);
        let Some(source) = self.active_tab().map(|tab| tab.source.id) else {
            return;
        };
        self.reload.source = Some(source);
        self.reload.revision += 1;
        self.reload.cancel = Cancellation::default();
        let cancel = self.reload.cancel.clone();
        let backend = self.backend.clone();
        self.reload.task = Some(cx.spawn_in(window, async move |this, cx| {
            let worker_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { backend.reload(source, worker_cancel) })
                .await;
            if cancel.check().is_err() {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload.revision += 1;
                this.reload.source = None;
                let Some(index) = this.tabs.iter().position(|tab| tab.source.id == source) else {
                    return;
                };
                match result {
                    Ok(source) => {
                        // Capture edits made while inspection ran, including the active SQL draft.
                        if index == this.active_tab {
                            this.save_session(cx);
                        }
                        let sql = this.tabs[index].sql.clone();
                        this.tabs[index] = TabState::new(source);
                        this.tabs[index].sql = sql;
                        if index == this.active_tab {
                            this.restore_session(window, cx);
                            this.focus_content(window, cx);
                        }
                    }
                    Err(error) => {
                        this.tabs[index].changed = true;
                        // Fades out after 5 s; the changed-file banner keeps offering reload.
                        window.push_notification(
                            Notification::error(crate::i18n::brief(&crate::i18n::query_error(
                                &error,
                            )))
                            .title(crate::i18n::tr_string!(
                                "errors.reload_one",
                                name = this.tabs[index].source.name.as_str()
                            ))
                            .id::<ReloadFailure>(),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
        // Move the saved snapshot back to the table while inspection runs.
        self.restore_session(window, cx);
        cx.notify();
    }
}
