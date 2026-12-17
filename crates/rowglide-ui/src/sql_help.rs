//! Searchable SQL reference for read-only DuckDB exploration of `current_file`.

use crate::{i18n::tr, theme};
use std::collections::HashMap;

use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    input::{Editor, EditorState, Input, InputState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// One compact SQL example shown in the handbook.
struct Entry {
    /// Translation key for the purpose of the example.
    title_key: &'static str,
    /// Complete SQL statement shown in the handbook and copied to the clipboard.
    sql: &'static str,
    /// Translation key for a practical note about the example's behavior.
    note_key: &'static str,
}

impl Entry {
    /// Match a normalized query against SQL and both catalogs so changing language preserves results.
    fn matches(&self, section_key: &str, query: &str) -> bool {
        query.is_empty()
            || self.sql.to_lowercase().contains(query)
            || ["en", "zh-CN"].iter().any(|locale| {
                [section_key, self.title_key, self.note_key]
                    .iter()
                    .any(|key| {
                        rust_i18n::t!(*key, locale = *locale)
                            .to_lowercase()
                            .contains(query)
                    })
            })
    }
}

/// One handbook section containing related SQL examples.
struct Section {
    /// Translation key for the section heading used by the page and search filter.
    title_key: &'static str,
    /// Examples in display order.
    entries: &'static [Entry],
}

const SECTIONS: &[Section] = &[
    Section {
        title_key: "handbook.preview.title",
        entries: &[
            Entry {
                title_key: "handbook.columns.title",
                sql: "SELECT title, year AS year_label FROM current_file LIMIT 100;",
                note_key: "handbook.columns.note",
            },
            Entry {
                title_key: "handbook.exclude.title",
                sql: "SELECT * EXCLUDE (id, authors) FROM current_file LIMIT 100;",
                note_key: "handbook.exclude.note",
            },
            Entry {
                title_key: "handbook.distinct.title",
                sql: "SELECT DISTINCT source FROM current_file ORDER BY source;",
                note_key: "handbook.distinct.note",
            },
            Entry {
                title_key: "handbook.sample.title",
                sql: "SELECT * FROM current_file USING SAMPLE 50 ROWS;",
                note_key: "handbook.sample.note",
            },
        ],
    },
    Section {
        title_key: "handbook.filtering.title",
        entries: &[
            Entry {
                title_key: "handbook.range.title",
                sql: "SELECT * FROM current_file\nWHERE year BETWEEN 1954 AND 1960\n  AND source IN ('A', 'B');",
                note_key: "handbook.range.note",
            },
            Entry {
                title_key: "handbook.wildcard.title",
                sql: "SELECT * FROM current_file\nWHERE title ILIKE '%rust%';",
                note_key: "handbook.wildcard.note",
            },
            Entry {
                title_key: "handbook.regex.title",
                sql: "SELECT * FROM current_file\nWHERE regexp_matches(title, 'first|second');",
                note_key: "handbook.regex.note",
            },
            Entry {
                title_key: "handbook.nulls.title",
                sql: "SELECT * FROM current_file\nWHERE authors IS NOT NULL\n  AND trim(authors) <> '';",
                note_key: "handbook.nulls.note",
            },
            Entry {
                title_key: "handbook.logic.title",
                sql: "SELECT * FROM current_file\nWHERE (year = 1954 OR year = 1955)\n  AND authors IS NOT NULL;",
                note_key: "handbook.logic.note",
            },
        ],
    },
    Section {
        title_key: "handbook.sorting.title",
        entries: &[
            Entry {
                title_key: "handbook.order.title",
                sql: "SELECT * FROM current_file\nORDER BY year DESC, id ASC NULLS LAST\nLIMIT 100;",
                note_key: "handbook.order.note",
            },
            Entry {
                title_key: "handbook.pagination.title",
                sql: "SELECT * FROM current_file\nLIMIT 100 OFFSET 200;",
                note_key: "handbook.pagination.note",
            },
        ],
    },
    Section {
        title_key: "handbook.statistics.title",
        entries: &[
            Entry {
                title_key: "handbook.count.title",
                sql: "SELECT COUNT(*) AS total, COUNT(authors) AS with_authors\nFROM current_file;",
                note_key: "handbook.count.note",
            },
            Entry {
                title_key: "handbook.group.title",
                sql: "SELECT source, COUNT(*) AS n\nFROM current_file\nGROUP BY ALL\nORDER BY n DESC;",
                note_key: "handbook.group.note",
            },
            Entry {
                title_key: "handbook.having.title",
                sql: "SELECT source, COUNT(*) AS n\nFROM current_file\nGROUP BY source\nHAVING COUNT(*) > 10;",
                note_key: "handbook.having.note",
            },
        ],
    },
    Section {
        title_key: "handbook.cleaning.title",
        entries: &[
            Entry {
                title_key: "handbook.cast.title",
                sql: "SELECT * FROM current_file\nWHERE TRY_CAST(date AS DATE) >= DATE '1954-01-16';",
                note_key: "handbook.cast.note",
            },
            Entry {
                title_key: "handbook.text.title",
                sql: "SELECT trim(title), lower(title), length(title),\n       replace(title, 'old', 'new')\nFROM current_file\nLIMIT 100;",
                note_key: "handbook.text.note",
            },
            Entry {
                title_key: "handbook.nested.title",
                sql: "SELECT list_contains(tags, 'ai'), tags[1], meta.author\nFROM current_file\nLIMIT 100;",
                note_key: "handbook.nested.note",
            },
            Entry {
                title_key: "handbook.cte.title",
                sql: "WITH filtered AS (\n  SELECT * FROM current_file WHERE authors IS NOT NULL\n)\nSELECT year, COUNT(*) FROM filtered GROUP BY ALL;",
                note_key: "handbook.cte.note",
            },
        ],
    },
];

/// Window containing the searchable SQL handbook.
struct SqlHelp {
    /// Search field used to filter section titles, examples and notes.
    search: Entity<InputState>,
    /// Read-only SQL editors cached by example key so filtering does not recreate parsers.
    snippets: HashMap<&'static str, Entity<EditorState>>,
    /// Shared offset and viewport for the examples and their vertical scrollbar.
    content_scroll: ScrollHandle,
    /// Keep search and language updates active for the lifetime of this window.
    _subscriptions: [Subscription; 2],
}

/// Open the SQL handbook in a separate window without changing the active file tab.
pub(crate) fn open(_window: &mut Window, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1080.), px(760.)),
            cx,
        ))),
        kind: WindowKind::Normal,
        window_min_size: Some(size(px(720.), px(520.))),
        titlebar: Some(TitlebarOptions {
            title: Some(tr!("sql.help_title")),
            ..Default::default()
        }),
        ..Default::default()
    };
    let opening = open_window(options, cx, |window, cx| {
        theme::sync_selected_theme(window, cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("sql.help_search")));
        let snippets = SECTIONS
            .iter()
            .flat_map(|section| section.entries)
            .map(|entry| {
                let state = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language("sql")
                        .line_number(false)
                        .folding(false)
                        .soft_wrap(false)
                        .scroll_beyond_last_line(Some(0))
                        .scroll_bounce(false)
                        .default_value(entry.sql)
                });
                (entry.title_key, state)
            })
            .collect();
        cx.new(|cx: &mut Context<SqlHelp>| {
            let edited = cx.observe(&search, |_, _, cx| cx.notify());
            let language = cx.observe_global_in::<crate::i18n::LanguageSettings>(
                window,
                |help, window, cx| {
                    window.set_window_title(&tr!("sql.help_title"));
                    help.search.update(cx, |input, cx| {
                        input.set_placeholder(tr!("sql.help_search"), window, cx)
                    });
                    cx.notify();
                },
            );
            SqlHelp {
                search,
                snippets,
                content_scroll: ScrollHandle::new(),
                _subscriptions: [edited, language],
            }
        })
    });
    // The window opens on a later turn of the event loop; dropping the task would
    // cancel it, so a detached task waits and reports a failure.
    cx.spawn(async move |_| {
        if let Err(error) = opening.await {
            eprintln!("failed to open SQL handbook: {error}");
        }
    })
    .detach();
}

impl Render for SqlHelp {
    /// Render the handbook header and filtered example cards.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().to_string().to_lowercase();
        div()
            .id("sql-help")
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .child(
                div()
                    .flex_shrink_0()
                    .p_5()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .child(tr!("sql.help_title")),
                            )
                            .child(
                                Button::new("close-sql-help")
                                    .small()
                                    .ghost()
                                    .label(tr!("common.close"))
                                    .on_click(|_, window, _| window.remove_window()),
                            ),
                    )
                    .child(
                        div()
                            .mt_3()
                            .p_3()
                            .bg(cx.theme().muted)
                            .text_sm()
                            .child(tr!("sql.help_rules")),
                    )
                    .child(
                        div()
                            .mt_4()
                            .w(rems(22.5))
                            .child(Input::new(&self.search).id("sql-help-search")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("sql-help-content")
                            .flex_1()
                            .min_h_0()
                            .track_scroll(&self.content_scroll)
                            .overflow_y_scroll()
                            .p_5()
                            .children(SECTIONS.iter().enumerate().filter_map(
                                |(section_index, section)| {
                                    let entries: Vec<_> = section
                                        .entries
                                        .iter()
                                        .filter(|entry| entry.matches(section.title_key, &query))
                                        .collect();
                                    if entries.is_empty() {
                                        return None;
                                    }
                                    Some(
                                        div()
                                            .mb_8()
                                            .when(section_index > 0, |section| {
                                                section
                                                    .border_t_1()
                                                    .border_color(cx.theme().border)
                                                    .pt_6()
                                            })
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .mb_3()
                                                    .pl_3()
                                                    .border_l_2()
                                                    .border_color(cx.theme().accent)
                                                    .child(
                                                        div()
                                                            .text_lg()
                                                            .font_weight(FontWeight::BOLD)
                                                            .child(tr!(section.title_key)),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(cx.theme().muted_foreground)
                                                            .child(tr!(
                                                                "sql.help_examples",
                                                                count = entries.len()
                                                            )),
                                                    ),
                                            )
                                            .children(entries.into_iter().map(|entry| {
                                                render_entry(
                                                    entry,
                                                    self.snippets.get(entry.title_key),
                                                    cx,
                                                )
                                                .into_any_element()
                                            })),
                                    )
                                },
                            )),
                    )
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .w(Scrollbar::width())
                            .child(
                                Scrollbar::vertical(&self.content_scroll)
                                    .id("sql-help-scrollbar")
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                    ),
            )
    }
}

/// Render one SQL example with copy and editor-friendly text actions.
fn render_entry(
    entry: &Entry,
    snippet: Option<&Entity<EditorState>>,
    cx: &mut Context<SqlHelp>,
) -> impl IntoElement {
    let sql = entry.sql.to_string();
    let copy = sql.clone();
    let code_height = rems(1.5 * entry.sql.lines().count().max(1) as f32 + 0.75);
    let code = snippet
        .map(|state| {
            Editor::new(state)
                .readonly(true)
                .appearance(false)
                .bordered(false)
                .tab_index(0)
                .h(code_height)
                .into_any_element()
        })
        .unwrap_or_else(|| {
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .child(sql.clone())
                .into_any_element()
        });
    div()
        .mb_3()
        .p_3()
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .rounded_md()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .child(tr!(entry.title_key)),
                )
                .child(
                    Button::new(format!("copy-sql-{}", entry.title_key))
                        .small()
                        .ghost()
                        .label(tr!("sql.help_copy"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
        )
        .child(div().mt_2().p_3().bg(cx.theme().muted).child(code))
        .child(
            div()
                .mt_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(tr!(entry.note_key)),
        )
}

#[cfg(test)]
mod tests {
    use super::SECTIONS;

    /// Every SQL card and section resolves to distinct translations in both supported languages.
    #[test]
    fn handbook_keys_resolve_in_both_catalogs() {
        for section in SECTIONS {
            for key in std::iter::once(section.title_key).chain(
                section
                    .entries
                    .iter()
                    .flat_map(|entry| [entry.title_key, entry.note_key]),
            ) {
                let english = rust_i18n::t!(key, locale = "en");
                let chinese = rust_i18n::t!(key, locale = "zh-CN");
                assert_ne!(english, key);
                assert_ne!(chinese, key);
                assert_ne!(english, chinese);
            }
        }
    }

    /// Keep every highlighted and copied handbook example parseable as a statement.
    #[test]
    fn handbook_snippets_are_complete_statements() {
        for section in SECTIONS {
            for entry in section.entries {
                let sql = entry.sql.trim_start();
                assert!(
                    sql.starts_with("SELECT") || sql.starts_with("WITH"),
                    "handbook example is not a complete statement: {sql}"
                );
            }
        }
    }
}
