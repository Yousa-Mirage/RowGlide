//! Staging a downloaded release next to the installed program and swapping it in.
//!
//! Everything happens in the folder that holds the program (the executable on Windows
//! and Linux, the `.app` bundle on macOS), so the final swap is two renames on one
//! volume: the installed program is moved aside to `.rowglide-old-<id>`, then the
//! staged one takes its name. Windows allows renaming a running executable and Unix
//! keeps a running program's files alive, so the running copy keeps working until it
//! exits; the moved-aside copy is removed at the next start.
//!
//! Staging files are named `.rowglide-update-<id>.*` and claimed by an exclusively
//! locked `.rowglide-update-<id>.lock`, so cleanup at startup removes only files
//! whose lock nobody holds, never those of another running instance.

use super::{StagedUpdate, Unsupported, UpdateError, Version};
use crate::Cancellation;
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

/// Name prefix of staging files and folders next to the program.
const STAGING_PREFIX: &str = ".rowglide-update-";

/// Name prefix of a replaced program, kept until the next start.
const OLD_PREFIX: &str = ".rowglide-old-";

/// Suffix of the lock file claiming a staging area.
const LOCK_SUFFIX: &str = ".lock";

/// Name of the program inside the Linux archive and the macOS bundle.
const PROGRAM_NAME: &str = "rowglide";

/// Largest program extracted from an archive.
const MAX_PROGRAM_BYTES: u64 = 1 << 30;

/// Where the running program is installed, which decides what an update replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Installation {
    /// A single executable file (Windows `.exe`, Linux binary), replaced in place.
    Executable(PathBuf),
    /// A macOS `.app` bundle, replaced as a whole so its code signature stays intact.
    Bundle(PathBuf),
}

impl Installation {
    /// Locate the running program from its resolved executable path.
    ///
    /// # Errors
    ///
    /// Returns `UnknownLocation` when the path cannot be resolved, and on macOS
    /// `Translocated` or `NotBundled` (see `Unsupported`).
    pub(super) fn current() -> Result<Self, Unsupported> {
        let executable = std::env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|_| Unsupported::UnknownLocation)?;
        Self::from_executable(&executable, cfg!(target_os = "macos"))
    }

    /// The installation running `executable`: on macOS (`macos`) the enclosing
    /// `<name>.app` of `<name>.app/Contents/MacOS/<program>`, elsewhere the file itself.
    fn from_executable(executable: &Path, macos: bool) -> Result<Self, Unsupported> {
        if !macos {
            return Ok(Self::Executable(executable.to_path_buf()));
        }
        if executable
            .components()
            .any(|component| component.as_os_str() == "AppTranslocation")
        {
            return Err(Unsupported::Translocated);
        }
        let folder = executable.parent().ok_or(Unsupported::NotBundled)?;
        let contents = folder.parent().ok_or(Unsupported::NotBundled)?;
        let bundle = contents.parent().ok_or(Unsupported::NotBundled)?;
        let bundled = folder.file_name() == Some(OsStr::new("MacOS"))
            && contents.file_name() == Some(OsStr::new("Contents"))
            && bundle
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("app"));
        if bundled {
            Ok(Self::Bundle(bundle.to_path_buf()))
        } else {
            Err(Unsupported::NotBundled)
        }
    }

    /// The executable or bundle an update replaces.
    pub(super) fn path(&self) -> &Path {
        match self {
            Self::Executable(path) | Self::Bundle(path) => path,
        }
    }
}

/// Kind of release file, recognized from its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Package {
    /// A bare executable (`.exe`), installed as downloaded.
    Executable,
    /// A gzip-compressed tar archive (`.tar.gz`) holding `rowglide`.
    Archive,
    /// A macOS disk image (`.dmg`) holding the `.app` bundle.
    DiskImage,
}

impl Package {
    /// The kind of the release file `name`, if it can be installed at all.
    fn of(name: &str) -> Option<Self> {
        if name.ends_with(".exe") {
            Some(Self::Executable)
        } else if name.ends_with(".tar.gz") {
            Some(Self::Archive)
        } else if name.ends_with(".dmg") {
            Some(Self::DiskImage)
        } else {
            None
        }
    }

    /// Whether this kind of file can replace `installation`: executables and
    /// archives replace an executable, disk images a bundle.
    fn fits(self, installation: &Installation) -> bool {
        matches!(
            (self, installation),
            (
                Self::Executable | Self::Archive,
                Installation::Executable(_)
            ) | (Self::DiskImage, Installation::Bundle(_))
        )
    }
}

/// Name of the release file for the Rust `target` triple, as the release workflow
/// publishes it: `.exe` for Windows, `.dmg` for macOS and `.tar.gz` otherwise.
pub(super) fn package_name(target: &str) -> String {
    let extension = if target.contains("windows") {
        ".exe"
    } else if target.contains("apple-darwin") {
        ".dmg"
    } else {
        ".tar.gz"
    };
    format!("rowglide-{target}{extension}")
}

/// An exclusively locked staging area next to an installation.
///
/// Dropping it removes every file of the area, then the lock file itself.
pub(super) struct Session {
    /// The installation being updated.
    installation: Installation,
    /// Kind of the release file being staged.
    package: Package,
    /// Folder holding the installation and the staging files.
    directory: PathBuf,
    /// Name shared by this area's files, `.rowglide-update-<id>`.
    stem: String,
    /// The locked lock file; deleted when dropped, after the area is cleared.
    _lock: NamedTempFile,
}

impl Session {
    /// Claim a staging area for the release file `package_name` next to
    /// `installation`.
    ///
    /// # Errors
    ///
    /// Returns `Unsupported(PackageMismatch)` when the file cannot replace the
    /// installation, `NotWritable` when the folder rejects new files, and `Io` when
    /// the lock cannot be taken.
    pub(super) fn create(
        installation: &Installation,
        package_name: &str,
    ) -> Result<Self, UpdateError> {
        let package = Package::of(package_name)
            .filter(|package| package.fits(installation))
            .ok_or(UpdateError::Unsupported(Unsupported::PackageMismatch))?;
        let directory = installation
            .path()
            .parent()
            .ok_or(UpdateError::Unsupported(Unsupported::UnknownLocation))?
            .to_path_buf();
        let lock = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .suffix(LOCK_SUFFIX)
            .tempfile_in(&directory)
            .map_err(|source| UpdateError::NotWritable {
                path: directory.clone(),
                source,
            })?;
        lock.as_file().try_lock().map_err(io::Error::from)?;
        let stem = lock
            .path()
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_suffix(LOCK_SUFFIX))
            .ok_or_else(|| io::Error::other("unexpected staging lock name"))?
            .to_owned();
        Ok(Self {
            installation: installation.clone(),
            package,
            directory,
            stem,
            _lock: lock,
        })
    }

    /// Path of this area's file with `suffix`, such as `.download`.
    fn file(&self, suffix: &str) -> PathBuf {
        self.directory.join(format!("{}{suffix}", self.stem))
    }

    /// Create the empty file the release file is downloaded into.
    ///
    /// # Errors
    ///
    /// Returns the I/O error creating it.
    pub(super) fn create_download(&self) -> Result<File, UpdateError> {
        Ok(File::create(self.file(".download"))?)
    }

    /// Turn the verified download into a staged program for `version`: rename an
    /// executable, extract `rowglide` from an archive, or copy the bundle out of a
    /// disk image. The download is removed afterwards.
    ///
    /// # Errors
    ///
    /// Returns `PackageContents` when the program is missing, `Tool` for disk-image
    /// failures, `Cancelled`, or `Io`.
    pub(super) fn finish(
        self,
        version: Version,
        cancel: &Cancellation,
    ) -> Result<Box<dyn StagedUpdate>, UpdateError> {
        let download = self.file(".download");
        let staged = match self.package {
            Package::Executable => {
                let staged = self.file(".new");
                fs::rename(&download, &staged)?;
                staged
            }
            Package::Archive => {
                let staged = self.file(".new");
                extract_program(&download, &staged)?;
                fs::remove_file(&download)?;
                staged
            }
            Package::DiskImage => {
                let staged = self.file(".app");
                copy_bundle(&download, &staged, cancel)?;
                fs::remove_file(&download)?;
                staged
            }
        };
        if self.package != Package::DiskImage {
            make_executable(&staged)?;
        }
        Ok(Box::new(Staged {
            session: self,
            staged,
            version,
        }))
    }
}

impl Drop for Session {
    /// Remove whatever this area still holds; the lock file goes with the lock.
    fn drop(&mut self) {
        let lock = format!("{}{LOCK_SUFFIX}", self.stem);
        for (name, path) in entries(&self.directory) {
            if belongs(&name, &self.stem) && name != lock {
                remove_path(&path);
            }
        }
    }
}

/// A verified program waiting in its staging area.
struct Staged {
    /// The staging area; dropping it clears what the install did not move.
    session: Session,
    /// The staged executable, or `.app` folder on macOS.
    staged: PathBuf,
    /// Version of the staged program.
    version: Version,
}

impl StagedUpdate for Staged {
    /// The staged version.
    fn version(&self) -> &Version {
        &self.version
    }

    /// Move the installed program aside, rename the staged one into its place and
    /// optionally start it; puts the original back if the second rename fails.
    fn install(self: Box<Self>, relaunch: bool) -> Result<(), UpdateError> {
        let target = self.session.installation.path();
        let id = self.session.stem.trim_start_matches(STAGING_PREFIX);
        let extension = target
            .extension()
            .and_then(OsStr::to_str)
            .map_or_else(String::new, |extension| format!(".{extension}"));
        let old = self
            .session
            .directory
            .join(format!("{OLD_PREFIX}{id}{extension}"));
        fs::rename(target, &old)?;
        if let Err(error) = fs::rename(&self.staged, target) {
            // Best effort: without the original back, the old copy is still on disk.
            let _ = fs::rename(&old, target);
            return Err(error.into());
        }
        if relaunch {
            launch(&self.session.installation)?;
        }
        Ok(())
    }
}

/// Start the newly installed program as a separate process that outlives this one.
///
/// # Errors
///
/// Returns `Io` when the executable cannot be started, or `Tool` when `open` fails
/// to launch the bundle.
fn launch(installation: &Installation) -> Result<(), UpdateError> {
    match installation {
        Installation::Executable(path) => {
            Command::new(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(())
        }
        Installation::Bundle(path) => run("open", [OsStr::new("-n"), path.as_os_str()]),
    }
}

/// Extract the `rowglide` file (at the top or one folder deep) of the gzip tar
/// `archive` to `target`.
///
/// # Errors
///
/// Returns `PackageContents` when the archive has no such file, `TooLarge` beyond
/// `MAX_PROGRAM_BYTES`, or `Io` for corrupt archives and write failures.
fn extract_program(archive: &Path, target: &Path) -> Result<(), UpdateError> {
    let reader = flate2::read::GzDecoder::new(File::open(archive)?);
    let mut archive = tar::Archive::new(reader);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        let program = entry.header().entry_type().is_file()
            && path.file_name() == Some(OsStr::new(PROGRAM_NAME))
            && path.components().count() <= 2;
        if !program {
            continue;
        }
        if entry.size() > MAX_PROGRAM_BYTES {
            return Err(UpdateError::TooLarge(MAX_PROGRAM_BYTES));
        }
        let mut file = File::create(target)?;
        io::copy(&mut entry, &mut file)?;
        file.sync_all()?;
        return Ok(());
    }
    Err(UpdateError::PackageContents)
}

/// Copy the `.app` bundle out of the disk image `image` to `target` with `ditto`,
/// mounting the image read-only at a private temporary mount point.
///
/// # Errors
///
/// Returns `Tool` when `hdiutil` or `ditto` fails, `PackageContents` when the image
/// holds no bundle with the program, `Cancelled`, or `Io`.
fn copy_bundle(image: &Path, target: &Path, cancel: &Cancellation) -> Result<(), UpdateError> {
    let mount = tempfile::Builder::new()
        .prefix("rowglide-update-mount-")
        .tempdir()?;
    run(
        "hdiutil",
        [
            OsStr::new("attach"),
            OsStr::new("-nobrowse"),
            OsStr::new("-readonly"),
            OsStr::new("-noautoopen"),
            OsStr::new("-mountpoint"),
            mount.path().as_os_str(),
            image.as_os_str(),
        ],
    )?;
    let _attached = Attached(mount.path().to_path_buf());
    cancel.check().map_err(|_| UpdateError::Cancelled)?;
    let bundle = entries(mount.path())
        .into_iter()
        .map(|(_, path)| path)
        .find(|path| {
            path.extension() == Some(OsStr::new("app"))
                && path.join("Contents/MacOS").join(PROGRAM_NAME).is_file()
        })
        .ok_or(UpdateError::PackageContents)?;
    run("ditto", [bundle.as_os_str(), target.as_os_str()])?;
    if target.join("Contents/MacOS").join(PROGRAM_NAME).is_file() {
        Ok(())
    } else {
        Err(UpdateError::PackageContents)
    }
}

/// A mounted disk image, detached when dropped (forcibly if a plain detach fails).
struct Attached(PathBuf);

impl Drop for Attached {
    /// Detach the image; failures leave it mounted until restart and are ignored.
    fn drop(&mut self) {
        let detach = |force: bool| {
            let mut command = Command::new("hdiutil");
            command.arg("detach").arg(&self.0);
            if force {
                command.arg("-force");
            }
            command
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        if !detach(false) {
            detach(true);
        }
    }
}

/// Run `program` with `arguments` and wait for it.
///
/// # Errors
///
/// Returns `Tool` with the start error, or with the program's error output (or exit
/// status) when it fails.
fn run<'a>(
    program: &'static str,
    arguments: impl IntoIterator<Item = &'a OsStr>,
) -> Result<(), UpdateError> {
    let output = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| UpdateError::Tool {
            program,
            detail: error.to_string(),
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(UpdateError::Tool {
        program,
        detail: if stderr.is_empty() {
            output.status.to_string()
        } else {
            stderr
        },
    })
}

/// Give `path` read and execute permission for everyone and write for its owner.
/// Windows has no such permission bits.
///
/// # Errors
///
/// Returns the I/O error changing permissions.
fn make_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Whether the entry `name` is part of the staging area `stem`: the stem itself or
/// the stem followed by a `.` suffix.
fn belongs(name: &str, stem: &str) -> bool {
    name.strip_prefix(stem)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// Names and paths of the entries of `directory` with UTF-8 names; empty when it
/// cannot be read.
fn entries(directory: &Path) -> Vec<(String, PathBuf)> {
    fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().into_string().ok()?;
                    Some((name, entry.path()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Remove a file, symlink or folder tree; failures (such as a program still running
/// on Windows) are ignored and retried at the next cleanup.
fn remove_path(path: &Path) {
    let folder = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let _ = if folder {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
}

/// Remove what earlier updates left next to the running program: replaced programs
/// and staging files whose lock no running instance holds. Blocking; meant for a
/// background thread at startup. Does nothing when the program's location is unknown.
pub fn cleanup_update_leftovers() {
    if let Ok(installation) = Installation::current()
        && let Some(directory) = installation.path().parent()
    {
        cleanup(directory);
    }
}

/// Remove `.rowglide-old-*` entries and unclaimed `.rowglide-update-*` entries in
/// `directory`. A staging area is claimed while another process holds its lock;
/// this function takes the lock of every unclaimed area before removing it.
pub(super) fn cleanup(directory: &Path) {
    let entries = entries(directory);
    let mut active = Vec::new();
    let mut stale = Vec::new();
    for (name, path) in &entries {
        let Some(stem) = name.strip_suffix(LOCK_SUFFIX) else {
            continue;
        };
        if !stem.starts_with(STAGING_PREFIX) {
            continue;
        }
        let file = OpenOptions::new().read(true).write(true).open(path);
        match file {
            Ok(file) if file.try_lock().is_ok() => stale.push((path.clone(), file)),
            _ => active.push(stem.to_owned()),
        }
    }
    for (name, path) in &entries {
        let unclaimed = name.starts_with(STAGING_PREFIX)
            && !name.ends_with(LOCK_SUFFIX)
            && !active.iter().any(|stem| belongs(name, stem));
        if name.starts_with(OLD_PREFIX) || unclaimed {
            remove_path(path);
        }
    }
    for (path, file) in stale {
        drop(file);
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests;
