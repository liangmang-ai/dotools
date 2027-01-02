#!/usr/bin/env bash
set -euo pipefail

OUT_DIR="${1:-dist}"
ARCH="${2:-$(uname -m)}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(grep -m1 '^version = ' "$REPO_ROOT/Cargo.toml" | cut -d'"' -f2)"

BIN_MAIN="$REPO_ROOT/target/release/dotools"
BIN_WORKER="$REPO_ROOT/target/release/dotools-plugin-worker"

if [[ ! -f "$BIN_MAIN" || ! -f "$BIN_WORKER" ]]; then
  echo "Release binaries not found. Run 'cargo build --release --locked' first." >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
APP_DIR="$OUT_DIR/DoTools.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BIN_MAIN" "$APP_DIR/Contents/MacOS/dotools"
cp "$BIN_WORKER" "$APP_DIR/Contents/MacOS/dotools-plugin-worker"
chmod +x "$APP_DIR/Contents/MacOS/dotools" "$APP_DIR/Contents/MacOS/dotools-plugin-worker"
cp "$REPO_ROOT/LICENSE" "$APP_DIR/Contents/Resources/LICENSE"
cp "$REPO_ROOT/NOTICE" "$APP_DIR/Contents/Resources/NOTICE"
cp "$REPO_ROOT/docs/THIRD_PARTY_LICENSES.md" "$APP_DIR/Contents/Resources/THIRD_PARTY_LICENSES.md"
python3 "$REPO_ROOT/scripts/generate-third-party-notices.py" \
  --manifest-path "$REPO_ROOT/Cargo.toml" \
  --strict-host \
  --out "$APP_DIR/Contents/Resources/THIRD_PARTY_NOTICES.txt"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleExecutable</key>
  <string>dotools</string>
  <key>CFBundleIdentifier</key>
  <string>ai.liangmang.dotools</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>DoTools</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
EOF

ARCHIVE="$OUT_DIR/dotools-${VERSION}-macos-${ARCH}.tar.gz"
tar -C "$OUT_DIR" -czf "$ARCHIVE" "DoTools.app"
(cd "$OUT_DIR" && shasum -a 256 "$(basename "$ARCHIVE")") > "${ARCHIVE}.sha256"
echo "Packaged: $APP_DIR"
echo "Archive:  $ARCHIVE ($(du -sh "$ARCHIVE" | awk '{print $1}'), $(stat -f%z "$ARCHIVE") bytes)"
echo "Bundle:   $(du -sm "$APP_DIR" | awk '{print $1}') MiB"
