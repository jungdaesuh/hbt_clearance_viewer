# Windows packaging

Windows counterpart to `tools/package_macos.sh`. Produces a portable ZIP and,
when Inno Setup is installed, a `Setup.exe` installer.

## Prerequisites (one-time)

```powershell
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
rustup default stable                # MSVC toolchain — matches the shipped Cargo.lock
winget install JRSoftware.InnoSetup  # optional, only needed for the installer
```

Bevy links with the MSVC C++ toolchain, which the Visual Studio Build Tools (or
a full Visual Studio with the "Desktop development with C++" workload) provide.

## Target CPU (x64 vs arm64)

`package_windows.ps1` builds **x64 by default** (`-Arch x64`). An x64 binary runs
natively on x64 Windows and under emulation on ARM64 Windows, so it reaches the
widest audience and needs only the standard x64 MSVC C++ tools.

To build a **native ARM64** binary (`-Arch arm64`) you additionally need:

- the ARM64 VC++ component — Visual Studio Installer → Modify → Individual
  components → **"MSVC v143 - VS 2022 C++ ARM64 build tools"**, and
- `rustup target add aarch64-pc-windows-msvc` (the script adds it automatically).

An ARM64 binary only runs on ARM64 Windows.

### Building on a Windows-on-ARM host

On an ARM64 Windows machine, `cargo`'s proc-macro and build-script crates compile
for the **host** (ARM64) even when you `--target x86_64-pc-windows-msvc`. So an
x64 build still needs the **ARM64** MSVC linker, and a default VS install often
ships only the x64 C++ tools — you hit `error: linker 'link.exe' not found`.

Two ways out:

1. **Install an x64 Rust toolchain and run it under emulation** (no extra VS
   component needed — uses the x64 MSVC tools already present):

   ```powershell
   rustup toolchain install stable-x86_64-pc-windows-msvc --force-non-host
   $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
   powershell -ExecutionPolicy Bypass -File tools\package_windows.ps1 -Arch x64
   ```

   Host = target = x64, so everything links with the x64 tools. Compilation runs
   emulated (slower) but the produced binary is native x64. This is how the
   shipped x64 build was made.

2. **Install the ARM64 VC++ component** (Visual Studio Installer → Modify →
   Individual components → "MSVC v143 ... ARM64 build tools") and build native
   ARM64 with `-Arch arm64`. Faster to run on ARM hardware, but ARM64-only.

## Machine mesh

`crates/app/assets/hbt_assembly.glb` is committed to the repo, so there is
nothing to supply before building. If you have the parent monorepo's CAD tree
checked out (`..\hbt_assembly.glb` relative to the repo root) and just edited
that mesh, `crates/app/build.rs` refreshes the committed copy from it
automatically when it is newer.

## Build the installer / ZIP

```powershell
powershell -ExecutionPolicy Bypass -File tools\package_windows.ps1
```

Outputs land in `dist\windows\`:

- `HBT-Clearance-Viewer-<version>-win64.zip` — portable; unzip and run
  `hbt-clearance-viewer.exe`. The `assets\` folder must stay next to the exe
  (Bevy resolves `assets` relative to the executable's directory in a deployed
  build).
- `HBT-Clearance-Viewer-<version>-Setup.exe` — installer (only if Inno Setup is
  present). Installs to Program Files, adds Start-Menu and optional desktop
  shortcuts, and registers an uninstaller.

Pass `-Installer` to make the script fail (rather than skip the installer) if
Inno Setup is not found.

## Just want to run it locally?

```powershell
cargo run --release -p hbt-clearance-app --bin hbt-clearance-viewer
```

No packaging needed — `cargo run` finds `assets\` via `CARGO_MANIFEST_DIR`.

## Notes

- **Icon:** no `.ico` ships yet. Add one and uncomment `SetupIconFile` in
  `tools/windows_installer.iss` (and set the exe icon via a `winres` build step)
  for branded installer/exe icons.
- **Code signing:** the installer is unsigned, so SmartScreen will warn on first
  run. For wide distribution, sign `Setup.exe` and the exe with an
  Authenticode certificate (`signtool sign /fd sha256 ...`).
- **AppId GUID:** `windows_installer.iss` carries a fixed GUID that ties upgrades
  and uninstalls together. Keep it stable across versions.
