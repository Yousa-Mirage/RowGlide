use super::{Installation, LOCK_SUFFIX, Package, STAGING_PREFIX, Session, cleanup, package_name};
use crate::update::Unsupported;
use std::{fs, path::Path};

/// Test result whose failures carry any error.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// macOS installations are the enclosing bundle; translocated and loose executables
/// cannot update; other systems use the executable itself.
#[test]
fn installations_follow_the_executable() {
    let bundled = Path::new("/Applications/RowGlide.app/Contents/MacOS/rowglide");
    assert_eq!(
        Installation::from_executable(bundled, true),
        Ok(Installation::Bundle("/Applications/RowGlide.app".into()))
    );
    assert_eq!(
        Installation::from_executable(
            Path::new(
                "/private/var/folders/x/AppTranslocation/ABC/d/RowGlide.app/Contents/MacOS/rowglide"
            ),
            true
        ),
        Err(Unsupported::Translocated)
    );
    assert_eq!(
        Installation::from_executable(Path::new("/Users/me/rowglide/target/debug/rowglide"), true),
        Err(Unsupported::NotBundled)
    );
    assert_eq!(
        Installation::from_executable(bundled, false),
        Ok(Installation::Executable(bundled.into()))
    );
}

/// Release file names follow the release workflow, and each kind replaces only its
/// own kind of installation.
#[test]
fn packages_match_targets_and_installations() {
    assert_eq!(
        package_name("x86_64-pc-windows-msvc"),
        "rowglide-x86_64-pc-windows-msvc.exe"
    );
    assert_eq!(
        package_name("aarch64-apple-darwin"),
        "rowglide-aarch64-apple-darwin.dmg"
    );
    assert_eq!(
        package_name("x86_64-unknown-linux-gnu"),
        "rowglide-x86_64-unknown-linux-gnu.tar.gz"
    );
    let executable = Installation::Executable("/opt/rowglide".into());
    let bundle = Installation::Bundle("/Applications/RowGlide.app".into());
    assert!(Package::Executable.fits(&executable));
    assert!(Package::Archive.fits(&executable));
    assert!(!Package::DiskImage.fits(&executable));
    assert!(Package::DiskImage.fits(&bundle));
    assert!(!Package::Archive.fits(&bundle));
    assert_eq!(Package::of("SHA256SUMS.txt"), None);
}

/// Cleanup removes replaced programs and unclaimed staging files, keeps claimed ones
/// and unrelated files, and a dropped session removes its own files.
#[test]
fn cleanup_spares_claimed_staging_areas() -> TestResult {
    let directory = tempfile::tempdir()?;
    let program = directory.path().join("rowglide");
    fs::write(&program, b"program")?;
    fs::write(directory.path().join("notes.txt"), b"mine")?;
    fs::write(directory.path().join(".rowglide-old-abc"), b"old")?;
    fs::create_dir_all(directory.path().join(".rowglide-old-def.app/Contents"))?;
    let stale = format!("{STAGING_PREFIX}stale");
    fs::write(directory.path().join(format!("{stale}{LOCK_SUFFIX}")), b"")?;
    fs::write(
        directory.path().join(format!("{stale}.download")),
        b"partial",
    )?;
    fs::write(
        directory.path().join(format!("{STAGING_PREFIX}orphan.new")),
        b"x",
    )?;

    let session = Session::create(&Installation::Executable(program), "rowglide-x.tar.gz")?;
    let claimed = session.file(".new");
    fs::write(&claimed, b"staged")?;
    cleanup(directory.path());
    let mut left = fs::read_dir(directory.path())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    left.sort();
    let mut expected = vec![
        claimed.clone(),
        directory
            .path()
            .join(format!("{}{LOCK_SUFFIX}", session.stem)),
        directory.path().join("notes.txt"),
        directory.path().join("rowglide"),
    ];
    expected.sort();
    assert_eq!(left, expected);

    drop(session);
    let mut names = fs::read_dir(directory.path())?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    assert_eq!(names, ["notes.txt", "rowglide"]);
    Ok(())
}
