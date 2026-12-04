//! Lightweight file fingerprints; no hashing, watchers or retained file handles.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Portable size/time fingerprint, with file identity on Unix to detect replacements.
/// This cannot detect edits that preserve all observed metadata; it is not snapshot isolation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileStamp {
    /// Logical file length in bytes.
    size: u64,
    /// Last modification timestamp, at the filesystem's available precision.
    modified: SystemTime,
    /// Device and inode identify atomic replacements even when size/time are preserved.
    #[cfg(unix)]
    identity: (u64, u64),
}

impl FileStamp {
    /// Read one regular file's metadata, propagating missing files and unsupported timestamps.
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::other("Source is no longer a regular file"));
        }
        Self::from_metadata(&metadata)
    }

    /// Read one folder's metadata; its modification time changes when entries are added,
    /// removed or renamed directly inside it.
    fn directory(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_dir() {
            return Err(io::Error::other("Dataset folder is no longer a folder"));
        }
        Self::from_metadata(&metadata)
    }

    /// Capture size, modification time and (on Unix) identity from `metadata`.
    fn from_metadata(metadata: &fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            },
        })
    }
}

/// Fingerprint of every file a source reads and, for datasets, every walked folder.
///
/// A dataset's folder times reveal added or removed parts without enumerating again.
/// Any change to a folder's entries counts, including ignored files such as `_SUCCESS`,
/// so the check errs towards reporting a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SourceStamp {
    /// Stamps of the read files, in the source's file order.
    files: Vec<FileStamp>,
    /// Stamps of the walked dataset folders; empty for a single file.
    directories: Vec<FileStamp>,
}

impl SourceStamp {
    /// Stat every file and folder; fails when any is missing or changed kind.
    pub(super) fn read(files: &[PathBuf], directories: &[PathBuf]) -> io::Result<Self> {
        Ok(Self {
            files: files
                .iter()
                .map(|file| FileStamp::read(file))
                .collect::<io::Result<_>>()?,
            directories: directories
                .iter()
                .map(|directory| FileStamp::directory(directory))
                .collect::<io::Result<_>>()?,
        })
    }
}
