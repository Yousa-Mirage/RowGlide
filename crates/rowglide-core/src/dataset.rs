//! Engine-independent enumeration of folder-based Parquet datasets.
//!
//! A dataset folder holds Parquet part files written by tools such as Spark, Hive,
//! DuckDB or Polars, optionally below `key=value` Hive partition folders. Enumeration
//! validates the layout and returns a sorted snapshot of the parts; it never guesses
//! whether unrelated files belong together. Schema checks need the query engine and
//! live in the backend.

use crate::{Cancellation, DatasetError, LimitError, QueryError};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Most Parquet part files accepted in one dataset folder.
pub const MAX_DATASET_PARTS: usize = 10_000;

/// Dataset facts exposed with a registered folder source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatasetSummary {
    /// Number of Parquet part files read as one source.
    pub parts: usize,
    /// Hive partition keys in folder order; empty for an unpartitioned dataset.
    /// The engine appends these as columns after the part files' own columns.
    pub partitions: Vec<String>,
}

/// Validated snapshot of a dataset folder's parts, taken when it was opened.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Parts {
    /// Canonical dataset folder; part paths are reported relative to it.
    pub(crate) root: PathBuf,
    /// Absolute part files in lexicographic path order; never empty.
    pub(crate) files: Vec<PathBuf>,
    /// Every folder walked, root first. Their modification times reveal added or
    /// removed entries without enumerating the folder again.
    pub(crate) directories: Vec<PathBuf>,
    /// Hive partition keys shared by every part, in folder order.
    pub(crate) partitions: Vec<String>,
}

impl Parts {
    /// Express `path` relative to the dataset folder, or unchanged when outside it.
    pub(crate) fn relative(&self, path: &Path) -> PathBuf {
        path.strip_prefix(&self.root)
            .map_or_else(|_| path.to_owned(), Path::to_path_buf)
    }

    /// Summarize the snapshot for `Source::dataset`.
    pub(crate) fn summary(&self) -> DatasetSummary {
        DatasetSummary {
            parts: self.files.len(),
            partitions: self.partitions.clone(),
        }
    }
}

/// Total bytes of the Parquet parts below `folder`, or `None` when it is not a valid
/// dataset folder (the subsequent open then reports the actual error).
///
/// Enumerates with the same rules as opening, so ignored files do not count. Blocks on
/// filesystem I/O; call it off the GUI thread.
pub fn dataset_bytes(folder: &Path) -> Option<u64> {
    let root = folder.canonicalize().ok()?;
    let parts = enumerate(&root, &Cancellation::default()).ok()?;
    parts
        .files
        .iter()
        .map(|file| fs::metadata(file).map(|metadata| metadata.len()).ok())
        .sum()
}

/// Whether a file or folder name is skipped: hidden (`.`) or marker/metadata (`_`)
/// entries such as `_SUCCESS`, `_metadata`, `.crc` checksums and `_temporary/`.
fn skipped(name: &str) -> bool {
    name.starts_with('.') || name.starts_with('_')
}

/// Whether a file name has a Parquet extension (`.parquet` or `.pq`, any case).
fn is_parquet(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("parquet") || extension.eq_ignore_ascii_case("pq")
        })
}

/// Return the Hive key of a `key=value` folder name, or `None` for other names.
fn partition_key(name: &str) -> Option<&str> {
    name.split_once('=')
        .map(|(key, _)| key)
        .filter(|key| !key.is_empty())
}

/// Reject table formats whose part files must not be read directly.
fn reject_table_formats(root: &Path) -> Result<(), QueryError> {
    if root.join("_delta_log").is_dir() {
        return Err(DatasetError::DeltaTable.into());
    }
    let metadata = root.join("metadata");
    if metadata.is_dir() {
        let iceberg = fs::read_dir(&metadata)
            .map_err(|error| part_error(root, &metadata, error))?
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.ends_with(".metadata.json"))
            });
        if iceberg {
            return Err(DatasetError::IcebergTable.into());
        }
    }
    Ok(())
}

/// Attribute an I/O failure to the folder or file it occurred in.
fn part_error(root: &Path, path: &Path, error: io::Error) -> QueryError {
    let part = path
        .strip_prefix(root)
        .map_or_else(|_| path.to_owned(), Path::to_path_buf);
    let problem = match error.kind() {
        io::ErrorKind::NotFound => Some(crate::FileProblem::NotFound),
        io::ErrorKind::PermissionDenied => Some(crate::FileProblem::PermissionDenied),
        _ => None,
    };
    let source = match problem {
        Some(problem) => QueryError::Unreadable {
            problem,
            source: Box::new(error),
        },
        None => QueryError::Io(error),
    };
    DatasetError::Part {
        part,
        source: Box::new(source),
    }
    .into()
}

/// Enumerate and validate the Parquet parts below the canonical folder `root`.
///
/// Walks recursively without following symlinked folders. Hidden and `_`-prefixed
/// entries are skipped and files without a Parquet extension (including CSV) are
/// ignored. Only `key=value` subfolders are entered; any other subfolder, parts at
/// different partition depths or keys, Delta/Iceberg tables, an empty result or more
/// than `MAX_DATASET_PARTS` parts is an error. Checks `cancel` once per folder.
/// Blocks on filesystem I/O; call it off the GUI thread.
pub(crate) fn enumerate(root: &Path, cancel: &Cancellation) -> Result<Parts, QueryError> {
    reject_table_formats(root)?;
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        cancel.check()?;
        let entries =
            fs::read_dir(&directory).map_err(|error| part_error(root, &directory, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| part_error(root, &directory, error))?;
            let path = entry.path();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                // Non-UTF-8 names cannot be passed to the engine; only parts matter.
                if is_parquet(&path) {
                    return Err(crate::RequestError::NonUtf8Path.into());
                }
                continue;
            };
            if skipped(name) {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|error| part_error(root, &path, error))?;
            let is_directory = if kind.is_symlink() {
                // Follow symlinked files, but never symlinked folders (no cycles).
                let target = fs::metadata(&path).map_err(|error| part_error(root, &path, error))?;
                if target.is_dir() {
                    return Err(DatasetError::UnsupportedDirectory(
                        path.strip_prefix(root).unwrap_or(&path).to_owned(),
                    )
                    .into());
                }
                false
            } else {
                kind.is_dir()
            };
            if is_directory {
                if partition_key(name).is_none() {
                    return Err(DatasetError::UnsupportedDirectory(
                        path.strip_prefix(root).unwrap_or(&path).to_owned(),
                    )
                    .into());
                }
                pending.push(path);
            } else if is_parquet(&path) {
                if files.len() == MAX_DATASET_PARTS {
                    return Err(LimitError::DatasetParts {
                        parts: MAX_DATASET_PARTS,
                    }
                    .into());
                }
                files.push(path);
            }
        }
        directories.push(directory);
    }
    if files.is_empty() {
        return Err(DatasetError::NoParquetFiles.into());
    }
    files.sort();
    directories.sort();
    let keys = |file: &Path| -> Vec<String> {
        file.parent()
            .and_then(|parent| parent.strip_prefix(root).ok())
            .map(|relative| {
                relative
                    .iter()
                    .filter_map(|component| component.to_str())
                    .filter_map(partition_key)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let partitions = keys(&files[0]);
    if let Some(file) = files.iter().find(|file| keys(file) != partitions) {
        return Err(DatasetError::InconsistentPartitions(
            file.strip_prefix(root).unwrap_or(file).to_owned(),
        )
        .into());
    }
    Ok(Parts {
        root: root.to_owned(),
        files,
        directories,
        partitions,
    })
}

#[cfg(test)]
mod tests {
    use super::{MAX_DATASET_PARTS, enumerate};
    use crate::{Cancellation, DatasetError, LimitError, QueryError};
    use std::{error::Error, fs, path::Path};

    /// Create `relative` below `root` with placeholder content, creating its folders.
    fn touch(root: &Path, relative: &str) -> std::io::Result<()> {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, "x")
    }

    /// Enumerate a temporary folder, canonicalized like the backend does.
    fn parts(root: &Path) -> Result<super::Parts, QueryError> {
        enumerate(&root.canonicalize()?, &Cancellation::default())
    }

    /// Parts are sorted, markers and other formats ignored and Hive keys recorded.
    #[test]
    fn partitioned_parts_are_sorted_and_filtered() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        for file in [
            "year=2024/month=2/part-1.parquet",
            "year=2024/month=1/part-0.PQ",
            "year=2023/month=12/part-0.parquet",
            "year=2023/month=12/.part-0.parquet.crc",
            "year=2023/_temporary/part-9.parquet",
            "_SUCCESS",
            "notes.csv",
            "README.md",
        ] {
            touch(temp.path(), file)?;
        }
        let parts = parts(temp.path())?;
        let relative = parts
            .files
            .iter()
            .map(|file| parts.relative(file))
            .collect::<Vec<_>>();
        assert_eq!(
            relative,
            [
                Path::new("year=2023/month=12/part-0.parquet"),
                Path::new("year=2024/month=1/part-0.PQ"),
                Path::new("year=2024/month=2/part-1.parquet"),
            ]
        );
        assert_eq!(parts.partitions, ["year", "month"]);
        assert_eq!(parts.directories.len(), 6);
        assert_eq!(parts.directories[0], parts.root);
        Ok(())
    }

    /// Layouts that are not one dataset are rejected with the offending relative path.
    #[test]
    fn ambiguous_layouts_are_rejected() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        touch(temp.path(), "sales/part-0.parquet")?;
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Dataset(DatasetError::UnsupportedDirectory(path))) if path == Path::new("sales")
        ));

        let temp = tempfile::tempdir()?;
        touch(temp.path(), "part-0.parquet")?;
        touch(temp.path(), "year=2024/part-1.parquet")?;
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Dataset(DatasetError::InconsistentPartitions(path)))
                if path == Path::new("year=2024/part-1.parquet")
        ));

        let temp = tempfile::tempdir()?;
        touch(temp.path(), "a.csv")?;
        touch(temp.path(), "_SUCCESS")?;
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Dataset(DatasetError::NoParquetFiles))
        ));

        let temp = tempfile::tempdir()?;
        touch(temp.path(), "_delta_log/00000.json")?;
        touch(temp.path(), "part-0.parquet")?;
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Dataset(DatasetError::DeltaTable))
        ));

        let temp = tempfile::tempdir()?;
        touch(temp.path(), "metadata/v1.metadata.json")?;
        touch(temp.path(), "data/part-0.parquet")?;
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Dataset(DatasetError::IcebergTable))
        ));
        Ok(())
    }

    /// Symlinked folders are never followed, so link cycles cannot hang enumeration.
    #[cfg(unix)]
    #[test]
    fn symlinked_folders_are_rejected() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        touch(temp.path(), "year=2024/part-0.parquet")?;
        std::os::unix::fs::symlink(temp.path(), temp.path().join("year=2025"))?;
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Dataset(DatasetError::UnsupportedDirectory(path))) if path == Path::new("year=2025")
        ));
        Ok(())
    }

    /// More parts than the limit fail explicitly instead of being truncated.
    #[test]
    fn part_limit_is_enforced() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        for index in 0..=MAX_DATASET_PARTS {
            fs::write(temp.path().join(format!("part-{index:05}.parquet")), "")?;
        }
        assert!(matches!(
            parts(temp.path()),
            Err(QueryError::Limit(LimitError::DatasetParts { parts })) if parts == MAX_DATASET_PARTS
        ));
        Ok(())
    }

    /// A cancelled token stops enumeration before any folder is read.
    #[test]
    fn cancellation_stops_enumeration() -> Result<(), Box<dyn Error>> {
        let temp = tempfile::tempdir()?;
        touch(temp.path(), "part-0.parquet")?;
        let cancel = Cancellation::default();
        cancel.cancel();
        assert!(matches!(
            enumerate(&temp.path().canonicalize()?, &cancel),
            Err(QueryError::Cancelled)
        ));
        Ok(())
    }
}
