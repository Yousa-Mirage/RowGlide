//! Strict literal parsing; no locale, timezone guessing, rounding or float-based decimals.

use super::{FilterError, FilterKind, FilterValue, ValueProblem, filter_data_type, filter_kind};
use arrow_schema::DataType;

/// Parse an editor literal according to the decoded source type, validating its entire input.
/// Text preserves whitespace. Other families accept surrounding whitespace but no trailing junk.
pub fn parse_filter_value(data_type: &DataType, input: &str) -> Result<FilterValue, FilterError> {
    let data_type = filter_data_type(data_type);
    let kind = filter_kind(data_type).ok_or(FilterError::UnsupportedType)?;
    let trimmed = input.trim();
    Ok(match kind {
        FilterKind::Text => FilterValue::Text(input.into()),
        FilterKind::Integer => {
            let value = trimmed
                .parse::<i64>()
                .map_err(|_| FilterError::Value(ValueProblem::SignedInteger))?;
            let valid = match data_type {
                DataType::Int8 => i8::try_from(value).is_ok(),
                DataType::Int16 => i16::try_from(value).is_ok(),
                DataType::Int32 => i32::try_from(value).is_ok(),
                _ => true,
            };
            if !valid {
                return Err(FilterError::Value(ValueProblem::SignedInteger));
            }
            FilterValue::Integer(value)
        }
        FilterKind::Unsigned => {
            let value = trimmed
                .parse::<u64>()
                .map_err(|_| FilterError::Value(ValueProblem::UnsignedInteger))?;
            let valid = match data_type {
                DataType::UInt8 => u8::try_from(value).is_ok(),
                DataType::UInt16 => u16::try_from(value).is_ok(),
                DataType::UInt32 => u32::try_from(value).is_ok(),
                _ => true,
            };
            if !valid {
                return Err(FilterError::Value(ValueProblem::UnsignedInteger));
            }
            FilterValue::Unsigned(value)
        }
        FilterKind::Float => {
            let value = trimmed
                .parse::<f64>()
                .map_err(|_| FilterError::Value(ValueProblem::FiniteNumber))?;
            if !value.is_finite()
                || matches!(data_type, DataType::Float32) && !(value as f32).is_finite()
            {
                return Err(FilterError::Value(ValueProblem::FiniteNumber));
            }
            FilterValue::Float(value)
        }
        FilterKind::Boolean => FilterValue::Boolean(match trimmed {
            "true" => true,
            "false" => false,
            _ => return Err(FilterError::Value(ValueProblem::Boolean)),
        }),
        FilterKind::Decimal => {
            let (precision, scale) = match data_type {
                DataType::Decimal32(p, s)
                | DataType::Decimal64(p, s)
                | DataType::Decimal128(p, s)
                | DataType::Decimal256(p, s) => (*p, *s),
                _ => return Err(FilterError::UnsupportedType),
            };
            FilterValue::Decimal(decimal(trimmed, precision, scale)?)
        }
        FilterKind::Date => FilterValue::Date(super::temporal::date(trimmed)?),
        FilterKind::Timestamp => {
            FilterValue::Timestamp(super::temporal::timestamp(trimmed, data_type)?)
        }
        FilterKind::Time => FilterValue::Time(super::temporal::time(trimmed, data_type)?),
    })
}

/// Normalize decimal magnitude at the exact source scale, rejecting any nonzero excess digits.
fn decimal(input: &str, precision: u8, scale: i8) -> Result<String, FilterError> {
    let error = || FilterError::Value(ValueProblem::Decimal);
    let negative = input.starts_with('-');
    let unsigned = input.strip_prefix(['-', '+']).unwrap_or(input);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(error());
    }
    let scale = usize::try_from(scale).map_err(|_| error())?;
    if fraction
        .get(scale..)
        .is_some_and(|tail| tail.bytes().any(|b| b != b'0'))
    {
        return Err(error());
    }
    let whole = whole.trim_start_matches('0');
    let mut fraction = fraction.chars().take(scale).collect::<String>();
    fraction.extend(std::iter::repeat_n(
        '0',
        scale.saturating_sub(fraction.len()),
    ));
    let digits = format!("{whole}{fraction}");
    if digits.trim_start_matches('0').len() > usize::from(precision)
        || whole.len() > usize::from(precision).saturating_sub(scale)
    {
        return Err(error());
    }
    let sign = if negative && digits.bytes().any(|b| b != b'0') {
        "-"
    } else {
        ""
    };
    let whole = if whole.is_empty() { "0" } else { whole };
    Ok(if scale == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_schema::TimeUnit;

    /// All parser boundaries reject overflow, junk, nonfinite values and calendar mistakes.
    #[test]
    fn rejects_invalid_literals() {
        for (kind, text) in [
            (DataType::Int8, "128"),
            (DataType::UInt8, "256"),
            (DataType::UInt64, "-1"),
            (DataType::Int64, "1.0"),
            (DataType::Float64, "NaN"),
            (DataType::Float32, "1e40"),
            (DataType::Boolean, "yes"),
            (DataType::Date32, "2026-02-29"),
            (DataType::Date32, "2026-1-01"),
            (DataType::Decimal128(4, 2), "100.00"),
            (DataType::Decimal128(4, 2), "1e1"),
            (
                DataType::Timestamp(TimeUnit::Second, None),
                "2026-01-01T00:00:00.1",
            ),
            (
                DataType::Timestamp(TimeUnit::Microsecond, None),
                "2026-01-01T00:00:00Z",
            ),
            (
                DataType::Timestamp(TimeUnit::Nanosecond, None),
                "9999-01-01T00:00:00",
            ),
        ] {
            assert!(parse_filter_value(&kind, text).is_err(), "{kind:?}: {text}");
        }
        assert_eq!(
            parse_filter_value(
                &DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                "2026-01-01T01:30:00+01:30"
            ),
            Ok(FilterValue::Timestamp("2026-01-01T00:00:00Z".into()))
        );
    }
}
