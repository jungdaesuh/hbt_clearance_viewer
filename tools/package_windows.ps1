<#
.SYNOPSIS
    Windows packager for the HBT Clearance Viewer — the counterpart to
    tools/package_macos.sh.

.DESCRIPTION
    Builds the release binary, stages it next to its `assets\` folder (Bevy's
    AssetServer resolves `assets` relative to the executable directory when no
    CARGO_MANIFEST_DIR is set, i.e. in a deployed build), and produces:

      * a portable ZIP   (always)
      * an Inno Setup installer  (when ISCC.exe / Inno Setup 6 is installed,
                                  or when -Installer is passed)

    Prerequisites (see docs/windows_packaging.md):
      * Rust MSVC toolchain  (rustup default stable-msvc)
      * Visual Studio Build Tools with the C++ workload
      * None — the machine mesh `crates/app/assets/hbt_assembly.glb` is
        committed to the repo. (If you have the parent monorepo's CAD tree
        checked out and just edited that mesh, crates/app/build.rs refreshes
        the committed copy from it automatically.)
      * Optional: Inno Setup 6 for the installer.

.PARAMETER Installer
    Fail if Inno Setup is not found instead of silently producing only the ZIP.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File tools\package_windows.ps1
#>
[CmdletBinding()]
param(
    # Target CPU. x64 (default) needs only the x64 MSVC C++ tools and runs on both
    # x64 Windows (native) and ARM64 Windows (emulation) — the widest audience.
    # arm64 builds a native ARM64 binary but requires the ARM64 VC++ component
    # (VS Installer > "MSVC ... ARM64 build tools") and rustup target aarch64-pc-windows-msvc.
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64',
    [switch]$Installer
)

$targetTriple = @{ 'x64' = 'x86_64-pc-windows-msvc'; 'arm64' = 'aarch64-pc-windows-msvc' }[$Arch]

$ErrorActionPreference = 'Stop'

# Native tools (cargo, rustup, ISCC) write progress to stderr. Under
# $ErrorActionPreference='Stop', PowerShell 5.1 turns that stderr into a
# terminating NativeCommandError and aborts mid-build even on exit code 0. Run
# native commands with 'Continue' and gate purely on the exit code instead.
function Invoke-Native {
    param([Parameter(Mandatory)][scriptblock]$Command, [Parameter(Mandatory)][string]$What)
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Command } finally { $ErrorActionPreference = $prev }
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit $LASTEXITCODE)" }
}

$AppName     = 'HBT Clearance Viewer'
$BinaryName  = 'hbt-clearance-viewer'          # matches [[bin]] name in crates/app/Cargo.toml
$CrateName   = 'hbt-clearance-app'
$RepoRoot    = Split-Path -Parent $PSScriptRoot
$AppCargo    = Join-Path $RepoRoot 'crates\app\Cargo.toml'
$AssetSrc    = Join-Path $RepoRoot 'crates\app\assets'
$DistRoot    = Join-Path $RepoRoot 'dist\windows'
$StageDir    = Join-Path $DistRoot 'app'        # exe + assets\ live side by side here

# --- version, read from crates/app/Cargo.toml -------------------------------
$version = (Select-String -Path $AppCargo -Pattern '^version\s*=\s*"([^"]+)"' |
            Select-Object -First 1).Matches.Groups[1].Value
if (-not $version) { throw "Could not read version from $AppCargo" }

$arch = $Arch   # Inno Setup uses the same tokens ("x64" / "arm64")
Write-Host "Packaging $AppName $version ($arch, $targetTriple)" -ForegroundColor Cyan

# --- build ------------------------------------------------------------------
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo not found. Install the Rust MSVC toolchain (rustup default stable-msvc)."
}
if (-not ((rustup target list --installed 2>$null) | Select-String -SimpleMatch $targetTriple)) {
    Write-Host "Adding Rust target $targetTriple ..." -ForegroundColor Yellow
    Invoke-Native { rustup target add $targetTriple } "rustup target add $targetTriple"
}
Push-Location $RepoRoot
try {
    Invoke-Native { cargo build --release --target $targetTriple -p $CrateName --bin $BinaryName } 'cargo build'
} finally {
    Pop-Location
}

$exe = Join-Path $RepoRoot "target\$targetTriple\release\$BinaryName.exe"
if (-not (Test-Path $exe)) { throw "Build succeeded but $exe is missing." }

# --- stage: exe + assets\ side by side --------------------------------------
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null
Copy-Item $exe -Destination $StageDir
Copy-Item $AssetSrc -Destination (Join-Path $StageDir 'assets') -Recurse
Write-Host "Staged to $StageDir" -ForegroundColor Green

# --- portable ZIP -----------------------------------------------------------
$zipPath = Join-Path $DistRoot ("HBT-Clearance-Viewer-{0}-{1}.zip" -f $version, $arch)
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path (Join-Path $StageDir '*') -DestinationPath $zipPath
Write-Host "Portable ZIP: $zipPath" -ForegroundColor Green

# --- installer (Inno Setup) -------------------------------------------------
$iscc = Get-Command ISCC.exe -ErrorAction SilentlyContinue
if (-not $iscc) {
    foreach ($p in @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LocalAppData\Programs\Inno Setup 6\ISCC.exe")) {  # winget per-user install
        if (Test-Path $p) { $iscc = $p; break }
    }
} else {
    $iscc = $iscc.Source
}

if ($iscc) {
    $iss = Join-Path $PSScriptRoot 'windows_installer.iss'
    Invoke-Native { & $iscc "/DMyAppVersion=$version" "/DMyArch=$arch" $iss } 'Inno Setup (ISCC)'
    Write-Host "Installer: $(Join-Path $DistRoot ("HBT-Clearance-Viewer-{0}-{1}-Setup.exe" -f $version, $arch))" -ForegroundColor Green
} elseif ($Installer) {
    throw "Inno Setup (ISCC.exe) not found. Install it: winget install JRSoftware.InnoSetup"
} else {
    Write-Host "Inno Setup not found - skipped installer (ZIP built). Install with 'winget install JRSoftware.InnoSetup' for a Setup.exe." -ForegroundColor Yellow
}
