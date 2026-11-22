//! Query and file status retained across tab and language switches.

use super::{sql, state::PageSummary};
use crate::i18n::{query_error, tr_string};
use rowglide_core::{QueryError, ResultSnapshot};
use std::{fmt, path::PathBuf, rc::Rc, time::Duration};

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
    Open(Rc<Vec<(PathBuf, QueryError)>>),
}

impl fmt::Display for Status {
    /// Translate application messages while preserving raw backend diagnostics.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(key) => f.write_str(&tr_string!(*key)),
            Self::Browse(page, elapsed) => write!(
                f,
                "{} · {:.0} ms",
                page.label(&rust_i18n::locale()),
                elapsed.as_secs_f64() * 1000.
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
                    write!(f, "{}: {}", path.display(), query_error(error))?;
                }
                Ok(())
            }
        }
    }
}
