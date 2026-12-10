//! Statistics panel layout: figures, a bar histogram and the most common values.
//!
//! The histogram is drawn with plain flex boxes: one bar per bin, its height
//! proportional to the bin's count and every bar labelled by a hover tooltip, with the
//! value range below and the highest count above. Colors come from theme tokens.

use super::{StatsOutcome, StatsTarget};
use crate::{cells, i18n::tr, workspace::ResizePanel, workspace::Workspace};
use gpui_kit::component::{
    ActiveTheme, IconName, Sizable,
    button::{Button, ButtonVariants},
    resizable::{HandleEdge, resize_handle},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use rowglide_core::{ColumnStats, Histogram};

/// Height of the histogram's plotting area, in rems so it follows the zoom level.
const HISTOGRAM_REMS: f32 = 7.5;

impl Workspace {
    /// Render the resizable statistics panel for `target`: a header with the column
    /// name and type and a close button, a note on which rows are covered, then the newest
    /// request's figures, its progress or its error with a retry button.
    pub(in crate::workspace) fn render_stats(
        &self,
        target: &StatsTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let scope = match target.mode {
            crate::workspace::TabMode::Browse => tr!("stats.scope_browse"),
            crate::workspace::TabMode::Sql => tr!("stats.scope_sql"),
        };
        let content = match &self.stats.outcome {
            StatsOutcome::Loading => div()
                .p_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("stats.loading"))
                .into_any_element(),
            StatsOutcome::Failed(error) => div()
                .p_4()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().red)
                        .child(error.clone()),
                )
                .child(
                    Button::new("retry-stats")
                        .small()
                        .label(tr!("common.retry"))
                        .on_click(cx.listener(|this, _, _, cx| this.request_stats(cx))),
                )
                .into_any_element(),
            StatsOutcome::Ready(stats) => figures(stats, cx).into_any_element(),
        };
        div()
            .relative()
            .w(self.stats.width)
            .max_w(relative(0.65))
            .flex_shrink_0()
            .h_full()
            .min_h_0()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .flex()
            .flex_col()
            .child(
                div()
                    .px_4()
                    .pt_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "{} · {}",
                                target.name,
                                cells::type_label(&target.data_type)
                            )),
                    )
                    .child(
                        Button::new("close-stats")
                            .small()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(tr!("stats.close"))
                            .tooltip(tr!("stats.close"))
                            .on_click(cx.listener(|this, _, _, cx| this.close_stats(cx))),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .pb_2()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(scope),
            )
            .child(
                div()
                    .id("stats-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            )
            .child(
                resize_handle("stats-divider", Axis::Horizontal)
                    .inside(HandleEdge::Leading)
                    .on_drag(ResizePanel::Stats, |drag, _, _, cx| {
                        cx.new(|_| drag.clone())
                    }),
            )
    }
}

/// The ready panel body: labelled figures, then the histogram and the most common
/// values when the column has them.
fn figures(stats: &ColumnStats, cx: &App) -> impl IntoElement {
    let mut rows = vec![
        (tr!("stats.rows"), grouped(stats.rows).into()),
        (tr!("stats.nulls"), share(stats.nulls, stats.rows)),
        (tr!("stats.distinct"), grouped(stats.distinct).into()),
    ];
    if stats.non_finite > 0 {
        rows.push((tr!("stats.non_finite"), share(stats.non_finite, stats.rows)));
    }
    if let Some((low, high)) = &stats.range {
        rows.push((tr!("stats.min"), cells::summary(low, 0).into()));
        rows.push((tr!("stats.max"), cells::summary(high, 0).into()));
    }
    let mut body =
        div()
            .p_4()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .children(rows.into_iter().map(|(label, value)| {
                        div()
                            .flex()
                            .gap_3()
                            .text_sm()
                            .child(
                                div()
                                    .w(rems(5.5))
                                    .flex_shrink_0()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(label),
                            )
                            .child(div().flex_1().min_w_0().child(value))
                    })),
            );
    if let Some(histogram) = &stats.histogram {
        body = body.child(histogram_chart(histogram, stats.non_finite > 0, cx));
    }
    body.child(top_values(stats, cx))
}

/// A section heading in the panel body.
fn heading(text: SharedString) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// Bars for each bin, scaled to the highest count, with the value range underneath.
///
/// Empty bins keep their slot so gaps in the distribution stay visible; every
/// non-empty bin is at least one pixel tall. `non_finite` adds a note that NaN and
/// infinities are left out.
fn histogram_chart(histogram: &Histogram, non_finite: bool, cx: &App) -> impl IntoElement {
    let peak = histogram
        .bins
        .iter()
        .map(|bin| bin.count)
        .max()
        .unwrap_or(0)
        .max(1);
    let bar = cx.theme().chart_2;
    let bars = histogram.bins.iter().enumerate().map(|(index, bin)| {
        let range = if histogram.integers && bin.start == bin.end {
            edge(bin.start, true)
        } else if histogram.integers {
            format!("{} – {}", edge(bin.start, true), edge(bin.end, true))
        } else {
            let closing = if index + 1 == histogram.bins.len() {
                "]"
            } else {
                ")"
            };
            format!(
                "[{}, {}{closing}",
                edge(bin.start, false),
                edge(bin.end, false)
            )
        };
        let label = tr!("stats.bin", range = range, count = grouped(bin.count));
        let fraction = bin.count as f32 / peak as f32;
        div()
            .id(("stats-bin", index))
            .flex_1()
            .min_w(px(1.))
            .h_full()
            .flex()
            .flex_col()
            .justify_end()
            .hover(|style| style.bg(cx.theme().accent))
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .child(
                div()
                    .w_full()
                    .h(relative(fraction))
                    .when(bin.count > 0, |bar| bar.min_h(px(1.)))
                    .rounded_t(px(2.))
                    .bg(bar),
            )
    });
    let (first, last) = (
        histogram.bins.first().map(|bin| bin.start),
        histogram.bins.last().map(|bin| bin.end),
    );
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap_2()
                .child(heading(tr!("stats.histogram")))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("stats.histogram_peak", count = grouped(peak))),
                ),
        )
        .child(
            div()
                .h(rems(HISTOGRAM_REMS))
                .flex()
                .items_end()
                .gap(px(1.))
                .border_b_1()
                .border_color(cx.theme().border)
                .children(bars),
        )
        .child(
            div()
                .flex()
                .justify_between()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(first.map(|start| edge(start, histogram.integers)))
                .children(last.map(|end| edge(end, histogram.integers))),
        )
        .when(non_finite, |chart| {
            chart.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("stats.finite_only")),
            )
        })
}

/// The most common values, each over a bar showing its share of all rows, with its
/// count and percentage; a note instead when there are none or every value is unique.
fn top_values(stats: &ColumnStats, cx: &App) -> impl IntoElement {
    let section = div()
        .flex()
        .flex_col()
        .gap_1()
        .child(heading(tr!("stats.top")));
    if stats.top.is_empty() {
        return section.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("stats.no_values")),
        );
    }
    // With every value distinct there is no most common value to list.
    if stats.distinct == stats.rows.saturating_sub(stats.nulls) {
        return section.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("stats.unique")),
        );
    }
    let fill = cx.theme().chart_2.opacity(0.22);
    section.children(stats.top.iter().enumerate().map(|(index, top)| {
        let value: SharedString = cells::summary(&top.value, 0).into();
        let fraction = if stats.rows == 0 {
            0.
        } else {
            top.count as f32 / stats.rows as f32
        };
        div()
            .id(("stats-top", index))
            .relative()
            .rounded(px(3.))
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .bottom_0()
                    .w(relative(fraction))
                    .bg(fill),
            )
            .child(
                div()
                    .relative()
                    .px_2()
                    .py_0p5()
                    .flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .id(("stats-top-value", index))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(value.clone())
                            .tooltip(move |window, cx| {
                                Tooltip::new(value.clone()).build(window, cx)
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(cx.theme().muted_foreground)
                            .child(share(top.count, stats.rows)),
                    ),
            )
    }))
}

/// `count` with its percentage of `total`, such as "12 (3.4%)".
fn share(count: u64, total: u64) -> SharedString {
    tr!(
        "stats.share",
        count = grouped(count),
        percent = percent(count, total)
    )
}

/// `count` as a percentage of `total` with one decimal; a non-zero share that would
/// round to zero reads "<0.1" so it is not mistaken for none.
fn percent(count: u64, total: u64) -> String {
    let percent = if total == 0 {
        0.
    } else {
        count as f64 * 100. / total as f64
    };
    if count > 0 && percent < 0.05 {
        "<0.1".into()
    } else {
        format!("{percent:.1}")
    }
}

/// `value` with commas between groups of three digits, such as "1,234,567".
fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// A histogram edge as short text: whole numbers for integer bins, otherwise up to
/// four significant decimals, switching to scientific notation for very large or
/// small magnitudes.
fn edge(value: f64, integers: bool) -> String {
    let magnitude = value.abs();
    if integers || value == value.trunc() && magnitude < 1e9 {
        return format!("{value:.0}");
    }
    if !(1e-3..1e9).contains(&magnitude) {
        return format!("{value:.3e}");
    }
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::{edge, grouped, percent};

    /// Percentages keep one decimal and never round a non-zero share to zero.
    #[test]
    fn percentages_mark_tiny_shares() {
        assert_eq!(percent(0, 0), "0.0");
        assert_eq!(percent(0, 10), "0.0");
        assert_eq!(percent(1, 4), "25.0");
        assert_eq!(percent(1, 5000), "<0.1");
        assert_eq!(percent(5, 5000), "0.1");
    }

    /// Counts group digits in threes.
    #[test]
    fn counts_are_grouped() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(12_345_678), "12,345,678");
    }

    /// Edges are short and exact for whole numbers.
    #[test]
    fn edges_are_short() {
        assert_eq!(edge(5.0, true), "5");
        assert_eq!(edge(-2.0, false), "-2");
        assert_eq!(edge(0.75, false), "0.75");
        assert_eq!(edge(1.0 / 3.0, false), "0.3333");
        assert_eq!(edge(1.5e12, false), "1.500e12");
        assert_eq!(edge(0.000_12, false), "1.200e-4");
    }
}
