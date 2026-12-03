//! File-specific column choices made before any data query or source registration.

use super::Workspace;
use crate::i18n::tr;
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
};
use gpui_kit::*;
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};
use tokio::sync::oneshot;

/// Parquet files larger than this ask which columns to load before registration.
pub(super) const LARGE_FILE_BYTES: u64 = 1 << 30;

/// Decide whether opening `path` should first ask which columns to load.
///
/// Only Parquet files larger than `threshold` bytes that are not already open qualify.
/// Blocking filesystem metadata reads happen here, so call off the GUI thread.
/// Unreadable paths skip the picker so that `Backend::open` reports the real error.
pub(super) fn needs_choice(path: &Path, open: &[rowglide_core::Source], threshold: u64) -> bool {
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    rowglide_core::SourceFormat::from_path(&canonical) == Some(rowglide_core::SourceFormat::Parquet)
        && canonical
            .metadata()
            .is_ok_and(|metadata| metadata.len() > threshold)
        && !open
            .iter()
            .any(|source| source.path.as_deref() == Some(canonical.as_path()))
}

/// Stored selections keyed by canonical source path, independent of file tabs.
pub(super) struct Preference {
    /// Path to the preferences document in the platform configuration directory.
    document: PathBuf,
    /// Canonical path identifying the chosen file.
    key: PathBuf,
}

impl Preference {
    /// Resolve the file identity on the background opener thread.
    pub(super) fn for_path(path: &Path) -> Option<Self> {
        Some(Self {
            document: dirs::config_dir()?.join("rowglide/column-selections.json"),
            key: path.canonicalize().ok()?,
        })
    }

    /// Load persisted names; a missing document is the normal first-run state.
    fn entries(&self) -> io::Result<HashMap<PathBuf, Vec<String>>> {
        match fs::File::open(&self.document) {
            Ok(file) => Ok(serde_json::from_reader(file)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(e),
        }
    }

    /// Retrieve this file's selection, allowing an unreadable preference to be ignored.
    pub(super) fn read(&self) -> Option<Vec<String>> {
        self.entries()
            .map_err(|e| eprintln!("{e}"))
            .ok()?
            .remove(&self.key)
    }

    /// Atomically update or forget one file without discarding other file preferences.
    pub(super) fn write(&self, names: Option<Vec<String>>) -> io::Result<()> {
        let mut entries = self.entries()?;
        if let Some(names) = names {
            entries.insert(self.key.clone(), names);
        } else if entries.remove(&self.key).is_none() {
            return Ok(());
        }
        let parent = self
            .document
            .parent()
            .ok_or_else(|| io::Error::other("Invalid settings directory"))?;
        fs::create_dir_all(parent)?;
        let file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&file, &entries)?;
        file.persist(&self.document).map_err(|e| e.error)?;
        Ok(())
    }
}

/// One pending choice; cancelling it skips this file in a multi-file open.
pub(super) struct ColumnPicker {
    /// File name displayed above the list.
    file: String,
    /// Available top-level fields in physical file order.
    columns: Vec<String>,
    /// Draft flags parallel to the column names.
    selected: Vec<bool>,
    /// Whether confirmation should persist the selected names.
    remember: bool,
    /// Single-use channel returning the decision to the waiting opener.
    reply: oneshot::Sender<Option<(Vec<String>, bool)>>,
}

impl ColumnPicker {
    /// Match remembered names against current metadata; new columns stay unchecked.
    pub(super) fn new(
        path: &Path,
        columns: Vec<String>,
        saved: Option<Vec<String>>,
        reply: oneshot::Sender<Option<(Vec<String>, bool)>>,
    ) -> Self {
        let saved = saved.map(|names| names.into_iter().collect::<HashSet<_>>());
        let selected = columns
            .iter()
            .map(|name| saved.as_ref().is_none_or(|names| names.contains(name)))
            .collect();
        Self {
            file: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            columns,
            selected,
            remember: saved.is_some(),
            reply,
        }
    }
}

impl Workspace {
    /// Toggle all draft flags without starting a query.
    fn select_all_columns(&mut self, selected: bool, cx: &mut Context<Self>) {
        if let Some(picker) = &mut self.column_picker {
            picker.selected.fill(selected);
            cx.notify();
        }
    }

    /// Resolve the pending open and drop all UI state associated with its picker.
    fn finish_picker(&mut self, apply: bool, cx: &mut Context<Self>) {
        if let Some(picker) = self.column_picker.take() {
            let choice = apply.then(|| {
                (
                    picker
                        .columns
                        .into_iter()
                        .zip(picker.selected)
                        .filter_map(|(name, checked)| checked.then_some(name))
                        .collect(),
                    picker.remember,
                )
            });
            let _ = picker.reply.send(choice);
            cx.notify();
        }
    }

    /// Render the blocking large-file projection panel before the first query starts.
    pub(super) fn render_column_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(picker) = &self.column_picker else {
            return div().into_any_element();
        };
        let none = !picker.selected.contains(&true);
        let rows = uniform_list(
            "column-choice-list",
            picker.columns.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let Some(picker) = &this.column_picker else {
                    return Vec::new();
                };
                range
                    .map(|index| {
                        div().h(px(30.)).child(
                            Checkbox::new(("column-checkbox", index))
                                .checked(picker.selected[index])
                                .label(picker.columns[index].clone())
                                .on_click(cx.listener(move |this, value, _, cx| {
                                    if let Some(picker) = &mut this.column_picker
                                        && let Some(slot) = picker.selected.get_mut(index)
                                    {
                                        *slot = *value;
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0();
        div()
            .id("large-file-column-picker")
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().background)
            .child(
                div()
                    .w(px(620.))
                    .h(px(540.))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_5()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().popover)
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr!("files.choose_columns"))
                            .child(" · ")
                            .child(picker.file.clone()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("files.choose_columns_hint")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                Button::new("columns-all")
                                    .small()
                                    .ghost()
                                    .label(tr!("files.select_all"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.select_all_columns(true, cx)
                                    })),
                            )
                            .child(
                                Button::new("columns-none")
                                    .small()
                                    .ghost()
                                    .label(tr!("files.clear_all"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.select_all_columns(false, cx)
                                    })),
                            ),
                    )
                    .child(rows)
                    .child(
                        Checkbox::new("remember-columns")
                            .checked(picker.remember)
                            .label(tr!("files.remember_columns"))
                            .on_click(cx.listener(|this, value, _, cx| {
                                if let Some(picker) = &mut this.column_picker {
                                    picker.remember = *value;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("columns-apply")
                                    .small()
                                    .primary()
                                    .label(tr!("common.apply"))
                                    .disabled(none)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.finish_picker(true, cx)),
                                    ),
                            )
                            .child(
                                Button::new("columns-cancel")
                                    .small()
                                    .ghost()
                                    .label(tr!("common.cancel"))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.finish_picker(false, cx)),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::needs_choice;
    use rowglide_core::{Source, SourceFormat};
    use std::{fs, sync::Arc};

    /// Only large, unopened Parquet files ask for columns; missing paths defer to `open`.
    #[test]
    fn picker_policy_requires_large_unopened_parquet() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let large = directory.path().join("large.parquet");
        let small = directory.path().join("small.parquet");
        let csv = directory.path().join("large.csv");
        fs::write(&large, [0_u8; 16])?;
        fs::write(&small, [0_u8; 4])?;
        fs::write(&csv, [0_u8; 16])?;
        assert!(needs_choice(&large, &[], 8));
        assert!(!needs_choice(&small, &[], 8));
        assert!(!needs_choice(&csv, &[], 8));
        assert!(!needs_choice(
            &directory.path().join("missing.parquet"),
            &[],
            8
        ));
        let open = Source {
            id: 0,
            schema: Arc::new(arrow_schema::Schema::empty()),
            schema_revision: 0,
            name: "large.parquet".into(),
            path: Some(large.canonicalize()?),
            format: SourceFormat::Parquet,
            rows: None,
            parquet: None,
        };
        assert!(!needs_choice(&large, &[open], 8));
        Ok(())
    }
}
