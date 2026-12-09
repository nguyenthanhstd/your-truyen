#!/usr/bin/env bash
#
# Build the macOS release package for "Your Truyện - NT Studio Text Game".
#
# Runs the release build and stages a minimal, runnable .app bundle plus a
# .tar.gz archive under dist/macos/.
#
# Staged layout (dist/macos/Your Truyen.app/Contents/):
#   Info.plist                    CFBundleName/CFBundleShortVersionString from the crate
#   MacOS/your_truyen             the real binary target from Cargo.toml
#   Resources/fonts/*.ttf         the 16 SVN-Avenir Next .ttf files
#   Resources/README.md           play/prerequisite notes
#   Resources/LICENSE             only when the repo actually has one
#   Resources/PACKAGING-NOTES.txt prerequisites + license + signing status
#   Resources/SHA256SUMS.txt      checksums of every bundled file
# and dist/macos/your_truyen-macos-<arch>.tar.gz
#
# The fonts are already compiled into the binary via include_bytes! in
# src/platform/embedded_fonts.rs (feature embed-default-font). The .ttf copies
# are shipped inside Resources as a human-readable reference and for builds
# made with --no-default-features.
#
# No provider API key is used or required here.
# CODE SIGNING / NOTARIZATION IS NOT CONFIGURED: the produced bundle is an
# UNSIGNED TEST ARTIFACT. Gatekeeper will refuse to launch it until the user
# explicitly allows it (right-click -> Open, or
# `xattr -dr com.apple.quarantine "Your Truyen.app"`).

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

DIST_ROOT="${REPO_ROOT}/dist/macos"
APP_NAME_BUNDLE="Your Truyen.app"
APP_DIR="${DIST_ROOT}/${APP_NAME_BUNDLE}"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
TARGET_BIN="${REPO_ROOT}/target/release/your_truyen"
FONTS_SRC_DIR="${REPO_ROOT}/assets/fonts/svn_avenir_next"
EXPECTED_FONT_COUNT=16

# Must match src/lib.rs APP_NAME and APP_ID.
DISPLAY_NAME="Your Truyện - NT Studio Text Game"
BUNDLE_IDENTIFIER="ntstudio.yourtruyen"

step() { printf '==> %s\n' "$*"; }
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

cd -- "${REPO_ROOT}"

# --- Version from Cargo.toml ----------------------------------------------
[[ -f Cargo.toml ]] || fail "Cargo.toml not found in ${REPO_ROOT}"
APP_VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)"
[[ -n "${APP_VERSION}" ]] || fail 'Could not read [package] version from Cargo.toml'

case "$(uname -m)" in
    arm64)  ARCH_SLUG='arm64' ;;
    x86_64) ARCH_SLUG='x86_64' ;;
    *)      ARCH_SLUG="$(uname -m)" ;;
esac
step "Packaging your_truyen ${APP_VERSION} for macOS ${ARCH_SLUG}"

# --- Pre-flight: the 16 embedded fonts ------------------------------------
[[ -d "${FONTS_SRC_DIR}" ]] || fail "Font directory missing: ${FONTS_SRC_DIR}"
FONT_FILES=()
while IFS= read -r font_path; do
    FONT_FILES+=("${font_path}")
done < <(find "${FONTS_SRC_DIR}" -maxdepth 1 -type f -name '*.ttf' -print | LC_ALL=C sort)
FONT_COUNT="${#FONT_FILES[@]}"
if [[ "${FONT_COUNT}" -ne "${EXPECTED_FONT_COUNT}" ]]; then
    fail "Expected exactly ${EXPECTED_FONT_COUNT} SVN-Avenir Next .ttf files in ${FONTS_SRC_DIR}, found ${FONT_COUNT}"
fi
step "Found ${FONT_COUNT} SVN-Avenir Next .ttf files"

# --- Release build --------------------------------------------------------
# --locked fails instead of silently updating Cargo.lock.
step 'cargo build --release --locked'
cargo build --release --locked

[[ -f "${TARGET_BIN}" ]] || fail "Release binary not found: ${TARGET_BIN} (expected target name 'your_truyen' from Cargo.toml)"
step "Release binary: $(basename -- "${TARGET_BIN}") ($(wc -c < "${TARGET_BIN}") bytes)"

# --- .app bundle skeleton -------------------------------------------------
rm -rf -- "${DIST_ROOT}"
mkdir -p -- "${MACOS_DIR}" "${RESOURCES_DIR}/fonts"

install -m 0755 -- "${TARGET_BIN}" "${MACOS_DIR}/your_truyen"
chmod +x -- "${MACOS_DIR}/your_truyen"

for font in "${FONT_FILES[@]}"; do
    cp -f -- "${font}" "${RESOURCES_DIR}/fonts/"
done

cp -f -- "${REPO_ROOT}/README.md" "${RESOURCES_DIR}/README.md"

# A LICENSE file is optional here: the crate declares MIT in
# src/domain/app_meta.rs but the repository currently ships no LICENSE file.
shopt -s nullglob
LICENSE_FILES=("${REPO_ROOT}"/LICENSE*)
shopt -u nullglob
if [[ "${#LICENSE_FILES[@]}" -gt 0 ]]; then
    for license in "${LICENSE_FILES[@]}"; do
        cp -f -- "${license}" "${RESOURCES_DIR}/"
    done
    step "Bundled license file(s): ${LICENSE_FILES[*]##*/}"
else
    printf 'WARNING: no LICENSE* file in the repository root. Shipping without it; app_meta.rs declares MIT.\n' >&2
fi

# Info.plist -- CFBundleName/CFBundleShortVersionString come from the crate.
cat > "${CONTENTS_DIR}/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>${DISPLAY_NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>${DISPLAY_NAME}</string>
    <key>CFBundleExecutable</key>
    <string>your_truyen</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_IDENTIFIER}</string>
    <key>CFBundleShortVersionString</key>
    <string>${APP_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${APP_VERSION}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleSignature</key>
    <string>????</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.role-playing-games</string>
    <key>NSHumanReadableCopyright</key>
    <string>© NT Studio. MIT licensed.</string>
</dict>
</plist>
EOF

cat > "${RESOURCES_DIR}/PACKAGING-NOTES.txt" <<EOF
${DISPLAY_NAME} - macOS package
Version: ${APP_VERSION} (build from target/release/your_truyen)

PREREQUISITES
  - macOS 11 (Big Sur) or newer, ${ARCH_SLUG}
  - Metal-capable GPU (wgpu uses the Metal backend by default on macOS)
  - No Rust toolchain required to run this package

RUN
  open "${APP_NAME_BUNDLE}"
  or: "${APP_NAME_BUNDLE}/Contents/MacOS/your_truyen"

  The bundle is UNSIGNED, so Gatekeeper blocks the first launch.
  Allow it with one of:
      right-click "${APP_NAME_BUNDLE}" -> Open -> Open
      xattr -dr com.apple.quarantine "${APP_NAME_BUNDLE}"

  Saves and configuration live outside the bundle, under
  ~/Library/Application Support/${BUNDLE_IDENTIFIER}/ (see README.md).

FONTS
  The 16 SVN-Avenir Next .ttf files are also compiled into your_truyen.
  Contents/Resources/fonts is a readable copy used by --no-default-features builds.

LICENSE
  MIT - ${APP_VERSION} (c) NT Studio. See https://opensource.org/license/mit

SIGNING / NOTARIZATION
  NOT CONFIGURED. This is an unsigned test artifact: no Developer ID
  signature, no hardened runtime and no notarization ticket.

VERIFY
  shasum -a 256 -c Contents/Resources/SHA256SUMS.txt
EOF

# --- SHA256SUMS.txt -------------------------------------------------------
step 'Writing Contents/Resources/SHA256SUMS.txt'
(
    cd -- "${APP_DIR}"
    find . -type f ! -name 'SHA256SUMS.txt' -print \
        | LC_ALL=C sort \
        | while IFS= read -r rel; do
              shasum -a 256 -- "${rel}"
          done > "Contents/Resources/SHA256SUMS.txt"
)
sed 's/^/    /' "${RESOURCES_DIR}/SHA256SUMS.txt"

# --- Archive --------------------------------------------------------------
# ditto is the macOS-native way to archive a bundle without losing metadata.
TARBALL="${DIST_ROOT}/your_truyen-macos-${ARCH_SLUG}.tar.gz"
step "Compressing to ${TARBALL}"
tar -C "${DIST_ROOT}" -czf "${TARBALL}" "${APP_NAME_BUNDLE}"
[[ -f "${TARBALL}" ]] || fail "Archive was not created: ${TARBALL}"

step "Package ready: ${TARBALL} ($(wc -c < "${TARBALL}") bytes)"
printf '    SHA256 %s\n' "$(shasum -a 256 -- "${TARBALL}" | cut -d' ' -f1)"
printf '\nNOTE: unsigned test artifact - code signing / notarization is NOT configured.\n'
