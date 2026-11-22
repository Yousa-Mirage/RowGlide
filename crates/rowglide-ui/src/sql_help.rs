//! Searchable SQL reference for read-only DuckDB exploration of `current_file`.

use crate::{i18n::tr, theme};
use gpui_kit::base::{Scrollbar, ScrollbarMode};
use gpui_kit::component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

/// One compact SQL example shown in the handbook.
struct Entry {
    /// Short user-facing purpose of the example.
    title: &'static str,
    /// Complete or clause-level SQL snippet.
    sql: &'static str,
    /// Practical note about the example's behavior.
    note: &'static str,
}

/// One handbook section containing related SQL examples.
struct Section {
    /// Section heading used by the page and search filter.
    title: &'static str,
    /// Examples in display order.
    entries: &'static [Entry],
}

const SECTIONS: &[Section] = &[
    Section {
        title: "Select and preview / 选列与预览",
        entries: &[
            Entry {
                title: "Choose columns and aliases / 选择列并重命名",
                sql: "SELECT title, year AS year_label FROM current_file LIMIT 100;",
                note: "Only return the fields you need.",
            },
            Entry {
                title: "Exclude a few columns / 排除少数列",
                sql: "SELECT * EXCLUDE (id, authors) FROM current_file LIMIT 100;",
                note: "DuckDB syntax for wide Parquet files.",
            },
            Entry {
                title: "Unique values / 唯一值",
                sql: "SELECT DISTINCT source FROM current_file ORDER BY source;",
                note: "Quickly inspect a category column.",
            },
            Entry {
                title: "Random sample / 随机抽样",
                sql: "SELECT * FROM current_file USING SAMPLE 50 ROWS;",
                note: "See a broader sample than the first rows.",
            },
        ],
    },
    Section {
        title: "Filtering / 条件筛选",
        entries: &[
            Entry {
                title: "Ranges and sets / 范围与集合",
                sql: "WHERE year BETWEEN 1954 AND 1960\n  AND source IN ('A', 'B')",
                note: "BETWEEN includes both endpoints.",
            },
            Entry {
                title: "Wildcard text / 通配符文本",
                sql: "WHERE title ILIKE '%rust%'",
                note: "% matches any number of characters; _ matches one.",
            },
            Entry {
                title: "Regular expressions / 正则表达式",
                sql: "WHERE regexp_matches(title, 'first|second')",
                note: "Useful for several alternatives or patterns.",
            },
            Entry {
                title: "NULL versus empty text / NULL 与空字符串",
                sql: "WHERE authors IS NOT NULL\n  AND trim(authors) <> ''",
                note: "Use IS NULL; never compare NULL with =.",
            },
            Entry {
                title: "Combined logic / 组合逻辑",
                sql: "WHERE (year = 1954 OR year = 1955)\n  AND authors IS NOT NULL",
                note: "Use parentheses when mixing AND and OR.",
            },
        ],
    },
    Section {
        title: "Sort and limit / 排序与分页",
        entries: &[
            Entry {
                title: "Stable multi-column sorting / 多列排序",
                sql: "ORDER BY year DESC, id ASC NULLS LAST",
                note: "Add a tie breaker when paging results.",
            },
            Entry {
                title: "Limit and offset / 限制与偏移",
                sql: "LIMIT 100 OFFSET 200",
                note: "SQL mode controls its own result range.",
            },
        ],
    },
    Section {
        title: "Counts and groups / 统计与分组",
        entries: &[
            Entry {
                title: "Count rows and non-NULL values / 统计行数",
                sql: "SELECT COUNT(*) AS total, COUNT(authors) AS with_authors\nFROM current_file;",
                note: "COUNT(column) ignores NULL.",
            },
            Entry {
                title: "Group and rank / 分组计数",
                sql: "SELECT source, COUNT(*) AS n\nFROM current_file\nGROUP BY ALL\nORDER BY n DESC;",
                note: "GROUP BY ALL is a DuckDB convenience.",
            },
            Entry {
                title: "Filter groups / 筛选分组",
                sql: "... GROUP BY source\nHAVING COUNT(*) > 10",
                note: "WHERE filters rows; HAVING filters groups.",
            },
        ],
    },
    Section {
        title: "Cleaning and nested data / 清洗与嵌套数据",
        entries: &[
            Entry {
                title: "Safe conversion / 安全转换",
                sql: "TRY_CAST(date AS DATE) >= DATE '1954-01-16'",
                note: "Invalid values become NULL instead of failing the query.",
            },
            Entry {
                title: "Text cleanup / 文本处理",
                sql: "trim(title), lower(title), length(title), replace(title, 'old', 'new')",
                note: "Useful for inspecting and normalizing text.",
            },
            Entry {
                title: "Lists and structs / 列表与结构体",
                sql: "list_contains(tags, 'ai'), tags[1], meta.author",
                note: "DuckDB list indexes start at 1; use SQL for nested fields.",
            },
            Entry {
                title: "CTE template / WITH 模板",
                sql: "WITH filtered AS (\n  SELECT * FROM current_file WHERE authors IS NOT NULL\n)\nSELECT year, COUNT(*) FROM filtered GROUP BY ALL;",
                note: "Break a complex exploration into readable steps.",
            },
        ],
    },
];

/// Window containing the searchable SQL handbook.
struct SqlHelp {
    /// Search field used to filter section titles, examples and notes.
    search: Entity<InputState>,
    /// Shared offset and viewport for the examples and their vertical scrollbar.
    content_scroll: ScrollHandle,
    /// Keeps the page reactive while the search field changes.
    _search_subscription: Option<Subscription>,
}

/// Open the SQL handbook in a separate window without changing the active file tab.
pub(crate) fn open(_window: &mut Window, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1080.), px(760.)),
            cx,
        ))),
        window_min_size: Some(size(px(720.), px(520.))),
        titlebar: Some(TitlebarOptions {
            title: Some(tr!("sql.help_title")),
            ..Default::default()
        }),
        ..Default::default()
    };
    let result = open_window(options, cx, |window, cx| {
        theme::sync_selected_theme(window, cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("sql.help_search")));
        let help = cx.new(|_| SqlHelp {
            search: search.clone(),
            content_scroll: ScrollHandle::new(),
            _search_subscription: None,
        });
        let help_id = help.entity_id();
        let subscription = cx.observe(&search, move |_, cx| cx.notify(help_id));
        help.update(cx, |help, _| help._search_subscription = Some(subscription));
        help
    });
    if let Err(error) = result {
        eprintln!("failed to open SQL handbook: {error}");
    }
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
                            .text_xl()
                            .font_weight(FontWeight::BOLD)
                            .child(tr!("sql.help_title")),
                    )
                    .child(
                        div()
                            .mt_1()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr!("sql.help_intro")),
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
                            .w(px(360.))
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
                                        .filter(|entry| {
                                            query.is_empty()
                                                || [
                                                    entry.title,
                                                    entry.sql,
                                                    entry.note,
                                                    section.title,
                                                ]
                                                .iter()
                                                .any(|text| text.to_lowercase().contains(&query))
                                        })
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
                                                            .child(section.title),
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
                                                render_entry(entry, cx).into_any_element()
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
fn render_entry(entry: &Entry, cx: &mut Context<SqlHelp>) -> impl IntoElement {
    let sql = entry.sql.to_string();
    let copy = sql.clone();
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
                        .child(entry.title),
                )
                .child(
                    Button::new(format!("copy-sql-{}", entry.title))
                        .small()
                        .ghost()
                        .label(tr!("sql.help_copy"))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        }),
                ),
        )
        .child(
            div()
                .mt_2()
                .p_3()
                .bg(cx.theme().muted)
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .child(sql),
        )
        .child(
            div()
                .mt_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(entry.note),
        )
}
