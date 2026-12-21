---
title: "Getting started"
description: "Install Delivery Boy and preview your first deployment."
weight: 2
---

Delivery Boy is a single `deliver` binary that runs on your machine and connects directly to your release targets. It does not need a Delivery Boy account, hosted runner, or control server. It finds `.deliver.yml` by walking up from your current directory, so every command works from anywhere inside a repository.

## Availability

Install the public beta from crates.io. The `deliveryboy` package provides the
`deliver` command:

```bash
cargo install deliveryboy
deliver --version
```

Cargo installs the command into its binary directory, normally `~/.cargo/bin`. Make sure that directory is on your `PATH`.

Versioned macOS, Linux, and Windows x86-64 archives are also available from the
[GitHub release](https://github.com/SerenitySoftware/deliveryboy/releases)
(current release `v0.4.5`). Delivery Boy builds and tests the macOS and Linux
archives on the release operator's machine, cross-builds the Windows x86-64 zip
locally in Docker with MinGW (unsigned and untested on Windows), and uploads all
archives after pushing the release tag. Each release includes SHA-256 checksums.

The `deliver` CLI collects no telemetry or usage data; it only connects to the targets, tools, and optional Slack webhook you configure in `.deliver.yml`. This site counts page views with PostHog and Fathom, and copied install commands and clicks to the CLI source with PostHog. Neither sets cookies, stores anything in your browser, or keeps your IP address, and nothing records your session.

The planned Homebrew command for macOS and Linux is **not yet available**:

```bash
brew install serenitysoftware/tap/deliveryboy
```

The tap repository still needs to be created and published. Use Cargo or a
release archive for now. WinGet packages will follow.

Do not copy a binary from an untrusted source. Check its release checksum before
running it.

### Windows x86-64

Starting with `v0.4.1` (current release `v0.4.5`), each GitHub release ships
`deliveryboy-<version>-x86_64-pc-windows-gnu.zip`, cross-built locally in Docker
with MinGW. Download the zip and `SHA256SUMS` from the
[GitHub release](https://github.com/SerenitySoftware/deliveryboy/releases), then
run this in PowerShell with that release's version (for example, `0.4.5`):

```powershell
$archive = 'deliveryboy-<version>-x86_64-pc-windows-gnu.zip'
$entry = Get-Content SHA256SUMS |
  Where-Object { $_.EndsWith("  $archive") }
$expected = ($entry -split '\s+')[0]
$actual = (Get-FileHash $archive -Algorithm SHA256).Hash
if (!$expected -or $actual -ne $expected) { throw 'Checksum mismatch' }
Expand-Archive $archive -DestinationPath "$env:LOCALAPPDATA\DeliveryBoy"
& "$env:LOCALAPPDATA\DeliveryBoy\deliver.exe" --version
```

Add `%LOCALAPPDATA%\DeliveryBoy` to your user `PATH`. Deployment commands still
need a POSIX `sh` on `PATH` (such as Git for Windows) and the tools your release
calls. Native Windows deployment support and a local Windows smoke test remain
incomplete; building the zip does not prove those work. Downloads are unsigned:
checksums detect damage, but do not prove who built a file.

## Detect your project

From the repository you want to deploy:

```bash
deliver init
```

Delivery Boy detects supported project shapes and shows the config it would write. Detection is a starting point, not proof that the generated release matches your production setup. Review it, then run:

```bash
deliver init --write --host your-server.example.com --dir /var/www/your-app
```

## Preview the release

The plan command compiles the full release without running it:

```bash
deliver validate
deliver plan
deliver deploy --dry-run
```

`plan` prints the ordered steps. `--dry-run` walks every phase but makes no changes.

## Check the target

```bash
deliver preflight
```

Preflight checks the required local tools, input files, secrets, SSH access, and the tools the release will run on the server — Docker and `docker compose`, nginx and `systemctl` — in one ssh call per host. When it fails, the release has not built, uploaded, or changed anything.

Commands you write yourself (`ssh:` steps, a vhost `script:`) are not inspected, so confirm the target has whatever those call. Certbot is not checked: the nginx deployer installs it when it is missing.

## Deploy

Commit your work, review `deliver plan`, then run:

```bash
deliver deploy
```

Delivery Boy asks which release version you are shipping when `HEAD` is not tagged and your config uses tags for release versions. It builds locally, stages the result, activates it, and runs the checks from your config.

## Roll back

For release-based file and site deploys:

```bash
deliver rollback
```

Delivery Boy points the live path at the prior complete release. A failed check during a deploy triggers the same rollback on its own.

Next: [write your configuration](/docs/configuration/), review the [command reference](/docs/commands/), or read the [safety guide](/docs/safety/).
