#!/usr/bin/env bash
#
# Build the Linux release package for "Your Truyện - NT Studio Text Game".
#
# Runs the release build and stages a portable AppDir-style folder plus a
# .tar.gz archive under dist/linux/.
#
# Staged layout (dist/linux/YourTruyen/):
#   your_truyen                              the real binary target from Cargo.toml
#   AppRun                                   symlink/wrapper entry point
#   your_truyen.desktop                      desktop entry (no icon: none ships yet)
#   fonts/*.ttf                              the 16 SVN-Avenir Next .ttf files
#   README.md                                play/prerequisite notes
#   LICENSE                                  only when the repo actually has one
#   PACKAGING-NOTES.txt                      prerequisites + license + signing status
#   SHA256SUMS.txt                           checksums of every staged file
# and dist/linux/your_truyen-linux-x86_64.tar.gz
#
# The fonts are already compiled into the binary via include_bytes! in
# src/platform/embedded_fonts.rs (feature embed-default-font). The .ttf copies
# are shipped next to the binary as a human-readable reference and for builds
# made with --no-default-features.
#
# No provider API key is used or required here.
# Code signing is NOT configured: the archive is an unsigned test artifact.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

DIST_ROOT="${REPO_ROOT}/dist/linux"
STAGE_DIR="${DIST_ROOT}/YourTruyen"
TARGET_BIN="${REPO_ROOT}/target/release/your_truyen"
FONTS_SRC_DIR="${REPO_ROOT}/assets/fonts/svn_avenir_next"
EXPECTED_FONT_COUNT=16

step() { printf '==> %s\n' "$*"; }
fail() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

cd -- "${REPO_ROOT}"

# --- Version from Cargo.toml ----------------------------------------------
[[ -f Cargo.toml ]] || fail "Cargo.toml not found in ${REPO_ROOT}"
APP_VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n 1)"
[[ -n "${APP_VERSION}" ]] || fail 'Could not read [package] version from Cargo.toml'
step "Packaging your_truyen ${APP_VERSION} for Linux $(uname -m)"

# --- Pre-flight: the 16 embedded fonts ------------------------------------
[[ -d "${FONTS_SRC_DIR}" ]] || fail "Font directory missing: ${FONTS_SRC_DIR}"
mapfile -t FONT_FILES < <(find "${FONTS_SRC_DIR}" -maxdepth 1 -type f -name '*.ttf' | LC_ALL=C sort)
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

# --- Stage ----------------------------------------------------------------
rm -rf -- "${DIST_ROOT}"
mkdir -p -- "${STAGE_DIR}/fonts"

install -m 0755 -- "${TARGET_BIN}" "${STAGE_DIR}/your_truyen"
chmod +x -- "${STAGE_DIR}/your_truyen"

for font in "${FONT_FILES[@]}"; do
    cp -f -- "${font}" "${STAGE_DIR}/fonts/"
done

cp -f -- "${REPO_ROOT}/README.md" "${STAGE_DIR}/README.md"

# A LICENSE file is optional here: the crate declares MIT in
# src/domain/app_meta.rs but the repository currently ships no LICENSE file.
shopt -s nullglob
LICENSE_FILES=("${REPO_ROOT}"/LICENSE*)
shopt -u nullglob
if [[ "${#LICENSE_FILES[@]}" -gt 0 ]]; then
    for license in "${LICENSE_FILES[@]}"; do
        cp -f -- "${license}" "${STAGE_DIR}/"
    done
    step "Bundled license file(s): ${LICENSE_FILES[*]##*/}"
else
    printf 'WARNING: no LICENSE* file in the repository root. Shipping without it; app_meta.rs declares MIT.\n' >&2
fi

# Package notes that must accompany every published artifact (T39).
cat > "${STAGE_DIR}/PACKAGING-NOTES.txt" <<EOF
Your Truyện - NT Studio Text Game - Linux package
Version: ${APP_VERSION} (build from target/release/your_truyen)

PREREQUISITES
  - Linux x86_64 with a running X11 or Wayland session
  - Runtime libraries: libwayland-client, libxkbcommon, libxcb-*, fontconfig
      Debian/Ubuntu: sudo apt-get install -y libwayland-client0 libxkbcommon0 \\
                     libxcb1 libxcb-render0 libxcb-shape0 libxcb-xfixes0 libfontconfig1
      Fedora:        sudo dnf install -y wayland-libs-client libxkbcommon libxcb fontconfig
  - An OpenGL 3.3 / GLES 3.0 / Vulkan capable driver (wgpu picks one automatically)
  - No Rust toolchain required to run this package

RUN
  ./AppRun          (from the extracted YourTruyen folder)
  or: ./your_truyen

  Saves and configuration live outside this folder, under
  \${XDG_CONFIG_HOME:-~/.config}/your_truyen and
  \${XDG_DATA_HOME:-~/.local/share}/your_truyen
  (see docs/PLAYTEST-HANDOFF.md).

FONTS
  The 16 SVN-Avenir Next .ttf files are also compiled into your_truyen.
  The fonts/ folder is a readable copy and is used by --no-default-features builds.

LICENSE
  MIT - ${APP_VERSION} (c) NT Studio. See https://opensource.org/license/mit

SIGNING
  THIS IS AN UNSIGNED TEST ARTIFACT. Code signing is not configured.

VERIFY
  sha256sum -c SHA256SUMS.txt
EOF

printf '#!/bin/sh\nset -eu\nexec "$(dirname -- "$0")/your_truyen" "$@"\n' > "${STAGE_DIR}/AppRun"
chmod +x -- "${STAGE_DIR}/AppRun"

# No icon ships with the project yet, so the desktop entry omits Icon= on purpose.
cat > "${STAGE_DIR}/your_truyen.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Your Truyện - NT Studio Text Game
Comment=Your Truyện - NT Studio Text Game
Exec=your_truyen
Terminal=false
Categories=Game;
StartupNotify=true
EOF

# --- SHA256SUMS.txt -------------------------------------------------------
step 'Writing SHA256SUMS.txt'
(
    cd -- "${STAGE_DIR}"
    find . -type f ! -name 'SHA256SUMS.txt' -printf '%P\n' \
        | LC_ALL=C sort \
        | while IFS= read -r rel; do
              sha256sum -- "${rel}"
          done > SHA256SUMS.txt
)
sed 's/^/    /' "${STAGE_DIR}/SHA256SUMS.txt"

# --- Archive --------------------------------------------------------------
TARBALL="${DIST_ROOT}/your_truyen-linux-x86_64.tar.gz"
step "Compressing to ${TARBALL}"
tar -C "${DIST_ROOT}" -czf "${TARBALL}" YourTruyen
[[ -f "${TARBALL}" ]] || fail "Archive was not created: ${TARBALL}"

step "Package ready: ${TARBALL} ($(wc -c < "${TARBALL}") bytes)"
printf '    SHA256 %s\n' "$(sha256sum -- "${TARBALL}" | cut -d' ' -f1)"
printf '\nNOTE: unsigned test artifact - code signing is NOT configured.\n'
