"""Package one native release build for download from GitHub Actions."""

import argparse
import json
import os
import plistlib
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile
from pathlib import Path

TARGETS = (
    "x86_64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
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


def package(root: Path, target: str) -> Path:
    """Archive a built executable and provenance; fail if required files are absent.

    macOS gets an ad-hoc signed, unnotarized app bundle with the committed icon; the
    Windows executable already embeds its icon through build.rs. Tar archives preserve
    executable permissions on Unix; Windows gets a ZIP. Temporary staging is removed
    even after failures.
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

    with tempfile.TemporaryDirectory(prefix="rowglide-package-") as temporary:
        staging = Path(temporary) / name
        staging.mkdir()
        destination = staging / executable
        if macos:
            contents = staging / "RowGlide.app" / "Contents"
            (contents / "MacOS").mkdir(parents=True)
            (contents / "Resources").mkdir()
            shutil.copy2(
                root / "assets" / "icons" / "RowGlide.icns",
                contents / "Resources" / "RowGlide.icns",
            )
            destination = contents / "MacOS" / executable
            with (contents / "Info.plist").open("wb") as stream:
                plistlib.dump(
                    {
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
        shutil.copy2(binary, destination)
        if not windows:
            destination.chmod(0o755)
        if macos:
            sign_bundle(staging / "RowGlide.app")
        for document in ("LICENSE", "README.md"):
            shutil.copy2(root / document, staging / document)
        (staging / "build-info.json").write_text(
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
            + "\n",
            encoding="utf-8",
        )

        archive = output / f"{name}.{'zip' if windows else 'tar.gz'}"
        if windows:
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as stream:
                for path in sorted(staging.rglob("*")):
                    if path.is_file():
                        stream.write(path, path.relative_to(staging.parent))
        else:
            with tarfile.open(archive, "w:gz") as stream:
                stream.add(staging, arcname=name)
    return archive


def main() -> None:
    """Parse the supported target and package its existing release build."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, choices=TARGETS)
    args = parser.parse_args()
    print(package(Path(__file__).resolve().parent.parent, args.target))


if __name__ == "__main__":
    main()
