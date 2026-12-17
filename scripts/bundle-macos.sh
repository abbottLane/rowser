#!/usr/bin/env bash
set -euo pipefail

# Package a compiled macOS Rowser binary + CEF framework into Rowser.app.
# Usage: ./scripts/bundle-macos.sh [--debug | --release] [OUTPUT_DIR]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

PROFILE="release"
if [[ "${1:-}" == "--debug" ]]; then
    PROFILE="debug"
    shift
elif [[ "${1:-}" == "--release" ]]; then
    PROFILE="release"
    shift
fi

# Cargo adds a target-triple directory when an explicit target is selected.
BUILD_DIR="$REPO_DIR/target/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}$PROFILE"
OUT_DIR="${1:-$BUILD_DIR}"
BIN="$BUILD_DIR/rowser"
VERSION="${ROWSER_VERSION:-0.1.0}"
BUNDLE_ID="io.rowser.browser"

if [[ ! -x "$BIN" ]]; then
    echo "[rowser] Binary not found at $BIN — building ($PROFILE)..."
    if [[ "$PROFILE" == "release" ]]; then
        (cd "$REPO_DIR" && cargo build --release)
    else
        (cd "$REPO_DIR" && cargo build)
    fi
fi

# Locate Chromium Embedded Framework.framework from CEF_PATH (or default cache).
CEF_SEARCH_ROOT="${CEF_PATH:-$HOME/Library/Caches/cef}"
FRAMEWORK_SRC="$(find "$CEF_SEARCH_ROOT" -maxdepth 4 -type d -name "Chromium Embedded Framework.framework" | head -n1 || true)"
if [[ -z "$FRAMEWORK_SRC" || ! -d "$FRAMEWORK_SRC" ]]; then
    echo "[rowser] ERROR: Could not locate 'Chromium Embedded Framework.framework' under $CEF_SEARCH_ROOT" >&2
    echo "[rowser] Set CEF_PATH to your CEF directory and retry." >&2
    exit 1
fi

APP_NAME="Rowser"
EXEC_NAME="Rowser"
APP_BUNDLE="$OUT_DIR/${APP_NAME}.app"
CONTENTS="$APP_BUNDLE/Contents"
FRAMEWORKS="$CONTENTS/Frameworks"
RESOURCES="$CONTENTS/Resources"

rm -rf "$APP_BUNDLE"
mkdir -p "$CONTENTS/MacOS" "$FRAMEWORKS" "$RESOURCES"

cp "$BIN" "$CONTENTS/MacOS/$EXEC_NAME"
cp -R "$FRAMEWORK_SRC" "$FRAMEWORKS/"

# Generate Rowser.icns from assets/logo.png using macOS sips + iconutil if available.
ICON_PLIST_ENTRY=""
if command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1 && [[ -f "$REPO_DIR/assets/logo.png" ]]; then
    ICONSET_TMP="$(mktemp -d)/Rowser.iconset"
    mkdir -p "$ICONSET_TMP"
    for sz in 16 32 128 256 512; do
        sips -z "$sz" "$sz" "$REPO_DIR/assets/logo.png" --out "$ICONSET_TMP/icon_${sz}x${sz}.png" >/dev/null
        sz2=$((sz * 2))
        sips -z "$sz2" "$sz2" "$REPO_DIR/assets/logo.png" --out "$ICONSET_TMP/icon_${sz}x${sz}@2x.png" >/dev/null
    done
    iconutil -c icns "$ICONSET_TMP" -o "$RESOURCES/Rowser.icns"
    rm -rf "$(dirname "$ICONSET_TMP")"
    ICON_PLIST_ENTRY="    <key>CFBundleIconFile</key>
    <string>Rowser.icns</string>"
fi

write_plist() {
    local dst="$1"
    local bundle_name="$2"
    local exec_name="$3"
    local bundle_id="$4"
    local is_helper="$5"
    local icon_block="$6"

    local ui_element=""
    local browser_block=""
    if [[ "$is_helper" != "1" ]]; then
        # Declare http(s) links and HTML files so macOS can make Rowser the default browser.
        browser_block="    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key>
            <string>Web site URL</string>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>http</string>
                <string>https</string>
            </array>
        </dict>
    </array>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key>
            <string>HTML document</string>
            <key>CFBundleTypeRole</key>
            <string>Viewer</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.html</string>
                <string>public.xhtml</string>
            </array>
        </dict>
    </array>"
    fi
    if [[ "$is_helper" == "1" ]]; then
        ui_element="    <key>LSUIElement</key>
    <string>1</string>"
    fi

    cat > "$dst" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>English</string>
    <key>CFBundleDisplayName</key>
    <string>${bundle_name}</string>
    <key>CFBundleExecutable</key>
    <string>${exec_name}</string>
${icon_block}
    <key>CFBundleIdentifier</key>
    <string>${bundle_id}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>${bundle_name}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundleSignature</key>
    <string>????</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>LSEnvironment</key>
    <dict>
        <key>MallocNanoZone</key>
        <string>0</string>
    </dict>
    <key>LSFileQuarantineEnabled</key>
    <true/>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
${ui_element}
${browser_block}
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <!-- macOS aborts the process (TCC) if Chromium touches a protected API without these. -->
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>Websites you visit in Rowser can request access to Bluetooth devices.</string>
    <key>NSCameraUsageDescription</key>
    <string>Websites you visit in Rowser can request access to your camera.</string>
    <key>NSMicrophoneUsageDescription</key>
    <string>Websites you visit in Rowser can request access to your microphone.</string>
    <key>NSAudioCaptureUsageDescription</key>
    <string>Websites you visit in Rowser can request to capture system audio.</string>
    <key>NSLocationUsageDescription</key>
    <string>Websites you visit in Rowser can request your location.</string>
    <key>NSWebBrowserPublicKeyCredentialUsageDescription</key>
    <string>Websites you visit in Rowser can use passkeys to sign you in.</string>
</dict>
</plist>
EOF
}

write_plist "$CONTENTS/Info.plist" "$APP_NAME" "$EXEC_NAME" "$BUNDLE_ID" "0" "$ICON_PLIST_ENTRY"

# Create the 5 CEF helper bundles required on macOS.
# CEF resolves helpers by `<main_exec_name> Helper[ (Kind)].app`.
for suffix in "Helper" "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)"; do
    helper_name="${EXEC_NAME} ${suffix}"
    helper_id="${BUNDLE_ID}.helper"
    helper_app="$FRAMEWORKS/${helper_name}.app"
    mkdir -p "$helper_app/Contents/MacOS"
    cp "$BIN" "$helper_app/Contents/MacOS/${helper_name}"
    write_plist "$helper_app/Contents/Info.plist" "$helper_name" "$helper_name" "$helper_id" "1" ""
done

# Sign the assembled bundle (the linker's ad-hoc signature on the copied binaries doesn't
# cover Info.plist/resources, so Finder/Dock launches may be rejected otherwise).
#
# Ad-hoc signatures change with every build, and macOS privacy permissions (Screen
# Recording, Camera, Microphone, System Audio Recording) are bound to the signature, so an
# ad-hoc Rowser loses them on each rebuild. Prefer a stable identity: ROWSER_CODESIGN_IDENTITY
# if set, else the local "Rowser Local Code Signing" identity created by
# scripts/create-macos-signing-identity.sh, else ad-hoc.
if command -v codesign >/dev/null 2>&1; then
    SIGN_IDENTITY="${ROWSER_CODESIGN_IDENTITY:-}"
    if [[ -z "$SIGN_IDENTITY" ]] && security find-certificate -c "Rowser Local Code Signing" >/dev/null 2>&1; then
        SIGN_IDENTITY="Rowser Local Code Signing"
    fi
    if [[ -z "$SIGN_IDENTITY" ]]; then
        SIGN_IDENTITY="-"
        echo "[rowser] Signing ad-hoc; macOS permissions reset on every rebuild." \
            "Run ./scripts/create-macos-signing-identity.sh once to keep them." >&2
    fi
    codesign --force --deep --sign "$SIGN_IDENTITY" "$APP_BUNDLE"
    codesign --verify --deep --strict "$APP_BUNDLE"
    echo "[rowser] Signed with: $([[ "$SIGN_IDENTITY" == "-" ]] && echo ad-hoc || echo "$SIGN_IDENTITY")"
fi

if command -v xattr >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$APP_BUNDLE" 2>/dev/null || true
fi

echo "[rowser] Packaged macOS app bundle at: $APP_BUNDLE"
