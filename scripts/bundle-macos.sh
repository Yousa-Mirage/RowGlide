#!/bin/sh
# Build a local development bundle; no installation or signing is performed.
set -eu
cd "$(dirname "$0")/.."
cargo build -p rowglide-app --bin rowglide
bundle="target/RowGlide.app"
mkdir -p "$bundle/Contents/MacOS"
cp target/debug/rowglide "$bundle/Contents/MacOS/rowglide"
cat > "$bundle/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>RowGlide</string>
<key>CFBundleDisplayName</key><string>RowGlide</string>
<key>CFBundleIdentifier</key><string>dev.rowglide.app</string>
<key>CFBundleExecutable</key><string>rowglide</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>0.0.1</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
printf '%s\n' "Built $bundle"
