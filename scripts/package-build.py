"""Package one native release build for download from GitHub Actions."""

import argparse
import json
import os
import plistlib
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
from pathlib import Path

TARGETS = (
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
)

# hdiutil occasionally fails on CI runners with "Resource busy" while the image is
# still attached elsewhere; a short retry is the usual remedy.
DMG_ATTEMPTS = 3


def build_info(version: str, target: str) -> str:
    """Return the JSON provenance record naming the version, target and CI run."""
    return (
        json.dumps(
            {
                "version": version,
                "target": target,
                "commit": os.environ.get("GITHUB_SHA"),
                "ref": os.environ.get("GITHUB_REF"),
                "run_id": os.environ.get("GITHUB_RUN_ID"),
            },
            indent=2,
        )
        + "\n"
    )


def sign_bundle(app: Path) -> None:
    """Ad-hoc sign a finished macOS bundle and verify the signature; requires macOS.

    The linker signs only the executable, whose signature then does not match the
    bundle, so downloaded copies are reported as damaged. Ad-hoc signing seals the
    whole bundle without a developer identity; it is not notarization.
    """
    subprocess.run(["codesign", "--force", "--sign", "-", str(app)], check=True)
    subprocess.run(
        ["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)],
        check=True,
    )


def write_bundle(root: Path, binary: Path, contents: Path, version: str, target: str) -> None:
    """Assemble `RowGlide.app/Contents` from the built executable and committed icon.

    `contents` must not exist yet. The bundle carries `build-info.json` in its
    resources, so provenance travels with the app inside the disk image. The file
    types Finder may open with RowGlide come from `assets/macos/document-types.plist`.
    """
    (contents / "MacOS").mkdir(parents=True)
    resources = contents / "Resources"
    resources.mkdir()
    shutil.copy2(root / "assets" / "icons" / "RowGlide.icns", resources / "RowGlide.icns")
    (resources / "build-info.json").write_text(build_info(version, target), encoding="utf-8")
    with (root / "assets" / "macos" / "document-types.plist").open("rb") as stream:
        document_types = plistlib.load(stream)
    with (contents / "Info.plist").open("wb") as stream:
        plistlib.dump(
            document_types
            | {
                "CFBundleName": "RowGlide",
                "CFBundleDisplayName": "RowGlide",
                "CFBundleIdentifier": "dev.rowglide.app",
                "CFBundleExecutable": "rowglide",
                "CFBundlePackageType": "APPL",
                "CFBundleIconFile": "RowGlide",
                "CFBundleVersion": version,
                "CFBundleShortVersionString": version,
                "NSHighResolutionCapable": True,
            },
            stream,
        )
    executable = contents / "MacOS" / "rowglide"
    shutil.copy2(binary, executable)
    executable.chmod(0o755)


def create_dmg(source: Path, volume: str, image: Path) -> None:
    """Compress the `source` folder into a read-only disk image; requires macOS.

    Replaces an existing `image`. Retries transient hdiutil failures and raises
    `CalledProcessError` once every attempt has failed.
    """
    command = [
        "hdiutil",
        "create",
        "-volname",
        volume,
        "-srcfolder",
        str(source),
        "-fs",
        "HFS+",
        "-format",
        "UDZO",
        "-ov",
        str(image),
    ]
    for attempt in range(1, DMG_ATTEMPTS + 1):
        try:
            subprocess.run(command, check=True)
            return
        except subprocess.CalledProcessError:
            if attempt == DMG_ATTEMPTS:
                raise
            time.sleep(5)


def package(root: Path, target: str) -> Path:
    """Package a built executable for download; fail if required files are absent.

    Windows ships the bare `rowglide.exe` (its icon is embedded by build.rs) renamed
    for the target. macOS ships a disk image holding the ad-hoc signed, unnotarized
    `RowGlide.app`, an Applications link for drag installation and the license.
    Linux ships a tar archive, which preserves executable permissions, with the
    license, the English and Chinese READMEs and user guides, and build information. Temporary staging is removed even after
    failures. Returns the path of the written file.
    """
    windows = target.endswith("windows-msvc")
    macos = target.endswith("apple-darwin")
    executable = "rowglide.exe" if windows else "rowglide"
    binary = root / "target" / target / "release" / executable
    manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    version = manifest["workspace"]["package"]["version"]
    name = f"rowglide-{target}"
    output = root / "target" / "ci-artifacts"
    output.mkdir(parents=True, exist_ok=True)

    if windows:
        artifact = output / f"{name}.exe"
        shutil.copy2(binary, artifact)
        return artifact

    with tempfile.TemporaryDirectory(prefix="rowglide-package-") as temporary:
        staging = Path(temporary) / name
        staging.mkdir()
        shutil.copy2(root / "LICENSE", staging / "LICENSE")
        if macos:
            app = staging / "RowGlide.app"
            write_bundle(root, binary, app / "Contents", version, target)
            sign_bundle(app)
            (staging / "Applications").symlink_to("/Applications")
            artifact = output / f"{name}.dmg"
            create_dmg(staging, f"RowGlide {version}", artifact)
            return artifact

        destination = staging / executable
        shutil.copy2(binary, destination)
        destination.chmod(0o755)
        for document in ("README.md", "README-zh.md", "guide.md", "guide-zh.md"):
            shutil.copy2(root / document, staging / document)
        (staging / "build-info.json").write_text(build_info(version, target), encoding="utf-8")
        artifact = output / f"{name}.tar.gz"
        with tarfile.open(artifact, "w:gz") as stream:
            stream.add(staging, arcname=name)
        return artifact


def main() -> None:
    """Parse the supported target and package its existing release build."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=TARGETS)
    args = parser.parse_args()
    print(package(Path(__file__).resolve().parent.parent, args.target))


if __name__ == "__main__":
    main()
