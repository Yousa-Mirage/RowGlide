#!/bin/sh
# Build a local development bundle; no installation is performed. The bundle is
# ad-hoc signed so its signature matches its contents; it is not notarized.
set -eu
cd "$(dirname "$0")/.."
cargo build -p rowglide-app --bin rowglide
# The first `version = "…"` line of the root manifest is the workspace version.
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
bundle="target/RowGlide.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
cp target/debug/rowglide "$bundle/Contents/MacOS/rowglide"
cp assets/icons/RowGlide.icns "$bundle/Contents/Resources/RowGlide.icns"
cat > "$bundle/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>RowGlide</string>
<key>CFBundleDisplayName</key><string>RowGlide</string>
<key>CFBundleIdentifier</key><string>dev.rowglide.app</string>
<key>CFBundleExecutable</key><string>rowglide</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleIconFile</key><string>RowGlide</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
# The file types Finder may open with RowGlide; shared with the release packaging.
/usr/libexec/PlistBuddy -c "Merge assets/macos/document-types.plist" "$bundle/Contents/Info.plist"
codesign --force --sign - "$bundle"
printf '%s\n' "Built $bundle ($version)"
