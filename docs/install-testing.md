# Testing install, upgrade and uninstall

These tests use a published release, so they need network access but no
credentials, and never publish anything. Everything is installed under a
throwaway folder and removed afterwards.

```bash
task install:test NEW=0.4.2 OLD=0.4.0          # this macOS or Linux machine
task install:test:linux NEW=0.4.2 OLD=0.4.0    # clean Debian containers, amd64 and arm64
```

Each run checks that a damaged archive is refused, installs `OLD`, upgrades to
`NEW`, checks `deliver --version`, runs `validate` on a good config, a broken
config and no config, runs `plan`, uninstalls, and confirms nothing is left in
HOME. It also checks the Windows zip (checksum, `deliver.exe` present, Windows
executable header), but cannot run it.

Run the Windows test on a native Windows machine with PowerShell 5.1 or later:

```powershell
task install:test:windows NEW=0.4.2 OLD=0.4.0
# Task runs this on Windows only; elsewhere it fails instead of reporting a pass.
# Without Task installed:
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/release/test-install.ps1 -Version 0.4.2 -OldVersion 0.4.0
```

It checks both zip checksums, refuses a damaged zip, installs the old version,
then overwrites it in the same folder with the new version. It checks each
version, validation with good, broken and missing configs, plan output, and
uninstall. It limits PATH to the install folder and Windows system folders,
checks that `sh.exe` is absent, and restores PATH, user folders and the current
folder on exit. It executes no deployment steps. Rust-only Windows CI and the
zip inspection on macOS/Linux do not prove this Windows test passed.

For local Windows archives, pass `-DistDir C:\new\release` and
`-OldDistDir C:\old\release` to the PowerShell script. Without `-OldDistDir`
it downloads the published old version. `task install:test:windows:parse`
checks syntax in Linux PowerShell only; it cannot prove Windows behaviour.

To check a release you just built locally, run
`task release:build VERSION=X WORK_DIR=...` then
`task install:test:local VERSION=X WORK_DIR=...` on macOS or Linux, and
`task install:test:local:linux VERSION=X WORK_DIR=...` for both clean Debian
containers. Use an absolute WORK_DIR for container mounts.
`task release:check VERSION=X WORK_DIR=...` verifies all five archives and
their checksums. These commands build and test files only; they do not publish
or create release tags.
