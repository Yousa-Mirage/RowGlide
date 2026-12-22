//! Headless editor lifecycle and control-dispatch coverage.

use super::Edit;
use crate::workspace::tests::fixture;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{AppContext, Focusable, TestAppContext};
use rowglide_core::{CompareOp, FilterCondition, FilterKind, filter_kind};

/// Button dispatch adds/removes stable rows; column selection changes value type and null editing.
#[gpui_kit::test]
fn editor_controls_and_cancel(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("filters-toggle", cx);
            assert!(view.read(cx).current().filters_open);
            window.click("add-filter", cx);
            let id = view.read(cx).current().drafts.filters[0].id;
            view.update(cx, |this, cx| {
                this.edit_filter(0, id, Edit::Column(4), window, cx);
                let row = &this.current().drafts.filters[0];
                assert_eq!(filter_kind(&row.data_type), Some(FilterKind::Boolean));
                assert_eq!(row.value, "true");
                this.edit_filter(0, id, Edit::Boolean(false), window, cx);
                assert_eq!(
                    this.current().drafts.filters[0].condition(),
                    Ok(FilterCondition::Compare {
                        column: 4,
                        op: CompareOp::Equals,
                        value: rowglide_core::FilterValue::Boolean(false),
                    })
                );
                this.edit_filter(0, id, Edit::Operator(None, false), window, cx);
                assert_eq!(
                    this.current().drafts.filters[0].condition(),
                    Ok(FilterCondition::IsNull {
                        column: 4,
                        negated: false
                    })
                );
            });
            window.click(("remove-filter", id), cx);
            assert!(view.read(cx).current().drafts.filters.is_empty());
            window.click("add-filter", cx);
            assert_ne!(view.read(cx).current().drafts.filters[0].id, id);
            window.click("discard-filters", cx);
            assert!(view.read(cx).current().drafts.filters.is_empty());
            assert!(!view.read(cx).current().filters_open);
            assert!(view.read(cx).table.focus_handle(cx).is_focused(window));
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// The column select searches by typed text and Enter writes the match into the draft,
/// resetting the value for the new kind and keeping focus on the row's select.
#[gpui_kit::test]
fn column_select_searches_and_confirms(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        let id = cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("filters-toggle", cx);
            window.click("add-filter", cx);
            window.render_frame(cx);
            let id = view.read(cx).current().drafts.filters[0].id;
            assert_eq!(view.read(cx).current().drafts.filters[0].column, 0);
            window.click(("filter-column", id), cx);
            id
        })?;
        // Opening, searching and confirming each finish in deferred work.
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.input("act", cx);
        })?;
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.press("enter", cx);
        })?;
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(view.read(cx).current().drafts.filters.len(), 1);
            let row = &view.read(cx).current().drafts.filters[0];
            assert_eq!(row.id, id);
            assert_eq!(row.column, 4);
            assert_eq!(row.value, "true");
            let editor = &view.read(cx).filter_editors[0];
            assert!(editor.column.focus_handle(cx).is_focused(window));
            assert_eq!(editor.column.read(cx).selected_value(), Some(&4));
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Raw unfinished literals and panel preferences survive mode/tab switches without applying.
#[gpui_kit::test]
fn drafts_survive_sessions_and_scroll_beyond_32_conditions(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.current_mut().filters_open = true;
                this.add_filter(window, cx);
                let input = this.filter_editors[0].input.clone();
                input.update(cx, |input, cx| input.set_value("-", window, cx));
                this.switch_mode(window, cx);
                this.switch_mode(window, cx);
                assert_eq!(this.filter_drafts(cx)[0].value, "-");
                this.switch_tab(1, window, cx);
                assert!(this.current().drafts.filters.is_empty());
                this.switch_tab(0, window, cx);
                assert!(this.current().filters_open);
                assert_eq!(this.filter_drafts(cx)[0].value, "-");
                assert!(this.current().browse.filters.is_empty());
                for _ in 0..40 {
                    this.add_filter(window, cx);
                }
                assert_eq!(this.current().drafts.filters.len(), 41);
                assert_eq!(this.filter_editors.len(), 41);
            });
            window.render_frame(cx);
            let first = view.read(cx).current().drafts.filters[0].id;
            let last = view.read(cx).current().drafts.filters[40].id;
            let viewport = window.find("filter-rows").bounds();
            assert!(viewport.size.height <= gpui_kit::px(224.));
            assert!(window.find(("filter-row", first)).bounds().size.height >= gpui_kit::px(24.));
            assert!(window.find(("filter-row", last)).bounds().bottom() > viewport.bottom());
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Find exposes the panel but never focuses a disabled search input for numeric-only sources.
#[gpui_kit::test]
fn no_text_search_is_not_focused(cx: &mut TestAppContext) {
    let outcome =
        (|| -> Result<(), Box<dyn std::error::Error>> {
            let (handle, view) = fixture(cx)?;
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |this, _| {
                    this.current_mut().source.schema =
                        std::sync::Arc::new(arrow_schema::Schema::new(vec![
                            arrow_schema::Field::new("id", arrow_schema::DataType::Int64, false),
                        ]));
                });
                window.render_frame(cx);
                window.press("secondary-f", cx);
                assert!(view.read(cx).current().filters_open);
                assert!(!view.read(cx).search.focus_handle(cx).is_focused(window));
                assert!(!view.read(cx).has_search_columns());
            })?;
            Ok(())
        })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Date, zoned timestamp and time-of-day columns are selectable; coarse literals parse
/// to their typed values and each column shows its own format hint.
#[gpui_kit::test]
fn temporal_columns_accept_period_literals(cx: &mut TestAppContext) {
    use arrow_schema::{DataType, Field, Schema, TimeUnit};
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.current_mut().source.schema = std::sync::Arc::new(Schema::new(vec![
                    Field::new("day", DataType::Date32, true),
                    Field::new(
                        "created",
                        DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                        true,
                    ),
                    Field::new("clock", DataType::Time64(TimeUnit::Microsecond), true),
                ]));
                this.current_mut().filters_open = true;
                this.add_filter(window, cx);
                let id = this.current().drafts.filters[0].id;
                for (column, text, expected) in [
                    (
                        0,
                        "2024-03",
                        rowglide_core::FilterValue::Date("2024-03".into()),
                    ),
                    (
                        1,
                        "2024-01-31 23:59",
                        rowglide_core::FilterValue::Timestamp("2024-01-31T23:59".into()),
                    ),
                    (2, "09:30", rowglide_core::FilterValue::Time("09:30".into())),
                ] {
                    this.edit_filter(0, id, Edit::Column(column), window, cx);
                    let hint = super::value_hint(&this.current().drafts.filters[0].data_type);
                    assert_ne!(hint, crate::i18n::tr!("filters.value"), "column {column}");
                    let input = this.filter_editors[0].input.clone();
                    input.update(cx, |input, cx| input.set_value(text, window, cx));
                    let row = &mut this.current_mut().drafts.filters[0];
                    row.value = text.into();
                    assert_eq!(
                        row.condition(),
                        Ok(FilterCondition::Compare {
                            column,
                            op: CompareOp::Equals,
                            value: expected,
                        })
                    );
                }
            });
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Leading dates are recognized only in full `YYYY-MM[-DD]` form; impossible days fall
/// back to their month, and a picked day keeps a timestamp's typed time of day.
#[test]
fn day_picker_reads_and_replaces_leading_dates() {
    use super::{Leading, leading_date, with_day};
    use jiff::civil;
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let day = civil::Date::new(2024, 3, 15).map_err(|_| "date")?;
        assert_eq!(leading_date(" 2024-03-15 10:00"), Some(Leading::Day(day)));
        assert_eq!(leading_date("2024-02-30"), Some(Leading::Month(2024, 2)));
        assert_eq!(leading_date("2024-03"), Some(Leading::Month(2024, 3)));
        for text in [
            "",
            "2024",
            "2024-13",
            "0000-01-01",
            "24-03-15",
            "2024/03/15",
        ] {
            assert_eq!(leading_date(text), None, "{text:?}");
        }
        assert_eq!(with_day("", day), "2024-03-15");
        assert_eq!(with_day("2024", day), "2024-03-15");
        assert_eq!(
            with_day("2023-01-02 23:59:59Z", day),
            "2024-03-15 23:59:59Z"
        );
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Date and timestamp rows get a calendar; opening it follows the typed literal, and a
/// chosen day fills the draft, closes the popover and leaves the query unapplied.
#[gpui_kit::test]
fn calendar_fills_the_picked_day(cx: &mut TestAppContext) {
    use arrow_schema::{DataType, Field, Schema, TimeUnit};
    use gpui_kit::component::calendar::Date;
    use jiff::civil;
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        let id = cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.current_mut().source.schema = std::sync::Arc::new(Schema::new(vec![
                    Field::new("day", DataType::Date32, true),
                    Field::new("at", DataType::Timestamp(TimeUnit::Microsecond, None), true),
                    Field::new("clock", DataType::Time64(TimeUnit::Microsecond), true),
                ]));
                this.current_mut().filters_open = true;
                this.add_filter(window, cx);
                let id = this.current().drafts.filters[0].id;
                this.edit_filter(0, id, Edit::Column(2), window, cx);
                assert!(this.filter_editors[0].picker.is_none());
                this.edit_filter(0, id, Edit::Column(0), window, cx);
                let input = this.filter_editors[0].input.clone();
                input.update(cx, |input, cx| input.set_value("2024-03", window, cx));
                id
            })
        })?;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(("filter-calendar-button", id), cx);
        })?;
        let calendar = cx.update_window(handle, |_, _, cx| {
            let editor = &view.read(cx).filter_editors[0];
            let picker = editor.picker.as_ref().ok_or("picker")?;
            assert!(picker.open);
            let calendar = picker.calendar.read(cx);
            assert_eq!(
                (calendar.current_year(), calendar.current_month()),
                (2024, 3)
            );
            assert_eq!(calendar.date(), Date::Single(None));
            Ok::<_, &str>(picker.calendar.clone())
        })??;
        let day = civil::Date::new(2024, 3, 15).map_err(|_| "date")?;
        cx.update_window(handle, |_, _, cx| {
            calendar.update(cx, |calendar, cx| calendar.activate_date(day, cx));
        })?;
        cx.update_window(handle, |_, window, cx| {
            let this = view.read(cx);
            assert_eq!(this.filter_drafts(cx)[0].value, "2024-03-15");
            assert!(
                this.filter_editors[0]
                    .picker
                    .as_ref()
                    .is_some_and(|p| !p.open)
            );
            assert!(
                this.filter_editors[0]
                    .input
                    .focus_handle(cx)
                    .is_focused(window)
            );
            assert!(this.current().browse.filters.is_empty());
        })?;
        // A timestamp keeps its typed time; reopening selects the current day.
        let calendar = cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.edit_filter(0, id, Edit::Column(1), window, cx);
                let input = this.filter_editors[0].input.clone();
                input.update(cx, |input, cx| {
                    input.set_value("2024-01-31 23:59", window, cx)
                });
                this.set_day_picker(id, true, cx);
                let picker = this.filter_editors[0].picker.as_ref().ok_or("picker")?;
                let selected = civil::Date::new(2024, 1, 31).map_err(|_| "date")?;
                assert_eq!(
                    picker.calendar.read(cx).date(),
                    Date::Single(Some(selected))
                );
                Ok::<_, &str>(picker.calendar.clone())
            })
        })??;
        let next = civil::Date::new(2024, 2, 1).map_err(|_| "date")?;
        cx.update_window(handle, |_, _, cx| {
            calendar.update(cx, |calendar, cx| calendar.activate_date(next, cx));
        })?;
        cx.update_window(handle, |_, _, cx| {
            assert_eq!(view.read(cx).filter_drafts(cx)[0].value, "2024-02-01 23:59");
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Alternatives are inserted inside their group, apply as one OR group and survive Cancel;
/// removing a group's first row promotes the next one instead of joining the group above.
#[gpui_kit::test]
fn alternatives_form_groups(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        let compare = |op, value: f64| FilterCondition::Compare {
            column: 3,
            op,
            value: rowglide_core::FilterValue::Float(value),
        };
        let outside = rowglide_core::FilterGroup::from(compare(CompareOp::LessThan, 10.0))
            .or(compare(CompareOp::GreaterThan, 90.0));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("filters-toggle", cx);
            window.click("add-filter", cx);
            let first = view.read(cx).current().drafts.filters[0].id;
            view.update(cx, |this, cx| {
                this.edit_filter(0, first, Edit::Column(3), window, cx);
                let less = Edit::Operator(Some(CompareOp::LessThan), false);
                this.edit_filter(0, first, less, window, cx);
                this.add_filter(window, cx);
            });
            window.render_frame(cx);
            window.click(("add-alternative", first), cx);
            view.update(cx, |this, cx| {
                let rows = &this.current().drafts.filters;
                assert_eq!(
                    rows.iter().map(|row| row.or).collect::<Vec<_>>(),
                    [false, true, false]
                );
                assert_eq!((rows[1].column, rows[1].op), (3, Some(CompareOp::LessThan)));
                let (second, last) = (rows[1].id, rows[2].id);
                let editor = &this.filter_editors[1];
                assert!(editor.input.focus_handle(cx).is_focused(window));
                this.remove_filter(last, cx);
                let greater = Edit::Operator(Some(CompareOp::GreaterThan), false);
                this.edit_filter(0, second, greater, window, cx);
                for (index, text) in ["10", "90"].into_iter().enumerate() {
                    let input = this.filter_editors[index].input.clone();
                    input.update(cx, |input, cx| input.set_value(text, window, cx));
                }
                this.apply_filter(window, cx);
                assert!(!this.error, "{}", this.status);
                assert_eq!(this.query.filters, vec![outside.clone()]);
            });
        })?;
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                assert_eq!(this.current().browse.filters, vec![outside.clone()]);
                assert!(this.applied_filters_label().contains("(amount < 10 "));
                this.discard_filter_drafts(window, cx);
                assert_eq!(
                    this.current().drafts.filter_groups(),
                    Ok(vec![outside.clone()])
                );
                // A second group whose first row is removed keeps its own group.
                this.add_filter(window, cx);
                let head = this.current().drafts.filters[2].id;
                this.add_alternative(head, window, cx);
                this.remove_filter(head, cx);
                let rows = &this.current().drafts.filters;
                assert_eq!(
                    rows.iter().map(|row| row.or).collect::<Vec<_>>(),
                    [false, true, false]
                );
            });
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}

/// Several ≠ alternatives on one column show a warning; the suggested operator for a new
/// alternative to ≠ avoids it.
#[gpui_kit::test]
fn not_equal_alternatives_are_explained(cx: &mut TestAppContext) {
    let outcome = (|| -> Result<(), Box<dyn std::error::Error>> {
        let (handle, view) = fixture(cx)?;
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |this, cx| {
                this.current_mut().filters_open = true;
                this.add_filter(window, cx);
                let first = this.current().drafts.filters[0].id;
                let unequal = || Edit::Operator(Some(CompareOp::NotEquals), false);
                this.edit_filter(0, first, unequal(), window, cx);
                this.add_alternative(first, window, cx);
                assert!(!super::alternatives_exclude_nothing(
                    &this.current().drafts.filters
                ));
                let second = this.current().drafts.filters[1].id;
                this.edit_filter(0, second, unequal(), window, cx);
                assert!(super::alternatives_exclude_nothing(
                    &this.current().drafts.filters
                ));
            });
            window.render_frame(cx);
            assert!(
                window
                    .find(("filter-group-hint", 0usize))
                    .bounds()
                    .size
                    .height
                    > gpui_kit::px(0.)
            );
        })?;
        Ok(())
    })();
    assert!(outcome.is_ok(), "{outcome:?}");
}
