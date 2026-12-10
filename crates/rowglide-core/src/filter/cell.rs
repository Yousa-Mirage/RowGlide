//! Exact filter literals taken from one retained Arrow cell.
//!
//! A quick filter must select precisely the value shown in the cell, so the literal is
//! written at the column's own resolution: temporal values keep every fractional digit
//! of their unit (a coarser literal would name a whole period), Float32 values are
//! written as their widened Float64 value (DuckDB compares FLOAT columns with a DOUBLE
//! parameter after widening), and decimals keep their source scale. The literal then
//! passes the same strict parser as typed editor input.

use super::{
    FilterError, FilterValue, TemporalMatch, filter_data_type, parse_filter_value, temporal_match,
};
use arrow_array::{
    Array,
    cast::AsArray,
    types::{
        Date32Type, Date64Type, Decimal32Type, Decimal64Type, Decimal128Type, Decimal256Type,
        Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, Time32MillisecondType,
        Time32SecondType, Time64MicrosecondType, Time64NanosecondType, TimestampMicrosecondType,
        TimestampMillisecondType, TimestampNanosecondType, TimestampSecondType, UInt8Type,
        UInt16Type, UInt32Type, UInt64Type,
    },
};
use arrow_schema::{DataType, TimeUnit};

/// Convert the cell at `row` of `array` into a literal that matches exactly that value in
/// a source column of `data_type`.
///
/// Returns `Ok(None)` for a null cell, whose only filters are null tests. Dictionary
/// arrays are decoded through their values. Returns `FilterError::UnsupportedType` for
/// nested or otherwise unfilterable columns and out-of-range rows, and the parser's
/// error when the value cannot be written exactly (such as NaN, infinity or a zoned
/// timestamp with sub-microsecond digits). Never truncates text or rounds numbers.
pub fn cell_filter_value(
    data_type: &DataType,
    array: &dyn Array,
    row: usize,
) -> Result<Option<FilterValue>, FilterError> {
    let Some(literal) = cell_literal(array, row)? else {
        return Ok(None);
    };
    let value = parse_filter_value(data_type, &literal)?;
    if let FilterValue::Date(text) | FilterValue::Timestamp(text) | FilterValue::Time(text) = &value
        && !matches!(
            temporal_match(filter_data_type(data_type), text)?,
            TemporalMatch::Exact(_)
        )
    {
        // A written literal at the cell's own unit is always exact; guard the invariant.
        return Err(FilterError::ValueType);
    }
    Ok(Some(value))
}

/// Write the cell as editor text, or `None` when it is null.
///
/// Fails with `FilterError::UnsupportedType` for types without a filter literal, for a
/// row outside the array and for temporal values outside chrono's range.
fn cell_literal(array: &dyn Array, row: usize) -> Result<Option<String>, FilterError> {
    let unsupported = || FilterError::UnsupportedType;
    if row >= array.len() {
        return Err(unsupported());
    }
    if array.is_null(row) {
        return Ok(None);
    }
    /// Format a primitive value with `Display`, failing if the downcast is unavailable.
    macro_rules! display {
        ($type:ty) => {
            array
                .as_primitive_opt::<$type>()
                .ok_or_else(unsupported)?
                .value(row)
                .to_string()
        };
    }
    /// Format a decimal at its source scale.
    macro_rules! decimal {
        ($type:ty) => {
            array
                .as_primitive_opt::<$type>()
                .ok_or_else(unsupported)?
                .value_as_string(row)
        };
    }
    /// Convert a temporal primitive with `$convert` and format it with `$format`.
    macro_rules! temporal {
        ($type:ty, $convert:ident, $format:expr) => {
            array
                .as_primitive_opt::<$type>()
                .ok_or_else(unsupported)?
                .$convert(row)
                .ok_or_else(unsupported)?
                .format($format)
                .to_string()
        };
    }
    Ok(Some(match array.data_type() {
        DataType::Dictionary(_, _) => {
            let dictionary = array.as_any_dictionary_opt().ok_or_else(unsupported)?;
            let key = dictionary
                .normalized_keys()
                .get(row)
                .copied()
                .ok_or_else(unsupported)?;
            return cell_literal(dictionary.values().as_ref(), key);
        }
        DataType::Utf8 => array
            .as_string_opt::<i32>()
            .ok_or_else(unsupported)?
            .value(row)
            .to_owned(),
        DataType::LargeUtf8 => array
            .as_string_opt::<i64>()
            .ok_or_else(unsupported)?
            .value(row)
            .to_owned(),
        DataType::Utf8View => array
            .as_string_view_opt()
            .ok_or_else(unsupported)?
            .value(row)
            .to_owned(),
        DataType::Boolean => array
            .as_boolean_opt()
            .ok_or_else(unsupported)?
            .value(row)
            .to_string(),
        DataType::Int8 => display!(Int8Type),
        DataType::Int16 => display!(Int16Type),
        DataType::Int32 => display!(Int32Type),
        DataType::Int64 => display!(Int64Type),
        DataType::UInt8 => display!(UInt8Type),
        DataType::UInt16 => display!(UInt16Type),
        DataType::UInt32 => display!(UInt32Type),
        DataType::UInt64 => display!(UInt64Type),
        DataType::Float32 => f64::from(
            array
                .as_primitive_opt::<Float32Type>()
                .ok_or_else(unsupported)?
                .value(row),
        )
        .to_string(),
        DataType::Float64 => display!(Float64Type),
        DataType::Decimal32(_, _) => decimal!(Decimal32Type),
        DataType::Decimal64(_, _) => decimal!(Decimal64Type),
        DataType::Decimal128(_, _) => decimal!(Decimal128Type),
        DataType::Decimal256(_, _) => decimal!(Decimal256Type),
        DataType::Date32 => temporal!(Date32Type, value_as_date, "%Y-%m-%d"),
        DataType::Date64 => temporal!(Date64Type, value_as_date, "%Y-%m-%d"),
        DataType::Timestamp(unit, zone) => {
            let zone = if zone.is_some() { "Z" } else { "" };
            let text = match unit {
                TimeUnit::Second => {
                    temporal!(TimestampSecondType, value_as_datetime, "%Y-%m-%d %H:%M:%S")
                }
                TimeUnit::Millisecond => temporal!(
                    TimestampMillisecondType,
                    value_as_datetime,
                    "%Y-%m-%d %H:%M:%S%.3f"
                ),
                TimeUnit::Microsecond => temporal!(
                    TimestampMicrosecondType,
                    value_as_datetime,
                    "%Y-%m-%d %H:%M:%S%.6f"
                ),
                TimeUnit::Nanosecond => temporal!(
                    TimestampNanosecondType,
                    value_as_datetime,
                    "%Y-%m-%d %H:%M:%S%.9f"
                ),
            };
            format!("{text}{zone}")
        }
        DataType::Time32(TimeUnit::Second) => {
            temporal!(Time32SecondType, value_as_time, "%H:%M:%S")
        }
        DataType::Time32(TimeUnit::Millisecond) => {
            temporal!(Time32MillisecondType, value_as_time, "%H:%M:%S%.3f")
        }
        DataType::Time64(TimeUnit::Microsecond) => {
            temporal!(Time64MicrosecondType, value_as_time, "%H:%M:%S%.6f")
        }
        DataType::Time64(TimeUnit::Nanosecond) => {
            temporal!(Time64NanosecondType, value_as_time, "%H:%M:%S%.9f")
        }
        _ => return Err(unsupported()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{
        ArrayRef, DictionaryArray, Float32Array, Float64Array, ListArray, StringArray,
        TimestampMicrosecondArray, TimestampNanosecondArray, types::Int32Type,
    };
    use std::sync::Arc;

    /// Text keeps whitespace, dictionaries decode and nulls yield no literal.
    #[test]
    fn text_dictionary_and_null() -> Result<(), FilterError> {
        let text = StringArray::from(vec![Some(" padded "), None]);
        assert_eq!(
            cell_filter_value(&DataType::Utf8, &text, 0)?,
            Some(FilterValue::Text(" padded ".into()))
        );
        assert_eq!(cell_filter_value(&DataType::Utf8, &text, 1)?, None);
        let dictionary: DictionaryArray<Int32Type> =
            vec![Some("b"), Some("a"), None].into_iter().collect();
        let data_type = dictionary.data_type().clone();
        assert_eq!(
            cell_filter_value(&data_type, &dictionary, 1)?,
            Some(FilterValue::Text("a".into()))
        );
        assert_eq!(cell_filter_value(&data_type, &dictionary, 2)?, None);
        assert_eq!(
            cell_filter_value(&DataType::Utf8, &text, 2),
            Err(FilterError::UnsupportedType)
        );
        Ok(())
    }

    /// Float32 widens exactly; non-finite floats have no comparison literal.
    #[test]
    fn floats_are_exact_or_rejected() -> Result<(), FilterError> {
        let single = Float32Array::from(vec![0.1_f32]);
        assert_eq!(
            cell_filter_value(&DataType::Float32, &single, 0)?,
            Some(FilterValue::Float(f64::from(0.1_f32)))
        );
        let double = Float64Array::from(vec![f64::NAN, 1e300]);
        assert!(cell_filter_value(&DataType::Float64, &double, 0).is_err());
        assert_eq!(
            cell_filter_value(&DataType::Float64, &double, 1)?,
            Some(FilterValue::Float(1e300))
        );
        Ok(())
    }

    /// Whole-second and zoned timestamps keep their unit's digits and name one instant.
    #[test]
    fn timestamps_keep_full_precision() -> Result<(), FilterError> {
        let naive = TimestampMicrosecondArray::from(vec![1_767_225_600_000_000_i64]);
        assert_eq!(
            cell_filter_value(&DataType::Timestamp(TimeUnit::Microsecond, None), &naive, 0)?,
            Some(FilterValue::Timestamp("2026-01-01T00:00:00.000000".into()))
        );
        let zoned_type = DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into()));
        let zoned = TimestampNanosecondArray::from(vec![1_767_225_600_000_001_000_i64, 1])
            .with_timezone("UTC");
        assert!(matches!(
            cell_filter_value(&zoned_type, &zoned, 0)?,
            Some(FilterValue::Timestamp(_))
        ));
        // Zoned filters stop at microseconds, so a nanosecond remainder has no literal.
        assert!(cell_filter_value(&zoned_type, &zoned, 1).is_err());
        Ok(())
    }

    /// Nested values are not filterable from a cell.
    #[test]
    fn nested_values_are_unsupported() {
        let list = ListArray::from_iter_primitive::<Int32Type, _, _>(vec![Some(vec![Some(1)])]);
        let array: ArrayRef = Arc::new(list);
        assert_eq!(
            cell_filter_value(array.data_type(), array.as_ref(), 0),
            Err(FilterError::UnsupportedType)
        );
    }
}
