---
title: "Deployers"
description: "Built-in release types and when to use them."
weight: 5
---

A deployer turns one service block into ordered steps. Deployers do not hide the commands: `deliver plan` shows the result before it runs.

## `hugo`

Build a Hugo site, package its output, and pass the release to the file deployer. Releases use new directories and an atomic live-path switch.

When `s3:` is configured, Delivery Boy builds the site and syncs `public/` directly to the bucket with `aws s3 sync` instead of packaging a tarball for an SSH target (see [Object storage (`s3:`)](#object-storage-s3)).

## `files`

Ship a file, directory, or prepared archive. Use it for static output and other complete artifacts that do not need a container.

A directory is packaged and released atomically. With `build:`, `src` is the build's output and is treated as a directory even before the first build has made it — so a fresh clone deploys the same way as a working copy — unless it names an archive (`.tar.gz`, `.tgz`).

When `s3:` is configured, Delivery Boy syncs a directory with `aws s3 sync` or uploads a single file with `aws s3 cp` directly to the bucket instead of shipping to an SSH target (see [Object storage (`s3:`)](#object-storage-s3)).

Old releases are pruned to `keep_releases` (default 5) after the service's `verify:` checks pass, never before them, and a failed release prunes nothing. The live release and the one `.deliver-previous` names are always spared on top of that count, so a rollback — automatic or `deliver rollback --to` — always has somewhere to go, even with `keep_releases: 1`.

Local file and Hugo releases on macOS use the built-in `/bin/mv` for activation and both forms of rollback; GNU coreutils is not required. SSH targets still use GNU `mv -T` on the remote host. This does not add remote macOS or native Windows release support.

Before a local macOS swap, Delivery Boy refuses an existing live path that is not a symlink, except for the first activation's directory migration. Keep other writers away from that path: a process outside Delivery Boy's lock can replace it between this check and the rename. The check cannot provide GNU `-T`'s refusal of a directory introduced during that interval. Established symlinks switch with one rename; the initial directory migration still has a gap.

## `docker-compose`

Build an image locally, ship it as a tarball, by layer diff over SSH (`transport: ssh-layers`), or through a registry, preserve the Compose files byte-for-byte, start infrastructure, run release commands, and check the live service.

With `transport: tarball` (the default), Delivery Boy ships the gzipped image archive via `rsync --partial --inplace` (without redundant compression) into a temporary `.part` path, retries transient connection drops with backoff, and renames the file to its final path only once the full transfer succeeds — so a dropped connection resumes where it left off and a half-sent file is never loaded as the image. With `transport: ssh-layers`, Delivery Boy serves the locally built image over an ephemeral loopback Docker Registry v2 endpoint tunneled through `ssh -R`. The target's `docker pull` skips every layer digest it already holds and downloads only the changed layers, without an external registry or a full-image tarball on disk. Heavy image uploads across concurrent `deliver` runs on the same machine automatically queue behind one another so parallel deploys do not contend for the same uplink, and `scp` omits `-C` compression when copying already-compressed archives (`.tar.gz`, `.dmg`, `.zip`, etc.).

A project whose services only pull published images is deployed without building anything: the config is shipped, the backup taken, the project brought up, checked and recorded. Delivery Boy builds when the service declares an `image:` block, when a Compose service has a `build:`, or when a Compose service names the tag this deploy would produce; `build: true` or `build: false` in the service config settles it either way. A Compose file that cannot be read or parsed is treated as building, since not knowing is not evidence of a pull-only project.

An `env_file:` block renders the `.env` from `literals:` and resolved secrets with every value quoted, so a `$`, a ` #` or a quote reaches the container exactly as written; a value containing a newline stops the plan, because Compose cannot read one.

A `backup:` block dumps the database and archives named volumes into `backups/` before anything is replaced. After a successful deploy each kind is pruned to its newest `keep` (default 10) — the Postgres dump and every volume separately — and `deliver status` names the newest backup and the count, so what there is to restore from is known before anyone opens a shell. A failed deploy prunes nothing.

```yaml
backup:
  database: {service: db, user: app, name: app}
  volumes: [app_media]
  keep: 10
```

Before the first file is overwritten, the live Compose files, each `include:` and the `.env` are copied into `.deliver/config/<deploy-id>/` on the target. Both ways back — the automatic unwind after a failed step and a later `deliver rollback` — put that config back before bringing the previous image up, so the old image never runs under the new release's files or secrets. Snapshots are pruned to the `backup.keep` count (default 10). A pull-only project has no image to swap; its files pin the images, so restoring the config and running `up -d` is its rollback. With no snapshot on the target (a release shipped by an older `deliver`), an unwind says so rather than appearing to succeed. A file a release adds is left in place, and so is a new file inside an included directory. Every image in `images:` gets its own `:rollback` tag and they are restored together — if any one is missing, the undo changes nothing and names it, rather than bringing up a mix of two releases — and `transport: registry` pulls each of them, not only the first.

## `nginx-vhost`

Install nginx configuration safely. The managed mode can prepare Certbot, issue or expand certificates, stage the vhost, run `nginx -t`, reload, and restore the prior configuration if validation fails. Before any of that, preflight checks that each certificate name resolves to the target (see `preflight.dns` on a target).

Before installing, it copies the vhost it replaces to `.deliver/nginx/<site>.previous` under the target directory (or records that there was none). A later step that fails, Ctrl-C, or `deliver rollback` puts that vhost back — or removes the new one on a first install — and reloads nginx, so the previous release is served by its own configuration.

### Maintenance during a release

```yaml
services:
  ingress:
    deployer: nginx-vhost
    config:
      conf: nginx/site.conf
      maintenance:
        health_path: /health
        retry_after: 120       # seconds; default 120
        # page: nginx/maintenance.html  # optional UTF-8 HTML, at most 64 KiB
  web:
    deployer: docker-compose
    maintenance: ingress
    config:
      files: [docker-compose.yml]
    verify:
      - http: {url: "https://example.com/health"}
```

The nginx and app services must use the same target. The health path must be an
exact path, such as `/health` or `/ready`, that the vhost already serves. Query
strings do not affect the exemption. `/` cannot be the health path. Set this to
the path your HTTP verification uses; nginx's normal health response passes
through, including an unhealthy response.

`maintenance: ingress` also works on a commands service that runs a migration.
It requires `verify` checks. Delivery Boy turns the switch on before any release
steps, including `pre`, and removes it after all services, verification, soak
windows and after-tag steps succeed. A dry run prints the changes and writes
nothing. A failure or interruption keeps maintenance on while app rollback runs
and prints the command to remove it. Manual `on`/`off` works without a release.

Delivery Boy adds a gate to each server block of the managed vhost. It reserves
`$deliver_maintenance` (including names with this prefix), `@deliver_maintenance`,
and internal status 599 for this handler. Visitors receive 503; app responses
with status 503 keep their normal handler when maintenance is off.
The gate turns off server-level file caching so the switch takes effect on each
request. Remove an existing server-level `open_file_cache` directive before
opting in; file caches inside locations can stay.
The HTML file path is relative to the repo. Delivery Boy embeds it in the vhost;
the switch lives beside the installed vhost, outside app releases, so
an app rollback cannot remove it. Script-managed nginx does not support this
option. This feature has no scheduler or page editor.

## `macos-app`

Build, sign, notarize, and publish a macOS app and Sparkle appcast. Delivery Boy calls the platform tools instead of replacing them.

This deployer needs the Apple signing and notarization tools on a macOS release host. Review its plan for the archive, appcast, and publish paths before the first live release.

Before publishing, it copies the live `appcast.xml` to `.deliver/macos-appcast/` under the target directory. A failed verify, Ctrl-C, or `deliver rollback` puts that feed back (or removes the feed when there was none), so clients stop updating into the build. Published DMGs stay in place, and a client that already updated keeps the new build.

When `publish.s3:` is configured, Delivery Boy first snapshots the live `s3://<bucket>/<prefix>/appcast.xml` (recording absence when the object is missing), then uploads the DMG, aliases, release notes, and extras, and only then uploads `appcast.xml`. A failed verify, Ctrl-C, or `deliver rollback` restores that snapshot with `application/xml; charset=utf-8` and `public, max-age=60, must-revalidate`, or removes the feed when there was none. Uploads set long-lived immutable cache headers on versioned artifacts and short `must-revalidate` headers on aliases and `appcast.xml` unless `cache_control` overrides them. Set `publish.s3.archive_prefix` to upload private `publish.archive` files (such as dSYMs) to a separate prefix and verify them with `head-object` (see [Object storage (`s3:`)](#object-storage-s3)).

## Object storage (`s3:`)

The `files`, `hugo`, and `macos-app` (`publish.s3`) deployers share one `s3:` block for publishing to AWS S3 and S3-compatible stores such as Cloudflare R2, DigitalOcean Spaces, and MinIO. Publishing runs locally using the `aws` CLI on `PATH` and requires no SSH target when all artifacts go to object storage.

```yaml
s3:
  bucket: example-downloads
  prefix: downloads/mac
  endpoint: https://<account>.r2.cloudflarestorage.com
  region: auto
  access_key_id: "{secret:R2_ACCESS_KEY_ID}"
  secret_access_key: "{secret:R2_SECRET_ACCESS_KEY}"
  # cache_control: "public, max-age=300"
  # delete: true                  # files/hugo directory sync only (default false)
  # archive_prefix: symbols/mac   # macos-app private archives (e.g. dSYMs)
```

| Key | Default | Description |
| --- | --- | --- |
| `bucket` | *(required)* | Target bucket name (must not contain `/`). |
| `prefix` | `""` | Optional key prefix inside the bucket. |
| `endpoint` | *(AWS default)* | Custom S3 endpoint URL. When set, Delivery Boy sets `AWS_REQUEST_CHECKSUM_CALCULATION=when_required` and `AWS_RESPONSE_CHECKSUM_VALIDATION=when_required` for compatibility with stores such as Cloudflare R2. |
| `region` | `auto` when `endpoint` is set | Region passed to `--region` and `AWS_DEFAULT_REGION`. |
| `access_key_id` | *(ambient AWS env)* | Access key ID passed via `AWS_ACCESS_KEY_ID`. Supports `{secret:NAME}`. |
| `secret_access_key` | *(ambient AWS env)* | Secret access key passed via `AWS_SECRET_ACCESS_KEY`. Supports `{secret:NAME}`. |
| `cache_control` | *(deployer default)* | Explicit `Cache-Control` header for uploaded objects. |
| `delete` | `false` | Pass `--delete` to `aws s3 sync` for `files` and `hugo` directory syncs. |
| `archive_prefix` | *(none)* | Optional private key prefix for `macos-app` `publish.archive` files. |

Credentials resolved from `{secret:NAME}` are passed through process environment variables and redacted from `deliver plan` output.

## `terraform`

Run Terraform or OpenTofu `init`, `plan`, and `apply` on a `method: local` target. Delivery Boy writes a binary plan file, then applies that same file so the apply matches the plan.

```yaml
targets:
  local:
    method: local
    dir: .

services:
  infra:
    deployer: terraform
    target: local
    config:
      dir: infra/terraform
      binary: terraform
      workspace: production
      var_files: [prod.tfvars]
      vars:
        app_version: "{version}"
      backend_config: [backend.hcl]
      env:
        AWS_PROFILE: example-prod
      lock_timeout: 5m
      allow_destroy: false
      outputs_file: "{work}/tf-outputs.json"
```

Non-local targets are refused: this deployer runs on the machine that runs `deliver`.

### Configuration keys

| Key | Default | Description |
| --- | --- | --- |
| `dir` | *(required)* | Repo-relative Terraform root directory. Absolute paths and `..` are refused. |
| `binary` | `terraform` | Executable to run. Set `tofu` to use OpenTofu. |
| `workspace` | *(none)* | Workspace selected or created with `<binary> workspace select -or-create <name>`. |
| `var_files` | `[]` | Repo-relative variable files passed as `-var-file=...` in order. |
| `vars` | `{}` | Variables passed as `-var=key=value`. Values expand `{version}`, `{release}`, `{deploy}`, `{sha}`, `{work}`, and `{secret:NAME}` (secret values are passed through a non-serialized process environment variable, never written into the plan string). |
| `backend_config` | `[]` | Repo-relative files or `key=value` entries passed as `-backend-config=...` during `init`. |
| `targets` | `[]` | Resource addresses passed as `-target=...` to `plan`. |
| `env` | `{}` | Environment variables for `init`, `workspace`, `plan`, destroy guard, `apply`, and `output`. Values expand `{secret:NAME}` and the usual templates. |
| `lock_timeout` | `5m` | State lock timeout passed as `-lock-timeout=...` to `plan` and `apply`. |
| `plan_file` | `{work}/{service}-tfplan` | Binary plan path written by `plan` and applied by `apply`. |
| `allow_destroy` | `false` | Allow a plan that destroys or replaces resources. When `false`, destroy or replace plans fail before `apply`. |
| `parallelism` | *(tool default)* | Integer `>= 1` passed as `-parallelism=...` to `plan` and `apply`. |
| `outputs_file` | *(none)* | Repo-relative or `{work}/...` path where `<binary> output -json` is written atomically with mode `0600` after `apply`. |
| `extra_args` | `[]` | Extra CLI arguments passed to `plan` and `apply`. |
| `preflight_init` | `false` | Run a full `init -input=false` (backend included) during preflight instead of `init -backend=false`. |

### Safety default (`allow_destroy`)

By default `allow_destroy` is `false`. After `plan`, Delivery Boy inspects `<binary> show -json` and refuses `apply` when any resource action includes `delete` (including replace). The error lists those resource addresses. Set `allow_destroy: true` only when that destroy or replace is intended.

### Outputs (`outputs_file`)

When `outputs_file` is set (repo-relative or under `{work}`, such as `{work}/tf-outputs.json`), a successful `apply` writes `<binary> output -json` atomically to that path with mode `0600`. Output values are never printed to the console. A downstream service using `needs: [infra]` can read that file during the same deploy; see [`examples/terraform/.deliver.yml`](https://github.com/SerenitySoftware/deliveryboy/blob/main/examples/terraform/.deliver.yml).

### OpenTofu (`tofu`)

Set `binary: tofu` to run OpenTofu instead of Terraform. The same `init`, `workspace`, `plan`, destroy guard, `apply`, `output -json`, and preflight checks run against `tofu`.

### Preflight, status, and rollback

`deliver preflight` (and the preflight phase of every deploy) checks each enabled `terraform` service before release steps run: `dir` exists and holds a `.tf` or `.tf.json` file; every `var_files` entry and every file-path `backend_config` entry is a file under `dir`; every `{secret:NAME}` in `env` resolves; the binary is on `PATH` and answers `<binary> version` within 10 seconds; and the configuration validates. Validation runs `<binary> init -backend=false -input=false` (skipped when `dir/.terraform` already exists) and then `<binary> validate -no-color`, each limited to 120 seconds, with no remote state access and no backend credentials. `init -backend=false` still installs providers and writes `.terraform` and the lock file under `dir`, so a first run needs the provider registry. Set `preflight_init: true` to run a full `init -input=false` (backend included, using `env` and `backend_config`) instead, which needs the backend credentials.

Each successful `apply` records a deploy row in `.deliver/history.tsv` under the local target directory so `deliver status` and `deliver history` report the last applied release and commit.

`deliver rollback` and `deliver rollback --to` refuse `terraform` services (exit code `2`): Terraform mutates external infrastructure state that cannot be rolled back by swapping symlinks. To undo an infrastructure change, revert the git commit and run `deliver deploy` forward, or recover Terraform state explicitly.

## `commands`

Run explicit local and SSH steps when a built-in deployer does not cover a small project-specific need.

```yaml
services:
  warm-cache:
    deployer: commands
    config:
      steps:
        - command: ./scripts/build-cache.sh
        - ssh: cd /var/www/example && ./bin/warm-cache
```

You can also place `pre` and `post` command steps around another deployer.

Command steps run with the rights of the local user or configured SSH user. Use fixed commands from the repository; do not build command strings from untrusted input.
