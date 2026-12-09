#Requires -Version 5.1
<#
.SYNOPSIS
    Build the Windows release package for "Your Truyện - NT Studio Text Game".

.DESCRIPTION
    Runs the release build and stages a portable, self-contained folder plus a
    ZIP archive under `dist\windows\`.

    Staged layout (dist\windows\):
        YourTruyen\your_truyen.exe          the real binary target from Cargo.toml
        YourTruyen\fonts\*.ttf              the 16 SVN-Avenir Next .ttf files
        YourTruyen\README.md                play/prerequisite notes
        YourTruyen\LICENSE                  only when the repo actually has one
        YourTruyen\SHA256SUMS.txt           checksums of every staged file
        your_truyen-windows-x86_64.zip      the archive of the folder above

    The fonts are already compiled into the binary via `include_bytes!` in
    `src\platform\embedded_fonts.rs` (feature `embed-default-font`). The `.ttf`
    copies are shipped next to the binary as a human-readable reference and for
    builds made with `--no-default-features`.

.NOTES
    No provider API key is used or required here.
    Code signing is NOT configured: the produced archive is an unsigned test
    artifact (see .github\workflows\release.yml).
#>

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# --- Paths -----------------------------------------------------------------
$ScriptDir   = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
$RepoRoot    = Split-Path -Parent (Split-Path -Parent $ScriptDir)
$DistRoot    = Join-Path $RepoRoot 'dist\windows'
$StageDir    = Join-Path $DistRoot 'YourTruyen'
$TargetBin   = Join-Path $RepoRoot 'target\release\your_truyen.exe'
$FontsSrcDir = Join-Path $RepoRoot 'assets\fonts\svn_avenir_next'
$ExpectedFontCount = 16

function Write-Step([string] $Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Fail([string] $Message) {
    Write-Host "ERROR: $Message" -ForegroundColor Red
    exit 1
}

Set-Location -LiteralPath $RepoRoot

# --- Version from Cargo.toml ----------------------------------------------
$CargoToml = Join-Path $RepoRoot 'Cargo.toml'
if (-not (Test-Path -LiteralPath $CargoToml)) {
    Fail "Cargo.toml not found at $CargoToml"
}
$CargoText = Get-Content -LiteralPath $CargoToml -Raw
$VersionMatch = [regex]::Match($CargoText, '(?m)^version\s*=\s*"([^"]+)"')
if (-not $VersionMatch.Success) {
    Fail 'Could not read [package] version from Cargo.toml'
}
$AppVersion = $VersionMatch.Groups[1].Value
Write-Step "Packaging your_truyen $AppVersion for Windows x86_64"

# --- Pre-flight: the 16 embedded fonts ------------------------------------
if (-not (Test-Path -LiteralPath $FontsSrcDir)) {
    Fail "Font directory missing: $FontsSrcDir"
}
$FontFiles = @(Get-ChildItem -LiteralPath $FontsSrcDir -File -Filter '*.ttf' | Sort-Object Name)
if ($FontFiles.Count -ne $ExpectedFontCount) {
    Fail ("Expected exactly {0} SVN-Avenir Next .ttf files in {1}, found {2}" -f `
        $ExpectedFontCount, $FontsSrcDir, $FontFiles.Count)
}
Write-Step "Found $($FontFiles.Count) SVN-Avenir Next .ttf files"

# --- Release build --------------------------------------------------------
# `--locked` fails instead of silently updating Cargo.lock.
Write-Step 'cargo build --release --locked'
& cargo build --release --locked
if ($LASTEXITCODE -ne 0) {
    Fail "cargo build --release --locked failed with exit code $LASTEXITCODE"
}

if (-not (Test-Path -LiteralPath $TargetBin)) {
    Fail "Release binary not found: $TargetBin (expected target name 'your_truyen' from Cargo.toml)"
}
$BinItem = Get-Item -LiteralPath $TargetBin
Write-Step ("Release binary: {0} ({1:N0} bytes)" -f $BinItem.Name, $BinItem.Length)

# --- Stage ----------------------------------------------------------------
if (Test-Path -LiteralPath $DistRoot) {
    Remove-Item -LiteralPath $DistRoot -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $StageDir, (Join-Path $StageDir 'fonts') | Out-Null

Copy-Item -LiteralPath $TargetBin -Destination (Join-Path $StageDir 'your_truyen.exe') -Force

$FontDstDir = Join-Path $StageDir 'fonts'
foreach ($Font in $FontFiles) {
    Copy-Item -LiteralPath $Font.FullName -Destination (Join-Path $FontDstDir $Font.Name) -Force
}

Copy-Item -LiteralPath (Join-Path $RepoRoot 'README.md') -Destination (Join-Path $StageDir 'README.md') -Force

# A LICENSE file is optional here: the crate declares MIT in
# `src\domain\app_meta.rs` but the repository currently ships no LICENSE file.
$LicenseCandidates = @(Get-ChildItem -LiteralPath $RepoRoot -File -Filter 'LICENSE*' -ErrorAction SilentlyContinue)
if ($LicenseCandidates.Count -gt 0) {
    foreach ($License in $LicenseCandidates) {
        Copy-Item -LiteralPath $License.FullName -Destination (Join-Path $StageDir $License.Name) -Force
    }
    Write-Step "Bundled license file(s): $($LicenseCandidates.Name -join ', ')"
}
else {
    Write-Warning 'No LICENSE* file in the repository root. Shipping without it; app_meta.rs declares MIT.'
}

# Package notes that must accompany every published artifact (T39).
$NotesPath = Join-Path $StageDir 'PACKAGING-NOTES.txt'
@(
    'Your Truyện - NT Studio Text Game - Windows package'
    "Version: $AppVersion (build from target\release\your_truyen.exe)"
    ''
    'PREREQUISITES'
    '  - Windows 10 (1809+ x64) or Windows 11, x64'
    '  - Microsoft Visual C++ Redistributable 2015-2022 (x64) if the binary needs it'
    '  - No Rust toolchain required to run this package'
    '  - A display with OpenGL/Vulkan or D3D12 support through wgpu'
    ''
    'RUN'
    '  Double-click your_truyen.exe. Saves and configuration live outside this'
    '  folder, under %APPDATA%\NT Studio\your_truyen\ (see docs\PLAYTEST-HANDOFF.md).'
    ''
    'FONTS'
    '  The 16 SVN-Avenir Next .ttf files are also compiled into your_truyen.exe.'
    '  The fonts\ folder is a readable copy and is used by --no-default-features builds.'
    ''
    'LICENSE'
    "  MIT - $AppVersion (c) NT Studio. See https://opensource.org/license/mit"
    ''
    'SIGNING'
    '  THIS IS AN UNSIGNED TEST ARTIFACT. Code signing is not configured, so'
    '  SmartScreen will warn the first time the executable runs.'
    ''
    'VERIFY'
    '  Get-FileHash .\your_truyen.exe -Algorithm SHA256'
    '  Compare against SHA256SUMS.txt shipped in this folder.'
) | Set-Content -LiteralPath $NotesPath -Encoding utf8

# --- SHA256SUMS.txt -------------------------------------------------------
Write-Step 'Writing SHA256SUMS.txt'
$StagedFiles = @(Get-ChildItem -LiteralPath $StageDir -Recurse -File | Sort-Object FullName)
$SumsPath = Join-Path $StageDir 'SHA256SUMS.txt'
$SumLines = foreach ($File in $StagedFiles) {
    if ($File.FullName -eq $SumsPath) { continue }
    $Hash = (Get-FileHash -LiteralPath $File.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    $Rel = $File.FullName.Substring($StageDir.Length + 1).Replace('\', '/')
    "$Hash  $Rel"
}
Set-Content -LiteralPath $SumsPath -Value $SumLines -Encoding utf8
$SumLines | ForEach-Object { Write-Host "    $_" }

# --- Archive --------------------------------------------------------------
$ZipPath = Join-Path $DistRoot 'your_truyen-windows-x86_64.zip'
Write-Step "Compressing to $ZipPath"
# Explicitly enumerate staged items so the archive never contains itself.
$ToCompress = (Get-ChildItem -LiteralPath $StageDir -Force) | ForEach-Object { $_.FullName }
Compress-Archive -Path $ToCompress -DestinationPath $ZipPath -CompressionLevel Optimal -Force
if (-not (Test-Path -LiteralPath $ZipPath)) {
    Fail "Archive was not created: $ZipPath"
}

$ZipItem = Get-Item -LiteralPath $ZipPath
$ZipHash = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Step ("Package ready: {0} ({1:N0} bytes)" -f $ZipItem.FullName, $ZipItem.Length)
Write-Host  "    SHA256 $ZipHash"
Write-Host  ''
Write-Host  'NOTE: unsigned test artifact - code signing / Authenticode is NOT configured.'
