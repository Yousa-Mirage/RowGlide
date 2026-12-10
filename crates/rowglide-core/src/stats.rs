//! Summary statistics of one result column: counts, range, most common values and a
//! histogram.
//!
//! Backends compute these over the complete query result rather than over loaded
//! pages. Values keep their Arrow type so presentation can format them like table cells.

use crate::{FilterKind, filter_kind};
use arrow_array::ArrayRef;
use arrow_schema::DataType;

/// Most common values a statistics request reports.
pub const TOP_VALUES: usize = 10;

/// Most bins a histogram has; integer columns spanning fewer values get one bin each.
pub const HISTOGRAM_BINS: usize = 20;

/// Statistics of one column over a complete Browse or SQL result.
#[derive(Clone, Debug)]
pub struct ColumnStats {
    /// Arrow type of the column as the engine returned it.
    pub data_type: DataType,
    /// Rows in the result, including nulls.
    pub rows: u64,
    /// Rows whose value is null.
    pub nulls: u64,
    /// Distinct non-null values; NaN counts as one value.
    pub distinct: u64,
    /// NaN and infinite values of floating-point columns, which `range` and `histogram`
    /// leave out; 0 for other types.
    pub non_finite: u64,
    /// Smallest and largest value of numeric and temporal columns, each a one-row array
    /// of `data_type`; `None` for other types and when no (finite) value exists.
    pub range: Option<(ArrayRef, ArrayRef)>,
    /// Up to `TOP_VALUES` most common non-null values, most frequent first and equal
    /// counts in ascending value order.
    pub top: Vec<TopValue>,
    /// Distribution of finite values of numeric columns; `None` for other types and
    /// when no finite value exists.
    pub histogram: Option<Histogram>,
}

/// One of the most common values of a column.
#[derive(Clone, Debug)]
pub struct TopValue {
    /// The value as a one-row array of the column's type.
    pub value: ArrayRef,
    /// Rows holding the value.
    pub count: u64,
}

/// Equal-width distribution of a numeric column's finite values.
#[derive(Clone, Debug, PartialEq)]
pub struct Histogram {
    /// Whether bins cover whole integers, so `Bin::end` is the last integer included
    /// rather than the exclusive upper edge.
    pub integers: bool,
    /// Bins in ascending order; every finite value falls in exactly one.
    pub bins: Vec<Bin>,
}

/// One histogram bin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bin {
    /// Lower edge, included.
    pub start: f64,
    /// Upper edge: exclusive except for the last bin of a floating histogram, whose
    /// edge is the column maximum; for integer bins the last integer included.
    pub end: f64,
    /// Values within the bin.
    pub count: u64,
}

/// How a statistics request treats a column, from its Arrow type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatsKind {
    /// Integers and scale-0 decimals: range and integer-aligned histogram.
    Integer,
    /// Floating-point and fractional decimals: finite range and equal-width histogram.
    Fractional {
        /// Whether the type has NaN and infinities that range and histogram exclude.
        float: bool,
    },
    /// Dates, timestamps and times: range only.
    Temporal,
    /// Everything else: counts and top values only.
    Other,
}

impl StatsKind {
    /// Classify `data_type`; dictionary-encoded values classify as their value type.
    pub(crate) fn of(data_type: &DataType) -> Self {
        match filter_kind(data_type) {
            Some(FilterKind::Integer | FilterKind::Unsigned) => Self::Integer,
            Some(FilterKind::Float) => Self::Fractional { float: true },
            Some(FilterKind::Decimal) => match crate::filter_data_type(data_type) {
                DataType::Decimal32(_, 0)
                | DataType::Decimal64(_, 0)
                | DataType::Decimal128(_, 0)
                | DataType::Decimal256(_, 0) => Self::Integer,
                _ => Self::Fractional { float: false },
            },
            Some(FilterKind::Date | FilterKind::Timestamp | FilterKind::Time) => Self::Temporal,
            Some(FilterKind::Text | FilterKind::Boolean) | None => Self::Other,
        }
    }

    /// Whether the column has a histogram.
    pub(crate) fn numeric(self) -> bool {
        matches!(self, Self::Integer | Self::Fractional { .. })
    }
}

/// Bin layout for finite values between `low` and `high`, chosen before counting.
///
/// Values map to bin `floor((value / 2 - half_start) / half_width)`, clamped to the
/// last bin; working with halves keeps every intermediate finite even when the range
/// spans most of the `f64` domain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BinPlan {
    /// Half of the first bin's lower edge.
    pub(crate) half_start: f64,
    /// Half of the bin width; always positive.
    pub(crate) half_width: f64,
    /// Number of bins, at least 1.
    pub(crate) bins: usize,
    /// Whether bins hold whole integers.
    pub(crate) integers: bool,
}

impl BinPlan {
    /// Plan bins for values in `low..=high`, both finite with `low <= high`.
    ///
    /// Integer columns get one bin per value when they span at most `HISTOGRAM_BINS`
    /// values, otherwise integer-wide bins so no bin straddles part of an integer.
    /// Fractional columns get `HISTOGRAM_BINS` equal bins, or one bin when all values
    /// are equal.
    pub(crate) fn new(low: f64, high: f64, integers: bool) -> Self {
        let half_span = high / 2.0 - low / 2.0;
        let (half_width, bins) = if integers {
            // Spans beyond 2^53 lose integer precision; bins stay approximately even.
            let values = half_span * 2.0 + 1.0;
            let width = (values / HISTOGRAM_BINS as f64).ceil().max(1.0);
            let bins = (values / width).ceil();
            (width / 2.0, bins_count(bins))
        } else if half_span > 0.0 {
            (half_span / HISTOGRAM_BINS as f64, HISTOGRAM_BINS)
        } else {
            (0.5, 1)
        };
        Self {
            half_start: low / 2.0,
            half_width,
            bins,
            integers,
        }
    }

    /// Turn per-bin counts (indexed by bin, missing bins empty) into a histogram whose
    /// last floating bin ends at `high`.
    pub(crate) fn histogram(&self, counts: &[(usize, u64)], high: f64) -> Histogram {
        let mut totals = vec![0_u64; self.bins];
        for &(bin, count) in counts {
            if let Some(total) = totals.get_mut(bin) {
                *total += count;
            }
        }
        let edge = |bin: usize| 2.0 * (self.half_start + bin as f64 * self.half_width);
        let bins = totals
            .into_iter()
            .enumerate()
            .map(|(bin, count)| {
                let start = edge(bin);
                let end = if self.integers {
                    (edge(bin + 1) - 1.0).min(high)
                } else if bin + 1 == self.bins {
                    high
                } else {
                    edge(bin + 1)
                };
                Bin { start, end, count }
            })
            .collect();
        Histogram {
            integers: self.integers,
            bins,
        }
    }
}

/// Convert a planned bin count, at most `HISTOGRAM_BINS + 1`, to `usize`.
fn bins_count(bins: f64) -> usize {
    (1..=HISTOGRAM_BINS)
        .find(|&count| count as f64 >= bins)
        .unwrap_or(HISTOGRAM_BINS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small integer ranges get one bin per value; wide ones get integer-wide bins.
    #[test]
    fn integer_bins_align_to_values() {
        let small = BinPlan::new(1.0, 6.0, true);
        assert_eq!((small.bins, small.half_width * 2.0), (6, 1.0));
        let histogram = small.histogram(&[(0, 2), (5, 1)], 6.0);
        assert_eq!(
            histogram.bins.first(),
            Some(&Bin {
                start: 1.0,
                end: 1.0,
                count: 2
            })
        );
        assert_eq!(
            histogram.bins.last(),
            Some(&Bin {
                start: 6.0,
                end: 6.0,
                count: 1
            })
        );
        let wide = BinPlan::new(0.0, 99.0, true);
        assert_eq!((wide.bins, wide.half_width * 2.0), (20, 5.0));
        let histogram = wide.histogram(&[], 99.0);
        assert_eq!(
            histogram.bins.last().map(|bin| (bin.start, bin.end)),
            Some((95.0, 99.0))
        );
        // 101 values in bins of 6 need 17 bins, the last one partly empty.
        let uneven = BinPlan::new(0.0, 100.0, true);
        assert_eq!((uneven.bins, uneven.half_width * 2.0), (17, 6.0));
        assert_eq!(
            uneven.histogram(&[], 100.0).bins.last().map(|bin| bin.end),
            Some(100.0)
        );
    }

    /// Fractional bins split the range evenly and end at the maximum; a constant
    /// column has one bin; extreme ranges stay finite.
    #[test]
    fn fractional_bins_cover_the_range() {
        let plan = BinPlan::new(-1.0, 1.0, false);
        assert_eq!(plan.bins, HISTOGRAM_BINS);
        let histogram = plan.histogram(&[(19, 3)], 1.0);
        assert_eq!(histogram.bins.first().map(|bin| bin.start), Some(-1.0));
        assert!(
            histogram
                .bins
                .last()
                .is_some_and(|bin| bin.end == 1.0 && bin.count == 3)
        );
        let constant = BinPlan::new(2.5, 2.5, false);
        assert_eq!(constant.bins, 1);
        assert!(constant.half_width > 0.0);
        let extreme = BinPlan::new(-f64::MAX, f64::MAX, false);
        assert!(extreme.half_width.is_finite() && extreme.half_width > 0.0);
        let histogram = extreme.histogram(&[], f64::MAX);
        assert!(histogram.bins.iter().all(|bin| bin.start.is_finite()));
    }

    /// Kinds follow the Arrow type, with scale-0 decimals treated as integers.
    #[test]
    fn kinds_follow_types() {
        assert_eq!(StatsKind::of(&DataType::UInt64), StatsKind::Integer);
        assert_eq!(
            StatsKind::of(&DataType::Decimal128(38, 0)),
            StatsKind::Integer
        );
        assert_eq!(
            StatsKind::of(&DataType::Decimal128(10, 2)),
            StatsKind::Fractional { float: false }
        );
        assert_eq!(
            StatsKind::of(&DataType::Float32),
            StatsKind::Fractional { float: true }
        );
        assert_eq!(StatsKind::of(&DataType::Date32), StatsKind::Temporal);
        assert_eq!(StatsKind::of(&DataType::Utf8), StatsKind::Other);
        assert!(!StatsKind::of(&DataType::Boolean).numeric());
    }
}
