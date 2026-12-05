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

Windows has to be run on a Windows machine:
`powershell -File scripts\release\test-install.ps1 -Version 0.4.2`.

To check a release you just built locally, run
`task release:build VERSION=X WORK_DIR=...` then
`scripts/release/test-install.sh X WORK_DIR/release [OLD OLD_DIST_DIR]`.
`task release:check` verifies all five archives and their checksums.
