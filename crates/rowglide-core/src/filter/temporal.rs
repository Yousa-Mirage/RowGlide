//! Temporal filter literals: accepted precisions and the instant or period each names.
//!
//! A literal may be coarser than its column. `2024-03` on a timestamp column names all of
//! March, so `=` matches within it, `≤` includes all of it and `>` starts after it. A
//! literal at the column's own resolution names one exact value. Zoned timestamps
//! without an explicit offset are read in the column's fixed time zone (DuckDB exports
//! every TIMESTAMPTZ as UTC), matching how the table displays them.

#[cfg(any(test, feature = "test-support"))]
use super::CompareOp;
use super::{FilterError, ValueProblem};
use arrow_schema::{DataType, TimeUnit};
use chrono::{Datelike, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};

/// Largest year a period end may reach; later ends leave the period open-ended.
const MAX_YEAR: i32 = 9999;

/// How much of a temporal literal was written; coarser literals name a period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Precision {
    /// Only `YYYY`.
    Year,
    /// `YYYY-MM`.
    Month,
    /// A complete calendar date.
    Day,
    /// Hours and minutes.
    Minute,
    /// Whole seconds without a fraction.
    Second,
    /// Seconds with 1–9 fractional digits; always one exact value.
    Fraction,
}

/// Comparable temporal value of one column family.
///
/// Zoned timestamps are held as UTC wall-clock values; values of different variants
/// never meet because each literal is parsed for its own column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TemporalPoint {
    /// Calendar date.
    Date(NaiveDate),
    /// Naive date-time, or a zoned instant converted to UTC.
    DateTime(NaiveDateTime),
    /// Time of day.
    Time(NaiveTime),
}

/// The values a validated temporal literal selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TemporalMatch {
    /// The literal is at the column's resolution and names exactly one value.
    Exact(TemporalPoint),
    /// The literal is coarser and names the half-open period `[start, end)`; `end` is
    /// `None` when the period runs to the end of the representable domain.
    Period {
        /// First value inside the period.
        start: TemporalPoint,
        /// First value after the period, if representable.
        end: Option<TemporalPoint>,
    },
}

impl TemporalMatch {
    /// Decide whether `actual` satisfies `op` against this literal.
    ///
    /// Periods follow calendar intuition: `=` is "within", `≠` "outside", `>` "after the
    /// period", `≥` "from its start", `<` "before it" and `≤` "up to its end". Returns
    /// `FilterError::Operator` for text-only operators.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn matches(
        &self,
        op: CompareOp,
        actual: TemporalPoint,
    ) -> Result<bool, FilterError> {
        let (start, end) = match *self {
            Self::Exact(value) => (value, Some(value)),
            Self::Period { start, end } => (start, end),
        };
        let exact = matches!(self, Self::Exact(_));
        // `after_end` is true once `actual` lies beyond the literal.
        let after_end = match end {
            Some(end) if exact => actual > end,
            Some(end) => actual >= end,
            None => false,
        };
        Ok(match op {
            CompareOp::Equals => actual >= start && !after_end,
            CompareOp::NotEquals => actual < start || after_end,
            CompareOp::GreaterThan => after_end,
            CompareOp::GreaterThanOrEqual => actual >= start,
            CompareOp::LessThan => actual < start,
            CompareOp::LessThanOrEqual => !after_end,
            _ => return Err(FilterError::Operator),
        })
    }
}

/// Validate a date-column literal (`YYYY`, `YYYY-MM` or `YYYY-MM-DD`) and return it
/// trimmed as its canonical text.
pub(super) fn date(input: &str) -> Result<String, FilterError> {
    date_part(input)?;
    Ok(input.into())
}

/// Validate a timestamp literal for `data_type` and return its canonical text.
///
/// Accepts a date of any precision, optionally followed by `T` or a space and
/// `HH:MM[:SS[.fraction]]`. Zoned columns also accept `Z` or `±HH:MM` after a time and
/// normalize such input to UTC with a `Z` suffix; without an offset the column's zone
/// applies. Rejects fractions finer than the column unit, zoned fractions below a
/// microsecond, offsets on naive columns and starts outside the column's range.
pub(super) fn timestamp(input: &str, data_type: &DataType) -> Result<String, FilterError> {
    let literal = timestamp_literal(input, data_type)?;
    Ok(literal.canonical)
}

/// Validate a time-of-day literal `HH:MM[:SS[.fraction]]` for `data_type` and return it
/// unchanged as canonical text; fractions finer than the column unit are rejected.
pub(super) fn time(input: &str, data_type: &DataType) -> Result<String, FilterError> {
    let (value, _) = time_part(input)?;
    check_fraction(value.nanosecond(), unit_divisor(time_unit(data_type)?))?;
    Ok(input.into())
}

/// Describe the values a canonical temporal `literal` selects in a column of `data_type`.
///
/// `literal` must already have passed the matching validator; errors here mean the
/// value does not belong to the column family.
pub(crate) fn temporal_match(
    data_type: &DataType,
    literal: &str,
) -> Result<TemporalMatch, FilterError> {
    match data_type {
        DataType::Date32 | DataType::Date64 => {
            let (start, precision) = date_part(literal)?;
            Ok(match precision {
                Precision::Day => TemporalMatch::Exact(TemporalPoint::Date(start)),
                _ => TemporalMatch::Period {
                    start: TemporalPoint::Date(start),
                    end: calendar_end(start, precision).map(TemporalPoint::Date),
                },
            })
        }
        DataType::Timestamp(unit, _) => {
            let literal = timestamp_literal(literal, data_type)?;
            let start = TemporalPoint::DateTime(literal.start);
            let exact = literal.precision == Precision::Fraction
                || literal.precision == Precision::Second && *unit == TimeUnit::Second;
            if exact {
                return Ok(TemporalMatch::Exact(start));
            }
            let end = match literal.precision {
                Precision::Year | Precision::Month | Precision::Day => {
                    calendar_end(literal.local.date(), literal.precision)
                        .map(|date| date.and_time(NaiveTime::MIN) - literal.offset)
                }
                Precision::Minute => Some(literal.start + TimeDelta::minutes(1)),
                _ => Some(literal.start + TimeDelta::seconds(1)),
            }
            .filter(|end| end.year() <= MAX_YEAR && ticks(*end, *unit).is_some());
            Ok(TemporalMatch::Period {
                start,
                end: end.map(TemporalPoint::DateTime),
            })
        }
        DataType::Time32(unit) | DataType::Time64(unit) => {
            let (value, precision) = time_part(literal)?;
            let step = match precision {
                Precision::Minute => TimeDelta::minutes(1),
                Precision::Second if *unit != TimeUnit::Second => TimeDelta::seconds(1),
                _ => return Ok(TemporalMatch::Exact(TemporalPoint::Time(value))),
            };
            // Periods ending at midnight run to the end of the day.
            let (end, wrapped) = value.overflowing_add_signed(step);
            Ok(TemporalMatch::Period {
                start: TemporalPoint::Time(value),
                end: (wrapped == 0).then_some(TemporalPoint::Time(end)),
            })
        }
        _ => Err(FilterError::ValueType),
    }
}

/// Parsed timestamp literal with its start instant and the offset it was read in.
struct TimestampLiteral {
    /// Wall-clock start in the literal's offset (or naive), before conversion.
    local: NaiveDateTime,
    /// Start converted to UTC for zoned columns; equal to `local` for naive columns.
    start: NaiveDateTime,
    /// Offset subtracted from `local` to obtain `start`.
    offset: TimeDelta,
    /// Coarsest written component.
    precision: Precision,
    /// Canonical text returned to callers.
    canonical: String,
}

/// Parse and range-check a timestamp literal; see `timestamp` for the accepted forms.
fn timestamp_literal(input: &str, data_type: &DataType) -> Result<TimestampLiteral, FilterError> {
    let DataType::Timestamp(unit, zone) = data_type else {
        return Err(FilterError::UnsupportedType);
    };
    let syntax = || {
        FilterError::Value(ValueProblem::TimestampSyntax {
            zoned: zone.is_some(),
        })
    };
    let (date_text, rest) = match input.find(['T', ' ']) {
        Some(index) => (&input[..index], Some(&input[index + 1..])),
        None => (input, None),
    };
    let (date, date_precision) = date_part(date_text)?;
    let (local, precision, written_offset, time_text) = match rest {
        None => (date.and_time(NaiveTime::MIN), date_precision, None, None),
        Some(rest) => {
            if date_precision != Precision::Day {
                return Err(syntax());
            }
            let (time_text, written_offset) = split_offset(rest)?;
            let (time, precision) = time_part(time_text)?;
            (
                date.and_time(time),
                precision,
                written_offset,
                Some(time_text),
            )
        }
    };
    let offset = match (written_offset, zone) {
        (Some(_), None) => {
            return Err(FilterError::Value(ValueProblem::UnexpectedOffset));
        }
        (Some(offset), Some(_)) => offset,
        (None, Some(zone)) => column_offset(zone)?,
        (None, None) => TimeDelta::zero(),
    };
    let start = local - offset;
    check_fraction(start.nanosecond(), unit_divisor(*unit))?;
    // The supported zoned engine representation is microseconds; reject lossy input
    // in the shared validator so UI and backend enforce the same boundary.
    if zone.is_some() && !start.nanosecond().is_multiple_of(1000) {
        return Err(FilterError::Value(ValueProblem::ZonedFraction));
    }
    if ticks(start, *unit).is_none() {
        return Err(FilterError::Value(ValueProblem::TimestampRange));
    }
    let canonical = match (written_offset, time_text) {
        // An explicit offset is normalized to UTC at the precision the user wrote.
        (Some(_), _) => {
            let format = match precision {
                Precision::Minute => "%Y-%m-%dT%H:%M",
                Precision::Second => "%Y-%m-%dT%H:%M:%S",
                _ => "%Y-%m-%dT%H:%M:%S%.f",
            };
            format!("{}Z", start.format(format))
        }
        (None, Some(time_text)) => format!("{date_text}T{time_text}"),
        (None, None) => date_text.into(),
    };
    Ok(TimestampLiteral {
        local,
        start,
        offset,
        precision,
        canonical,
    })
}

/// Split a trailing `Z` or `±HH:MM` offset from a time literal.
///
/// Text without such a suffix, including text whose last six bytes do not start on a
/// character boundary, is returned whole with no offset; a malformed `±` suffix fails
/// with `ValueProblem::Offset`.
fn split_offset(text: &str) -> Result<(&str, Option<TimeDelta>), FilterError> {
    if let Some(time) = text.strip_suffix('Z') {
        return Ok((time, Some(TimeDelta::zero())));
    }
    // The offset is six ASCII bytes; a split inside a multi-byte character means
    // there is none, and the time parser then rejects the text.
    let Some((time, offset)) = text
        .len()
        .checked_sub(6)
        .and_then(|split| text.split_at_checked(split))
    else {
        return Ok((text, None));
    };
    if !offset.starts_with(['+', '-']) {
        return Ok((text, None));
    }
    let parsed = offset
        .parse::<FixedOffset>()
        .map_err(|_| FilterError::Value(ValueProblem::Offset))?;
    Ok((
        time,
        Some(TimeDelta::seconds(i64::from(parsed.local_minus_utc()))),
    ))
}

/// Offset of a column time zone that names a fixed offset (`UTC`, `Z`, `±HH:MM`).
///
/// Named regional zones would need daylight-saving rules; such columns require the
/// literal to carry its own offset.
fn column_offset(zone: &str) -> Result<TimeDelta, FilterError> {
    if zone.eq_ignore_ascii_case("UTC") || zone == "Z" {
        return Ok(TimeDelta::zero());
    }
    zone.parse::<FixedOffset>()
        .map(|offset| TimeDelta::seconds(i64::from(offset.local_minus_utc())))
        .map_err(|_| FilterError::Value(ValueProblem::MissingOffset))
}

/// Parse `YYYY`, `YYYY-MM` or `YYYY-MM-DD` into the first day it names.
fn date_part(text: &str) -> Result<(NaiveDate, Precision), FilterError> {
    let syntax = FilterError::Value(ValueProblem::DateSyntax);
    let shape = |s: &str| {
        s.bytes().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    };
    if !matches!(text.len(), 4 | 7 | 10) || !shape(text) {
        return Err(syntax);
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<u32>().ok();
    let year = number(0..4).and_then(|year| i32::try_from(year).ok());
    let month = if text.len() >= 7 {
        number(5..7)
    } else {
        Some(1)
    };
    let day = if text.len() == 10 {
        number(8..10)
    } else {
        Some(1)
    };
    let date = year
        .zip(month)
        .zip(day)
        .and_then(|((year, month), day)| NaiveDate::from_ymd_opt(year, month, day))
        .filter(|date| date.year() >= 1)
        .ok_or(FilterError::Value(ValueProblem::CalendarDate))?;
    let precision = match text.len() {
        4 => Precision::Year,
        7 => Precision::Month,
        _ => Precision::Day,
    };
    Ok((date, precision))
}

/// Parse `HH:MM`, `HH:MM:SS` or `HH:MM:SS.f` (1–9 digits) as a time of day.
fn time_part(text: &str) -> Result<(NaiveTime, Precision), FilterError> {
    let syntax = || FilterError::Value(ValueProblem::TimeSyntax);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (clock, fraction) = match text.split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (text, None),
    };
    let fields = clock.split(':').collect::<Vec<_>>();
    if !matches!(fields.len(), 2 | 3)
        || fields
            .iter()
            .any(|field| field.len() != 2 || !digits(field))
    {
        return Err(syntax());
    }
    let (precision, nanos) = match fraction {
        None => (
            if fields.len() == 2 {
                Precision::Minute
            } else {
                Precision::Second
            },
            0,
        ),
        Some(fraction) if fields.len() == 3 && digits(fraction) && fraction.len() <= 9 => {
            let padded = format!("{fraction:0<9}");
            (
                Precision::Fraction,
                padded.parse::<u32>().map_err(|_| syntax())?,
            )
        }
        Some(_) => return Err(syntax()),
    };
    let number = |field: &str| field.parse::<u32>().ok();
    let hour = number(fields[0]);
    let minute = number(fields[1]);
    let second = fields.get(2).map_or(Some(0), |field| number(field));
    let time = hour
        .zip(minute)
        .zip(second)
        .and_then(|((hour, minute), second)| {
            NaiveTime::from_hms_nano_opt(hour, minute, second, nanos)
        })
        .ok_or(FilterError::Value(ValueProblem::TimeOfDay))?;
    Ok((time, precision))
}

/// First day after the year or month starting at `start`, or `None` beyond `MAX_YEAR`.
fn calendar_end(start: NaiveDate, precision: Precision) -> Option<NaiveDate> {
    let (year, month) = match precision {
        Precision::Year => (start.year() + 1, 1),
        Precision::Month if start.month() == 12 => (start.year() + 1, 1),
        Precision::Month => (start.year(), start.month() + 1),
        _ => return start.succ_opt().filter(|date| date.year() <= MAX_YEAR),
    };
    (year <= MAX_YEAR)
        .then(|| NaiveDate::from_ymd_opt(year, month, 1))
        .flatten()
}

/// Reject sub-unit digits: a fraction the column cannot store matches nothing exactly.
fn check_fraction(nanos: u32, divisor: u32) -> Result<(), FilterError> {
    if nanos.is_multiple_of(divisor) {
        Ok(())
    } else {
        Err(FilterError::Value(ValueProblem::Fraction))
    }
}

/// Unit of a time-of-day column.
fn time_unit(data_type: &DataType) -> Result<TimeUnit, FilterError> {
    match data_type {
        DataType::Time32(unit) | DataType::Time64(unit) => Ok(*unit),
        _ => Err(FilterError::UnsupportedType),
    }
}

/// Nanoseconds per tick of `unit`.
fn unit_divisor(unit: TimeUnit) -> u32 {
    match unit {
        TimeUnit::Second => 1_000_000_000,
        TimeUnit::Millisecond => 1_000_000,
        TimeUnit::Microsecond => 1000,
        TimeUnit::Nanosecond => 1,
    }
}

/// Signed ticks of `value` since the Unix epoch in `unit`, or `None` outside `i64`.
fn ticks(value: NaiveDateTime, unit: TimeUnit) -> Option<i64> {
    let value = value.and_utc();
    let per_second = 1_000_000_000 / i128::from(unit_divisor(unit));
    let ticks = i128::from(value.timestamp()) * per_second
        + i128::from(value.timestamp_subsec_nanos() / unit_divisor(unit));
    i64::try_from(ticks).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Non-ASCII text where an offset would start is rejected as a value, not a panic.
    #[test]
    fn non_ascii_time_is_rejected() {
        let column = DataType::Timestamp(TimeUnit::Microsecond, None);
        for text in [
            "2024-01-01 é23456",
            "2024-01-01 12:00:0é",
            "2024-01-01 时间",
        ] {
            assert!(
                crate::parse_filter_value(&column, text).is_err(),
                "{text} should be rejected"
            );
        }
        assert_eq!(split_offset("é23456"), Ok(("é23456", None)));
    }

    /// Shorthand for a UTC-zoned microsecond timestamp column.
    fn zoned() -> DataType {
        DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
    }

    /// Build a naive date-time point from text.
    fn at(text: &str) -> Result<TemporalPoint, chrono::ParseError> {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").map(TemporalPoint::DateTime)
    }

    /// Coarse literals name calendar periods; full-resolution literals are exact.
    #[test]
    fn literals_name_periods_by_precision() -> Result<(), Box<dyn std::error::Error>> {
        let micros = DataType::Timestamp(TimeUnit::Microsecond, None);
        assert_eq!(
            temporal_match(&micros, "2024-02")?,
            TemporalMatch::Period {
                start: at("2024-02-01 00:00:00")?,
                end: Some(at("2024-03-01 00:00:00")?)
            }
        );
        assert_eq!(
            temporal_match(&micros, "2024-12-31T23:59")?,
            TemporalMatch::Period {
                start: at("2024-12-31 23:59:00")?,
                end: Some(at("2025-01-01 00:00:00")?)
            }
        );
        assert_eq!(
            temporal_match(&micros, "2024-01-01 10:00:00.5")?,
            TemporalMatch::Exact(at("2024-01-01 10:00:00.5")?)
        );
        assert_eq!(
            temporal_match(
                &DataType::Timestamp(TimeUnit::Second, None),
                "2024-01-01 10:00:00"
            )?,
            TemporalMatch::Exact(at("2024-01-01 10:00:00")?)
        );
        // The last representable year has no following period start.
        assert_eq!(
            temporal_match(&DataType::Date32, "9999")?,
            TemporalMatch::Period {
                start: TemporalPoint::Date(NaiveDate::from_ymd_opt(9999, 1, 1).ok_or("date")?),
                end: None
            }
        );
        let late = NaiveTime::from_hms_opt(23, 59, 0).ok_or("time")?;
        assert_eq!(
            temporal_match(&DataType::Time64(TimeUnit::Microsecond), "23:59")?,
            TemporalMatch::Period {
                start: TemporalPoint::Time(late),
                end: None
            }
        );
        Ok(())
    }

    /// Zoned literals without an offset use the column zone; explicit offsets convert.
    #[test]
    fn zoned_literals_use_column_or_written_offset() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            timestamp("2024-01-01 08:00+08:00", &zoned())?,
            "2024-01-01T00:00Z"
        );
        assert_eq!(timestamp("2024-01-01 08:00", &zoned())?, "2024-01-01T08:00");
        assert_eq!(
            temporal_match(&zoned(), "2024-01-01T08:00+08:00")?,
            temporal_match(&zoned(), "2024-01-01T00:00")?
        );
        let shanghai = DataType::Timestamp(TimeUnit::Microsecond, Some("+08:00".into()));
        assert_eq!(
            temporal_match(&shanghai, "2024-01-02")?,
            TemporalMatch::Period {
                start: at("2024-01-01 16:00:00")?,
                end: Some(at("2024-01-02 16:00:00")?)
            }
        );
        let named = DataType::Timestamp(TimeUnit::Microsecond, Some("Asia/Shanghai".into()));
        assert!(timestamp("2024-01-02", &named).is_err());
        assert!(timestamp("2024-01-02T00:00Z", &named).is_ok());
        Ok(())
    }

    /// Period comparisons follow calendar intuition at both boundaries.
    #[test]
    fn period_operators_cover_whole_periods() -> Result<(), Box<dyn std::error::Error>> {
        let day = temporal_match(
            &DataType::Timestamp(TimeUnit::Microsecond, None),
            "2024-01-31",
        )?;
        let inside = at("2024-01-31 23:59:59.999999")?;
        let next = at("2024-02-01 00:00:00")?;
        let before = at("2024-01-30 23:59:59")?;
        for (op, inside_expected, next_expected, before_expected) in [
            (CompareOp::Equals, true, false, false),
            (CompareOp::NotEquals, false, true, true),
            (CompareOp::GreaterThan, false, true, false),
            (CompareOp::GreaterThanOrEqual, true, true, false),
            (CompareOp::LessThan, false, false, true),
            (CompareOp::LessThanOrEqual, true, false, true),
        ] {
            assert_eq!(day.matches(op, inside)?, inside_expected, "{op:?}");
            assert_eq!(day.matches(op, next)?, next_expected, "{op:?}");
            assert_eq!(day.matches(op, before)?, before_expected, "{op:?}");
        }
        assert!(day.matches(CompareOp::Contains, inside).is_err());
        Ok(())
    }

    /// Syntax, calendar, unit and offset mistakes are rejected.
    #[test]
    fn rejects_invalid_temporal_literals() {
        let micros = DataType::Timestamp(TimeUnit::Microsecond, None);
        let millis_time = DataType::Time32(TimeUnit::Millisecond);
        for text in [
            "2024-1",
            "24",
            "2024-02-30",
            "2024-01 10:00",
            "2024-01-01T10",
            "2024-01-01T10:00Z",
            "2024-01-01T10:00:00.1234567",
        ] {
            assert!(timestamp(text, &micros).is_err(), "{text}");
        }
        for text in ["24:00", "10:60", "10:00:00.0001", "1:00", "10:00.5"] {
            assert!(time(text, &millis_time).is_err(), "{text}");
        }
        assert!(timestamp("2024-01-01T00:00:00.0000001Z", &zoned()).is_err());
        assert!(date("0000").is_err());
    }
}
