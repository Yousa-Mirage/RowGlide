//! One-time column measurement from headers and the first retained Arrow batch.

use crate::cells;
use arrow_array::RecordBatch;
use arrow_schema::{DataType, Field, Schema};
use gpui_kit::{Pixels, px};
use rowglide_core::{Cancellation, QueryError};
use std::collections::HashSet;

/// Build the exact name/type label shared by rendering and width measurement.
pub(crate) fn header(field: &Field) -> String {
    format!(
        "{} · {}",
        field.name(),
        cells::type_label(field.data_type())
    )
}

/// Whether Browse exposes a sort indicator for this Arrow field.
pub(crate) fn sortable(field: &Field) -> bool {
    !matches!(
        field.data_type(),
        DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(_, _)
            | DataType::Struct(_)
            | DataType::Map(_, _)
    )
}

/// Measure one batch's displayed summaries, including nulls and nested-value counts.
/// The caller supplies font measurement, allowing background shaping and pure tests.
/// Widths include cell padding and optional sort indicators, and stay within 64–480 px
/// at actual size; `scale` is the interface zoom factor applied to those layout sizes,
/// while `measure` already shapes text at the zoomed font size.
/// Repeated summaries are measured once per column; a capped column stops scanning.
/// No subsequent batch or full-value serialization participates in sizing. Cancellation
/// is checked between columns and cells and propagates without publishing partial widths.
pub(crate) fn measure_columns(
    schema: &Schema,
    batch: Option<&RecordBatch>,
    sorting: bool,
    cancel: &Cancellation,
    scale: f32,
    mut measure: impl FnMut(&str) -> Pixels,
) -> Result<Vec<Pixels>, QueryError> {
    let padding = px(24. * scale);
    let (minimum, maximum) = (px(64. * scale), px(480. * scale));
    schema
        .fields()
        .iter()
        .enumerate()
        .map(|(column, field)| {
            cancel.check()?;
            let sort_width = if sorting && sortable(field) {
                px(20. * scale)
            } else {
                px(0.)
            };
            let mut width = measure(&header(field)) + padding + sort_width;
            let mut seen = HashSet::new();
            if let Some(array) = batch.and_then(|batch| batch.columns().get(column)) {
                for row in 0..array.len() {
                    cancel.check()?;
                    if width >= maximum {
                        break;
                    }
                    let label = cells::summary(array, row);
                    if seen.insert(label.clone()) {
                        width = width.max(measure(&label) + padding);
                    }
                }
            }
            Ok(width.clamp(minimum, maximum))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{ArrayRef, StringArray};
    use std::{error::Error, sync::Arc};

    /// Headers, nulls and bounded long strings determine widths from the supplied batch only.
    #[test]
    fn first_batch_widths_include_headers_and_cap_long_values() -> Result<(), Box<dyn Error>> {
        let schema = Arc::new(Schema::new(vec![Field::new("name", DataType::Utf8, true)]));
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(StringArray::from(vec![
                Some("a sufficiently wide value"),
                None,
            ])) as ArrayRef],
        )?;
        let measured = measure_columns(
            &schema,
            Some(&batch),
            true,
            &Cancellation::default(),
            1.,
            |text| px(text.chars().count() as f32 * 10.),
        )?;
        assert_eq!(measured, vec![px(274.)]);
        let empty = measure_columns(&schema, None, true, &Cancellation::default(), 1., |text| {
            px(text.chars().count() as f32 * 10.)
        })?;
        assert_eq!(
            empty,
            vec![px(
                header(schema.field(0)).chars().count() as f32 * 10. + 44.
            )]
        );
        let long = RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(StringArray::from(vec!["x".repeat(1000)]))],
        )?;
        assert_eq!(
            measure_columns(
                &schema,
                Some(&long),
                false,
                &Cancellation::default(),
                1.,
                |text| px(text.len() as f32 * 10.)
            )?,
            vec![px(480.)]
        );
        Ok(())
    }

    /// Repeated values avoid redundant shaping; later rows are unnecessary after the cap.
    #[test]
    fn repeated_values_and_capped_columns_bound_measurement() -> Result<(), Box<dyn Error>> {
        let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Utf8, true)]));
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(StringArray::from(vec![
                None,
                None,
                Some("repeat"),
                Some("repeat"),
            ]))],
        )?;
        let mut labels = Vec::new();
        measure_columns(
            &schema,
            Some(&batch),
            false,
            &Cancellation::default(),
            1.,
            |text| {
                labels.push(text.to_owned());
                px(40.)
            },
        )?;
        assert_eq!(
            labels,
            vec![header(schema.field(0)), "null".into(), "repeat".into()]
        );
        let mut calls = 0;
        assert_eq!(
            measure_columns(
                &schema,
                Some(&batch),
                true,
                &Cancellation::default(),
                1.,
                |_| {
                    calls += 1;
                    px(1000.)
                }
            )?,
            vec![px(480.)]
        );
        assert_eq!(calls, 1);
        let cancel = Cancellation::default();
        cancel.cancel();
        assert!(matches!(
            measure_columns(&schema, Some(&batch), false, &cancel, 1., |_| px(40.)),
            Err(QueryError::Cancelled)
        ));
        Ok(())
    }
}
