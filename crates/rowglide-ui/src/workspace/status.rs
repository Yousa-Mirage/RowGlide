//! Query and file status retained across tab and language switches.

use super::{sql, state::PageSummary};
use crate::i18n::{brief, query_error, tr_string};
use rowglide_core::{QueryError, ResultSnapshot};
use std::{
    fmt,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

/// Data behind a status message. Formatting always uses the current interface language.
#[derive(Clone)]
pub(super) enum Status {
    /// Parameterless message identified by its translation key.
    Message(&'static str),
    /// Completed page and its measured query time.
    Browse(PageSummary, Duration),
    /// SQL progress or terminal state, without retaining result batches.
    Sql(ResultSnapshot),
    /// Backend or validation error, retaining its diagnostic source.
    Error(Rc<QueryError>),
    /// An unsuccessful Browse request left the previous result visible.
    Previous(Box<Status>),
    /// Failure to close a source.
    Close(Rc<QueryError>),
    /// Native file picker diagnostic.
    Picker(String),
    /// Paths and backend errors from a partially or completely unsuccessful open.
    /// Displayed as `name: reason` pairs, each reason shortened to its first line.
    Open(Rc<Vec<(PathBuf, QueryError)>>),
}

impl fmt::Display for Status {
    /// Translate application messages while preserving raw backend diagnostics.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(key) => f.write_str(&tr_string!(*key)),
            Self::Browse(page, elapsed) => write!(
                f,
                "{} · {}",
                page.label(&rust_i18n::locale()),
                duration(*elapsed)
            ),
            Self::Sql(snapshot) => f.write_str(&sql::status(snapshot)),
            Self::Error(error) => f.write_str(&query_error(error)),
            Self::Previous(status) => f.write_str(&tr_string!("filters.previous", error = status)),
            Self::Close(error) => {
                f.write_str(&tr_string!("errors.close_file", error = query_error(error)))
            }
            Self::Picker(error) => f.write_str(&tr_string!("errors.picker", error = error)),
            Self::Open(errors) => {
                for (index, (path, error)) in errors.iter().enumerate() {
                    if index > 0 {
                        f.write_str("; ")?;
                    }
                    f.write_str(&failure_line(path, error))?;
                }
                Ok(())
            }
        }
    }
}

/// Format a measured query time: whole milliseconds below one second, otherwise
/// seconds with two decimals so long SQL runs stay readable.
pub(super) fn duration(elapsed: Duration) -> String {
    if elapsed < Duration::from_secs(1) {
        format!("{:.0} ms", elapsed.as_secs_f64() * 1000.)
    } else {
        format!("{:.2} s", elapsed.as_secs_f64())
    }
}

/// Most failed files listed individually in one open-failure notification.
const LISTED_FAILURES: usize = 5;

/// Name a file by its final path component, falling back to the whole path.
pub(super) fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Format one failed file as `name: reason`, keeping only the reason's first line.
fn failure_line(path: &Path, error: &QueryError) -> String {
    format!("{}: {}", file_name(path), brief(&query_error(error)))
}

/// Build the localized title and body of the notification for unsuccessful opens.
///
/// A single failure names the file in the title and explains the reason in the body.
/// Several failures are counted in the title and listed as `name: reason` lines, at most
/// [`LISTED_FAILURES`] of them followed by a count of the rest. `errors` must not be empty.
pub(super) fn open_failure(errors: &[(PathBuf, QueryError)]) -> (String, String) {
    if let [(path, error)] = errors {
        return (
            tr_string!("errors.open_one", name = file_name(path)),
            brief(&query_error(error)),
        );
    }
    let mut lines = errors
        .iter()
        .take(LISTED_FAILURES)
        .map(|(path, error)| failure_line(path, error))
        .collect::<Vec<_>>();
    if errors.len() > LISTED_FAILURES {
        lines.push(tr_string!(
            "errors.open_more",
            count = errors.len() - LISTED_FAILURES
        ));
    }
    (
        tr_string!("errors.open_many", count = errors.len()),
        lines.join("\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::{LISTED_FAILURES, Status, duration, open_failure};
    use crate::i18n::{brief, query_error, tr_string};
    use rowglide_core::QueryError;
    use std::{path::PathBuf, rc::Rc, time::Duration};

    /// Short times stay in milliseconds; a second or more switches to seconds.
    #[test]
    fn duration_switches_units_at_one_second() {
        assert_eq!(duration(Duration::from_micros(381_400)), "381 ms");
        assert_eq!(duration(Duration::from_millis(999)), "999 ms");
        assert_eq!(duration(Duration::from_millis(1000)), "1.00 s");
        assert_eq!(duration(Duration::from_millis(83_456)), "83.46 s");
    }

    /// Build a multi-line engine-style failure whose context must not reach notifications.
    fn failure(reason: &str) -> QueryError {
        QueryError::internal(format!("{reason}\nLINE 1: CREATE TEMP VIEW current_file"))
    }

    /// Open failures name files, not paths, drop engine context and cap the listed files.
    #[test]
    fn open_failure_names_files_and_limits_list() {
        let (title, body) = open_failure(&[(
            PathBuf::from("/data/deep/one.parquet"),
            failure("bad footer"),
        )]);
        assert_eq!(title, tr_string!("errors.open_one", name = "one.parquet"));
        assert_eq!(body, brief(&query_error(&failure("bad footer"))));
        assert!(!body.contains("LINE 1"));

        let many = (0..7)
            .map(|index| (PathBuf::from(format!("/data/{index}.csv")), failure("bad")))
            .collect::<Vec<_>>();
        let (title, body) = open_failure(&many);
        assert_eq!(title, tr_string!("errors.open_many", count = 7));
        let lines = body.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), LISTED_FAILURES + 1);
        assert!(lines[0].starts_with("0.csv: "));
        assert_eq!(
            lines[LISTED_FAILURES],
            tr_string!("errors.open_more", count = 2)
        );
        let status = Status::Open(Rc::new(many)).to_string();
        assert_eq!(status.split("; ").count(), 7);
        assert!(!status.contains("/data/") && !status.contains("LINE 1"));
    }
}
