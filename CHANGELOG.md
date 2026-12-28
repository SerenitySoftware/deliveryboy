# Changelog

## 0.6.1 — 2026-12-28

### Changed

- Snapshot and roll back S3 `macos-app` appcast feeds when verification fails, and treat a secret `archive_prefix` as a secret S3 field (#110).
- Disable `core.fsmonitor` for git commands in scratch deploy worktrees and the `macos-app` clean-tree check so short-lived checkouts do not spin up or wait on fsmonitor daemons (#109).

## 0.6.0 — 2026-12-26

### Added

- Add shared S3-compatible object-storage publishing (`s3:`) for `files`, `hugo`, and `macos-app` (`publish.s3`), supporting AWS S3, Cloudflare R2, DigitalOcean Spaces, and MinIO with `{secret:NAME}` credential redaction, custom endpoint checksum compatibility, cache headers, optional `macos-app` `archive_prefix` uploads with `head-object` verification, schema validation, and docs (#107).

## 0.5.0 — 2026-12-26

### Added

- Add a `terraform` deployer that runs Terraform or OpenTofu `init`, `plan`, and `apply` on a `method: local` target (#101).
- Refuse Terraform destroy or replace plans unless `allow_destroy: true`, and write `outputs_file` from `terraform output -json` with mode `0600` (#102).
- Check `terraform` services in `deliver preflight`: the root and its var and backend files exist, env secrets resolve, the binary answers `version`, and `init -backend=false` plus `validate` pass within a time limit. `preflight_init: true` runs a full `init` instead (#103).
- Record Terraform apply history in `.deliver/history.tsv` for `deliver status` and `deliver history`, redact secrets in `deliver plan`, and explicitly refuse automatic `deliver rollback` for Terraform services (#104).
- Detect Terraform roots in `deliver init` with a `method: local` target scaffold, document the `terraform` deployer in the public docs, and add `examples/terraform/.deliver.yml` (#105).

### Changed

- Add a pricing page and align Teams signup and billing copy on the public docs site (#97, #99, #100).

### Fixed

- Retry macOS `openrsync` exit 16 on dropped tarball uploads (#98).

## 0.4.5 — 2026-12-17

### Added

- Add `deliver unlock`, which removes a deploy lock only when its owner file names this machine and the recorded deploy process is no longer running. A lock held by another machine, or by a `deliver` process that is still running, is left in place (#92).
- Add `transport: ssh-layers` for Docker Compose image deploys. Locally built layers are served from a loopback registry over an SSH tunnel, so the target pulls only layers it does not already have (#90).
- Count docs-site page views with cookieless PostHog in production builds (memory persistence, no autocapture or session recording, URLs without query or fragment) and record install-command copies and links to the CLI source. The CLI itself still sends no telemetry (#87).
- Also count docs-site page views with Fathom. Install-command and CLI-source events stay in PostHog (#88).

### Changed

- Serialize heavy image uploads on one machine so concurrent `deliver` runs do not upload at once, and reclaim a lock whose process has exited (#90).
- Skip `scp` compression when every non-recursive file is already compressed (#90).
- Make Docker Compose tarball uploads resumable with rsync into a `.part` file, then rename it into place. Unchanged images are gzipped deterministically so a surviving partial file can resume (#91).
- When a plan runs Docker locally, preflight checks that the daemon answers (`docker info`, 10 second limit) before remote steps. `deliver deploy --dry-run` skips that live probe (#94).

### Fixed

- Retry rollback steps and deploy-lock release on transient SSH drops, remove partial uploads when an upload fails or is interrupted, and print the exact manual recovery command when retries run out (#92).
- Repeat the failed step name after rollback output so the step that failed stays visible (#94).
- Scope `deliver history` and `deliver status` to the app and service on each `.deliver/history.tsv` row, so a deploy that shares a target directory is not shown as another app's release. `deliver validate` warns when a sibling config targets the same host and directory (#93).

## 0.4.4 — 2026-12-14

### Added

- Add clean-machine install, upgrade, uninstall and validation tests (#71).
- Add a composite GitHub Action (`action.yml`) that installs a checksum-verified
  `deliver` release and runs a command in a workflow; see
  `docs/github-action.md` (#70).

### Changed

- Keep idle SSH sessions alive by default during silent remote commands
  (`ServerAliveInterval=30`, `ServerAliveCountMax=6`); a value already set in
  `ssh.options` is left as written (#85).
- Reuse prebuilt cross-toolchain images in release builds (#84).

## 0.4.3 — 2026-12-07

### Added

- Add maintenance pages for managed nginx releases (#74).
- Add `exec` for running commands on a single live release (#73).

### Fixed

- Stop recompiling the published crate during publish and verify (#80).
- Fix incomplete and changed-tag Compose rollbacks (#75).

### Changed

- Disable `core.fsmonitor` on git subprocess helpers (#82).
- Print and record per-step execution duration (#81).
- Keep compiled Cargo dependencies across release steps (#79).
- Update public CLI docs for 0.4.x and add site support, privacy, and favicon (#78).
- Cross-compile the Linux `x86_64` release binary without emulation (#77).
- Build the five local release targets in parallel (#76).
- Run release checks beside builds and validate packaging first (#72).

## 0.4.2 — 2026-12-04

### Added

- Remote-checkout Compose deployments can roll back. `deliver deploy` can
  print JSON (`--json`), takes `--sha`, and honours `ssh.known_hosts`.

### Changed

- CI runs on `main` and pull requests only, and replaces a run that a newer
  push supersedes.

## 0.4.1 — 2026-12-02

### Added

- Homebrew installs come from a formula generated from a published release
  (`task homebrew:update VERSION=…`), with repeatable package checks: a
  generator test, an install-test-audit-remove run in a temporary local tap
  on macOS, and a disposable Homebrew container on Linux.
- Shell completions suggest the project's service and target names as well
  as commands and flags.
- `deliver status` shows nginx ingress and certificate health in its
  readback.
- `deliver logs` can print NDJSON, one JSON object per log line, for tools
  to read; closing the output stops the log commands it started.

### Changed

- Log discovery for nginx finds each vhost's logs from the installed
  configuration instead of assuming default paths, and skips nginx logs
  that go to memory.
- `deliver status` reports the live Compose containers' state (including
  restarts) and flags images that have drifted from the release.
- `deliver validate` also checks deployer configs, verify checks and
  disabled services. An OS mismatch for a `macos_app` target is a warning.
- `deliver logs` redacts resolved secrets from the output it streams.

### Fixed

- Compose projects whose files sit at a repository-relative path now ship
  and roll back with the right layout.

### Build

- Local CLI releases include the Windows binaries.

## 0.4.0 — 2026-11-18

### Changed

- `deliver deploy` builds and ships a release's commit, not the folder it runs
  in. `deliver deploy --version 1.2.3` releases the commit `v1.2.3` already
  names — tag main, then deploy — or, when the tag does not exist yet,
  HEAD's commit, which it tags once the release is live. That commit is
  checked out cleanly with `git worktree` in Delivery Boy's scratch directory,
  with its own `.deliver.yml`, and every step runs there, so uncommitted or
  untracked files, another branch or a detached HEAD in the checkout no longer
  matter and never ship. A release used to build from the working tree, and
  refused a dirty one ("working tree is dirty — commit before tagging a
  release"), so releasing an approved commit meant cleaning or switching the
  checkout, or making a worktree and linking `.env.deploy` into it by hand.
  Secrets providers (a gitignored `.env.deploy`), a relative `ssh.key` and a
  relative `method: local` target `dir` are still read from the checkout. A
  `--version` whose tag names another commit releases that commit; a number
  chosen at the prompt is a new release of HEAD and is refused when taken.
  `versioning.branch` and `require_pushed` now ask whether the release
  commit is on the branch and pushed, wherever the checkout stands; `from:
  commit` and `commit-count` deploys still build the working tree and keep
  the old checkout rules. A file the config ships has
  to be committed (or built by a step) to be in the release; preflight says
  when it is only in the checkout. `deliver clean` also forgets the clean
  copies of releases that were killed mid-run.

### Added

- A failed HTTP check says why: the status it got against the one expected,
  a redirect's destination, or curl's reason for failing, instead of only the
  expected status. URLs lose userinfo, query and fragment, registered secrets
  are scrubbed, and each message is bounded. `verify.http.follow_redirects`
  and Compose `health.follow_redirects` opt in to following redirects and
  comparing the final response (default `false`); success is still an exact
  status match.
- `files` and `hugo` releases to a `method: local` target on macOS activate
  and roll back with the system `/bin/mv`; GNU coreutils is no longer needed
  there. A live path that is not a symlink is refused before the swap. SSH
  targets still use GNU `mv -T` on the remote host.
- Preflight validates a `docker-compose` service's project locally with
  `docker compose config --quiet`, over a scratch copy laid out as the
  target's root with the rendered `.env` (0600, removed afterwards). A Compose
  file that exists but does not parse or merge used to get as far as `start
  services` — after the live config was overwritten — and that step's undo
  re-ran the same broken file, so the automatic rollback failed with it. It
  now stops the run before the image is built; unset `${VAR}` interpolations
  are warnings. Skipped with a warning when `docker compose` is not installed
  locally, or when the project reads an env file the deploy does not render.

### Fixed

- A release number can no longer ship a commit other than the one its tag
  names. Deploying a commit older than the newest tag — a bisect, a redeploy
  of last week's commit, a hotfix branch — was offered exactly the number
  that was taken, shipped under it, and only then said "not tagged", so the
  target recorded a version git maps to a different commit; with `tag.push`,
  a tag a colleague had pushed to origin was invisible until a fetch, and the
  deploy ended with a rejected push. The version prompt now skips a taken
  number and offers the next free one (`patch v1.0.2 (v1.0.1 is already on
  d67382e)`), and refuses a typed one before anything ships; `--version`
  releases the commit its tag names (see Changed). The name checked is the
  one `tag.name` renders; with `tag.push` the remote is asked once, a tag
  only the remote has is refused until fetched, and a remote that does not
  answer is a warning. `deliver plan --version` reports the finding as a
  warning.
- A `method: local` target on Windows deploys to its `dir`. The dir is
  spliced into `sh`, which read the backslashes in `C:\…` as escapes:
  `mkdir -p` and `cp` succeeded against a mangled relative path, and the
  deploy exited 0 with nothing in the target dir.
- `verify:` checks `contains:` and `remote_file:` pass their text and path to
  the shell verbatim. Both were spliced into hand-written single quotes, so a
  `text:` with an apostrophe (`it's live`) broke the quoting and failed a good
  release — which the deploy then unwound — and a `text:` starting with `-`
  was read as a `grep` flag.
- Two apps deploying `nginx-vhost` services to one host no longer interleave
  on the shared nginx. The deploy lock is per app, so their `sites-available`
  writes, `nginx -t` and reloads could race, and one app's failed `nginx -t`
  rolled back while the other's edit was in the file being tested. The vhost
  install, its undo, the certbot bootstrap and the closing reload now hold a
  host-wide lock at `/var/lib/deliver/nginx.lock` for that step only: a second
  app waits (up to three minutes, saying whose window it is in), a holder older
  than ten minutes is broken as stale, and a host where the lock cannot be
  created runs the step unserialized with a warning.
- A deploy lock that could not be created is no longer reported as "a deploy
  is already running" by "an unidentified run". On a target without `sudo`, or
  where `sudo` wants a password, the failed `mkdir` used to read as
  contention, and `--force` repeated it. The deploy now stops with
  `could not create the deploy lock on <target> [<host>]:<dir> — <error>` and
  the fix (`sudo: false` for a root login, or a passwordless `sudo`), and
  preflight catches the same case earlier: `sudo is not installed` or `sudo
  needs a password` on a target that uses it.
- `deliver verify` runs on an untagged commit. It resolved a release like
  `deploy --yes`, so on a feature branch, after pulling untagged work, or after
  a `--version` deploy with tagging off it said "tag the commit" and ran no
  checks. It now reads the live release from the target and reports it, falling
  back to `HEAD`'s own (`untagged`). It also no longer runs the post-success
  tag step: on a tagged `HEAD` with `tag.push`, checking the live release used
  to push the tag. Its summary says "verify complete", not "deploy complete".
- A first release of a `files`/`hugo` or `docker-compose` service whose checks
  fail is now taken down instead of left live. The undo looked for a previous
  release, found none, and failed — "rollback FAILED … resolve by hand" — while
  the failed release kept serving and `deliver status` called it live. Now the
  `files` undo removes the live symlink and a Compose first release (one with
  no Compose file on the target before it) is brought down with
  `docker compose down --remove-orphans` and its shipped config removed; both
  append a `none` rollback row, and `deliver status` says "nothing deployed
  yet". `deliver rollback`, dry run included, refuses a service with nothing
  before its live release: `nothing to roll back to — this is the first
  release`.
- A failed deploy no longer leaves a new `nginx-vhost` serving the previous
  release. The install step restored the old vhost only when `nginx -t` or the
  reload itself failed, so when a later step — a `verify:` check, say — failed,
  the automatic unwind put the app back and said "the target is back on its
  previous release" while nginx kept the new configuration; a first install
  whose reload failed also stayed enabled. The vhost being replaced is now kept
  at `.deliver/nginx/<site>.previous` on the target, and the step's undo puts
  it back (or removes a first install) and reloads nginx — after a failed
  step, on Ctrl-C, and on `deliver rollback`, which no longer calls a
  vhost-only config not rollback-able.
- A `macos-app` release that fails its own verification no longer stays
  published. The deployer had no undo, so a failed check printed "nothing to
  roll back" while the appcast every Sparkle client polls already advertised
  the build, and `deliver rollback` on a macOS-only config said nothing was
  rollback-able. The live `appcast.xml` is now copied to
  `.deliver/macos-appcast/` on the target before publishing, and the undo puts
  it back — or removes the feed when there was none. DMGs stay published, and
  a client that already updated keeps the build.
- A `deliver release deploy` that fails before it stops writers leaves them
  running. Any failure after image publishing began deactivated every
  `writers:` app, so a dropped `docker push`, an expired registry login or a
  refused `infrastructure` hook took production offline on the old,
  still-valid release. Writers are now held only once the `stop-writers`
  phase has begun; an earlier failure still records a `failed` event, keeps
  the leases and spends the release ID, and says `writers: untouched — the
  running release is unchanged`. Ctrl-C during `release deploy` now takes the
  same failure path instead of killing the process with nothing recorded.

- A release that runs longer than `lock.stale_after` keeps its lock. Staleness
  was the age of a stamp written once at acquire, so an hour-long release — a
  notarization wait, a slow `docker build`, a long `soak:` — was taken over as
  abandoned while it was still live, and its exit then removed the other run's
  lock without a word. The lock is now refreshed before every step and every
  soak round, and a run releases only a lock that still names its own deploy
  id, saying so when another run has taken it over. A single step longer than
  the window can still be taken over. A lock directory with no owner file is
  left alone by a refresh rather than reported as another run's.

- A failed `verify:` can always be unwound, whatever `keep_releases` says.
  The `files`/`hugo` prune ran before the service's checks and kept the
  newest N by name with no regard for the release `.deliver-previous`
  names, so with `keep_releases: 1` — or after `rollback --to` had landed
  on the oldest retained release — it deleted the only directory the undo
  could go back to, one step before the check that needed it, and the
  failed release stayed live. The prune is now a cleanup step (after
  verify, skipped on failure) and always spares the live release and the
  one the marker names. `keep_releases` still means N releases by name.

- A rollback that fails is reported as one. The deploy summary counted only
  undos that succeeded, so a failed undo printed "no reversible step had
  run, so nothing needed rolling back" while the target sat on the failed
  release. It now reads `rollback FAILED for N step(s) — resolve by hand;
  `deliver status` says where each service stands`.

## 0.3.0 — 2026-10-10

### Added

- An opt-in `deliver release` Azure path with local Task/command producers,
  hash-pinned private artifacts and check receipts, cross-machine Blob leases,
  immutable version reservations, ACR digests, Container Apps jobs/revisions,
  migration guards and separate Static Web Apps publication. Failed migrations
  retain locks and recovery evidence; no database or code rollback runs.
  Includes a ThankTank integration contract without changing that project.

- Preflight checks that every name a certificate will be issued for
  resolves to the target. A name that does not resolve, or resolves
  elsewhere, prints `! example.com resolves to 203.0.113.9 — target … is …`
  before the temporary ACME vhost goes in and before a failed authorization
  is spent. `preflight: {dns: fail}` on a target stops the run instead, and
  `dns: skip` turns it off; wildcards are not looked up, and a dry run skips
  it with the other remote checks.

- A Compose rollback restores the config, not just the image. Each
  `docker-compose` deploy copies the live Compose files, `include:` paths and
  `.env` into `.deliver/config/<deploy-id>/` on the target before overwriting
  them; the automatic unwind and `deliver rollback` put them back before the
  previous image comes up. Snapshots follow `backup.keep` (default 10). A
  pull-only project, which had no undo, now rolls back by restoring its
  config and running `up -d`.

- A dotenv secrets file git can see is caught. When a `file:` provider's
  path is committed, `deliver secrets`, `preflight` and `deploy` print
  `✗ .env.deploy is committed to git` with the fix and exit `2`; a file that
  is present but not in `.gitignore` gets a `!` warning. `sops:` files and
  paths outside the repo are not checked. `deliver init`'s env-file note now
  says the provider file belongs in `.gitignore`.

- Ctrl-C during a deploy unwinds the target instead of abandoning it. The
  step in flight stops with the keypress and counts as failed: later steps and
  services do not run, the reversible steps that already succeeded are undone
  in reverse, the deploy lock is released, the `failed` notice names
  `interrupted at <step>`, and `deliver` exits `1`. A second Ctrl-C during the
  unwind abandons it and says so. A soak window and `http` check retries stop
  waiting at once. `fleet deploy` stops after an interrupted repo even with
  `--keep-going`. Dry runs and read-only commands are unchanged.

- `deliver rollback` previews, confirms, verifies, records and announces, the
  way `deploy` does. It reads the target first and prints both ends per
  service (`web: live … (v0.2.0) → back to … (v0.1.0)`), asks before acting
  (`-y` skips it, `--dry-run` changes nothing), appends a history row marked
  `rollback` so `deliver history` tells it from a re-deploy, runs the restored
  services' verify and health checks (exit `1` if they fail), and sends a
  `rolled_back` notice — a new notification event, on by default. `--to`
  gets the same. It no longer announces a "deploy version" it will not deploy.

- `--target NAME` picks which of the config's targets a run is aimed at, so
  one `.deliver.yml` ships to staging and then the same commit to production.
  It replaces `defaults.target` for services without their own `target:` (a
  service that pins one keeps it, and the run says so), must name a target the
  config defines, and is echoed in the "Loading configuration" phase and the
  release confirmation. Global, so it works with `plan`, `preflight`,
  `deploy`, `verify`, `status`, `history`, `logs` and `rollback`; `fleet`
  refuses it.

- Preflight checks a `docker-compose` service's Compose files (`files:`, or
  `docker-compose.yml` when unset) and each `include:` exist in the repo, so a
  misspelled `docker-compose.prod.yml` stops the run in seconds instead of at
  `scp`, after the image build.

- Compose backups are pruned. A `docker-compose` service with a `backup:` block
  used to keep every pre-deploy database dump and volume archive forever; now
  `backup.keep` (default 10) keeps the newest of each kind — the dump and each
  volume counted separately — as a cleanup step after a successful deploy, so
  it can never fail one and a failed deploy prunes nothing. `deliver status`
  (and `status --json`) name the newest backup and the count.

- A soak window on `verify:`. `soak: {for: 5m, every: 30s}` on a service keeps
  `deliver deploy` attached once every service has shipped and re-runs that
  service's checks on the schedule, printing a line per round. A check that
  fails inside the window fails the release and unwinds through the same
  rollback as a check that failed on arrival, and the release is not tagged —
  so the container that answers one probe and dies ninety seconds later is a
  failed deploy rather than a green one. `deploy --no-soak` skips every window;
  `deliver verify` never soaks; `deliver plan` and `plan --json` show the
  window, and a dry run describes it without waiting. Off unless a service asks
  for it.

- `deliver init --from-workflow <path>` scaffolds `.deliver.yml` from a GitHub
  Actions workflow: jobs become `commands` services, `run:` steps become
  `command:` steps, an `appleboy/ssh-action` script becomes an `ssh:` step and
  its host, user and port the target, `appleboy/scp-action` an `scp` command,
  `docker/build-push-action` the `docker-compose` service, `secrets.*` the
  `secrets:` block, and `on: push: tags:` a tag release. Every step it could
  not carry over is listed with its reason rather than dropped, and runner
  setup is listed as skipped.

- A JSON Schema for `.deliver.yml`, so an editor catches a mistyped key while
  the file is being written instead of `deliver validate` catching it
  afterwards. `deliver schema` prints it; the docs site publishes it at
  `https://deliveryboy.app/schema/v1.json`; and `deliver init` starts the file
  it writes with the `# yaml-language-server: $schema=…` line that VS Code,
  Zed, Helix and Neovim's YAML servers read. The schema is exactly as strict as
  the loader on the file's own structure (targets, `ssh:`, services,
  `versioning:`, notifications, `logs:`), requires what each deployer's plan
  requires (`src` for `files`, `steps` for `commands`, `appcast.url` for
  `macos-app`), and describes the rest of each deployer's `config:` without
  refusing keys it does not list. Tests hold the schema to the loader in both
  directions: every config in the test suite, the README and the docs that
  loads must satisfy it, and a field added to the config types without the
  schema learning it fails.

- `deliver preflight` (and the preflight every `deploy` runs) checks the tools
  the target itself has to run, not only the local ones. A fresh or
  post-upgrade host used to pass preflight, build, ship, and then die at
  `docker compose up` or `nginx -t` with artifacts left behind. Each deployer
  now declares the remote binaries its steps call — `docker` and `docker
  compose` (probed as `docker compose version`, since the plugin can be
  missing where `docker` is not), `nginx` and `systemctl`, `tar`, `curl` for an
  on-target health check — and preflight asks for all of them in one ssh call
  per host, with the sbin directories on `PATH` so a deploy user finds what
  `sudo` would. Declared rather than parsed out of the shell: the certbot step
  installs certbot when it is absent, so reading its text would report a
  missing tool on exactly the host it is written to fix. Commands the operator
  wrote themselves are not inspected.

- `deliver deploy` shows the commit range it is about to ship. After preflight
  it reads the sha each target recorded for its live release — the same
  `.deliver/history.tsv` record `deliver status` reads — and lists
  `git log <live>..HEAD`, so the confirmation for a tag found on `HEAD` reads
  `Deploy release v1.2.3 (abc1234), shipping 7 commit(s) since live v1.2.2
  (def4567)?` instead of asking blind. A re-deploy of the live commit, a deploy
  that moves the target backwards and one that drops live commits from another
  branch are each named as such. The confirmation moved from before compiling
  to after preflight so it can carry the range; compile and preflight change
  nothing, so declining still leaves the target untouched. A dry run reads only
  `method: local` targets, matching preflight skipping remote reachability, and
  an unreadable target or a live commit the clone lacks prints a line rather
  than failing the deploy.

- `deliver deploy` and `deliver rollback` hold an advisory lock on each target
  for the length of the release. The model is an atomic symlink swap into
  `releases/<stamp>` on a single shared host, and nothing serialized two runs
  against it: a CI release and a hand-run deploy, two operators, or a `rollback`
  fired mid-swap interleave their swaps, restarts and health checks, and the box
  can end up running one release's artifact behind another's config with
  `verify:` passing against whichever won. A second run now refuses with the
  holder, services, release and how long ago it started. The lock is a `mkdir`
  beside the target directory — never underneath it, since for a service that
  serves the release root `dir` is the symlink the deploy is about to swap — and
  it is released in `Drop`, so the abort paths and the rollback unwind give it
  back without each caller remembering to. It is taken after the last prompt and
  immediately before the first mutating step, so it is never held while a human
  reads a diff. `--dry-run` and `deliver verify` change nothing and take no
  lock; `--force` takes a lock another run still holds; a lock older than
  `lock.stale_after` on the target (default one hour, `0` to disable) is treated
  as abandoned and taken over, because a Ctrl-C kills `deliver` outright. A lock
  that cannot be taken at all — no route to the host, an uncreatable directory —
  prints a line and the deploy continues: that is not evidence of a concurrent
  release, and failing closed on it would turn an unrelated permission problem
  into a failed deploy.

- `deliver init` scaffolds a `verify:` block for every deployer it writes, and
  `deliver plan` names the services that have none. A failed check fails the
  deploy and triggers the rollback `exec.rs` unwinds — the CLI's single best
  safety property — but it was opt-in YAML scaffolded for exactly two
  deployers, so a `docker-compose`, `files` or `macos-app` service written by
  `init` shipped blind and could never roll itself back. Every default is now
  derived from something `init` was actually told: the site root on `--host`
  for `hugo` and `files`, the appcast URL it just wrote for `macos-app`, and
  for `docker-compose` a container-up probe built from the same `-f` files and
  `-p` project the deployer will bring the project up with. What it still
  cannot know is a note under the finding rather than a guess inside the check.

- `deliver fleet preflight|deploy|status` runs one command across every repo in
  `deliver.fleet.yml`, which is a list of repo paths relative to itself. The
  founding case is ~8–10 apps on one host, and every command until now operated
  on one repo, so "deploy everything" or "what is live across the fleet?" meant
  N invocations. Each repo is *entered* and the existing per-repo command runs
  there — discovering that repo's own `.deliver.yml`, resolving that repo's
  release, and running relative commands against that repo's files — because a
  local `command:` step inherits the process's working directory, so anything
  less would silently run one repo's build in another repo's directory. The
  fleet file is found by walking up from the current directory (past a `.git`,
  unlike config discovery, since it lives above the repos it lists);
  `--repo NAME` narrows by directory name or the path as written, and a
  selector that matches nothing stops the run rather than quietly running a
  smaller fleet. `fleet deploy` stops at the first failure and reports the rest
  as `not attempted` (`--keep-going` runs them anyway); the reads never stop
  early. Every run ends with a per-repo summary and exits with the worst code
  any repo returned. A loop, not a scheduler: no state, no daemon, no
  cross-repo dependency graph.

- `deliver logs [--service S] [--follow] [--tail N]` tails what the deploy is
  running, closing the operational loop next to `status`/`history`: deploy →
  see what is live → watch it run, without an ssh session. A `docker-compose`
  service is tailed with the deploy's own compose invocation — the same `-f`
  files and `-p` project it brought the containers up with, declared by the
  deployer on the step that records the deploy, so the tail cannot drift from
  what was started. Every other service says where to look with a `logs:`
  block (`unit:` for a systemd unit, `files:` for log files, `command:` for
  anything else), because a `files` or `hugo` release is served by a web server
  Delivery Boy never configured and a guessed path would be wrong on half of
  the hosts this tool targets; a service with neither is reported and exits
  `2`. A `logs:` block wins over the deployer's own answer. Following tails one
  service at a time rather than interleaving two streams. Read-only, and the
  command is printed before it runs.

### Fixed

- A `docker-compose` deploy to a `method: local` target can roll back. The
  build runs on the target's own Docker daemon and moved `:latest` to the new
  image before the outgoing one was tagged `:rollback`, so an unwind
  re-tagged the failed release over itself and reported success. On a local
  target the outgoing images are now marked before the build.

- A Compose project with several `images:` rolls all of them back. Only the
  first image used to get a `:rollback` tag, so a failed deploy brought the
  previous `api` back up beside the new `web` and `exporter` while saying the
  target was on its previous release, and `transport: registry` pulled only
  the first image. Every shipped image is now marked before the new ones
  land, the undo re-tags all of them or, when any `:rollback` is missing,
  changes nothing and names it, and the registry transport pulls each one.
  A single `image:` compiles to the same commands as before.

- The automatic unwind after a failed step is recorded in `history.tsv`.
  The failed deploy used to stay the newest row, so `deliver status` on a
  Compose service read the release that had just been rolled back as live,
  and `deliver rollback` offered to go "back" to what was already running.
  The `files`/`hugo` and `docker-compose` undos now append a `rollback` row
  for the release they restored, once the target has been moved back and
  only when this run's own deploy row exists.

- The `docker-compose` deployer quotes every value it writes to `.env`.
  Unquoted, Compose interpolated `$` and read ` #` as a comment, so a
  secret like `x7$Kq9pL` reached the container as `x7`. Values are now
  single-quoted (double-quoted with `\`, `"` and `$` escaped when the value
  holds a single quote), and a value containing a newline fails the plan
  by name instead of shipping a file Compose cannot read.

- The live-config diff no longer prints a rotated secret's old value. Only
  values this run resolved were elided, so the retired one printed in full
  on the live side — in a terminal, and in a `deploy -y` CI transcript. In a
  file whose rendering carries a secret, a line shaped like the new one
  prints `[NAME: value changed]` and any other removed line prints as
  `changed (value hidden)`.

- `deliver deploy --yes` and `deliver verify` on an untagged `HEAD` exit `2`
  instead of `0`. Both printed "no release to deploy" and stopped, but a CI
  job running `deploy -y` on an untagged commit went green having shipped
  nothing, and `verify` reported a live release as good without running a
  single check — although the docs already said `--yes` does not invent an
  untagged release and listed `2` for a release guard. An interactive deploy
  whose version prompt is declined is still a cancel, and still exits `0`.

- A `files` service whose `src:` is its `build:` output failed its first deploy
  from a clean checkout — the shape `deliver init` scaffolds for every
  front-end. Packaging was decided by testing `src` on disk when the plan was
  compiled, before the build that creates it had run, so the plan was a plain
  `scp` of a path that did not exist instead of the package/stage/activate
  release; and preflight reported the missing output as a missing input file.
  With `build:` configured, `src` is now treated as the directory the build
  will produce (unless it names an archive), and preflight no longer demands it
  up front.

- The `docker-compose` deployer always built an image, so a pull-only Compose
  project could not be deployed. The `docker build` step was pushed
  unconditionally while `image.tag` and `image.context` defaulted to
  `{app}:latest` and `.`, so a project whose services only pull published
  images — Postgres plus Redis plus a prebuilt app image, an ordinary shape on
  a shared box — got a `docker build --platform linux/amd64 -t <app>:latest .`
  it never asked for: it failed when there was no Dockerfile, and shipped a
  meaningless image when one happened to be lying around. The build, save, ship
  and load steps are now skipped for a project with nothing to build, leaving
  the file ship, backup, `up -d`, health and record steps — the whole deploy
  for a project like that. The evidence is deliberately conservative, and a
  build is skipped only when every Compose file parsed and none of them wanted
  one: an `image:`/`images:` block, a Compose service with a `build:`, or a
  Compose service naming the tag this deploy produces all mean build, and so
  does a file that cannot be read. `build: true` / `build: false` in the
  service config overrides all of it. `deliver init` now leaves the `image:`
  block out when it can see nothing to build, instead of scaffolding one and
  warning about it.

- `deliver preflight` stopped at plan compile, so its one-pass report was cut
  short. The command's whole promise is that it "reports every problem it can
  find in one pass", and `preflight::run` is built that way — it collects
  problems rather than returning at the first — but the plan was compiled
  *before* it with the error allowed to escape to the top level. A config with
  one unresolvable secret therefore exited 2 with no tools line, no input-file
  line and no ssh line, so an operator who was also missing `hugo` or could not
  reach the box found that out one run at a time. A service that will not
  compile is now a finding like any other: the services that do compile still
  contribute their tool checks, the failing service's host is still probed
  (derived from the config, since the plan is what broke), and everything is
  reported together. `plan`, `deploy` and `rollback` are unchanged — one broken
  service is still a hard error there, with the same message.

- The one `verify:` check `deliver init` did scaffold hardcoded
  `url: https://EXAMPLE/`, so an operator who did not edit it got a check that
  fails on a *good* release — worse than no check at all, because it teaches
  that a red verify means nothing. It is now the host `init` was given.

- `nginx-vhost` provisioned certificates from the **unrendered** conf. Cert
  needs were derived by reading the conf off disk, while the `render:`
  substitution happened separately further down, so a vhost whose `server_name`
  came from a placeholder had its certbot steps built from the placeholder
  text — `certbot certonly … -d __SITE_DOMAIN__`, plus a temporary ACME vhost
  with the same name. Let's Encrypt refuses that name, and failed
  authorizations are rate-limited, so a repeated deploy could lock the account
  out of issuing the real certificate. Cert needs are now derived from the
  rendered text the install step will actually put on the target; a conf with
  no `render:` block still ships byte-for-byte and is still read from disk.

## 0.2.0 — 2026-09-16

### Added

- `deliver init` detects a built front-end and scaffolds the `files` deployer
  with its `build:` step. `files` has supported `build`/`build_dir`/`env`
  feeding the atomic release path all along, but nothing detected a JavaScript
  project, so a whole common app class dead-ended at "No known deploy strategy
  detected". Vite, Next.js, Astro, SvelteKit, Nuxt, Angular, Create React App,
  Vue CLI and Parcel are recognised at the repo root or in `apps/web`, `web`,
  `frontend`, `client` or `ui`. The install command follows whichever lockfile
  is present, the output directory is the framework's default unless the repo
  has been built and shows a real one, and the scaffold says plainly that
  build-time variables are baked into the bundle and need an `env:` block.
- `deliver rollback --to <deploy-id>` restores any release still retained on the
  target, not just the one step back `.deliver-previous` records — so a release
  that was itself bad can be skipped past. The ids are the ones `deliver history`
  prints. Every selected service is resolved against the target before anything
  is swapped: an id that is not retained is refused with the list of ids that
  are, an id already live is left alone, and if any service cannot be satisfied
  nothing is changed anywhere. A targeted swap rewrites `.deliver-previous`, so a
  plain `deliver rollback` afterwards steps back to where it came from.
- `deliver init` scaffolds the `docker-compose` and `macos-app` deployers. Both
  shapes were detected before but emitted no deployer, so a Compose-only repo
  dead-ended at "No known deploy strategy detected". The Compose `backup:` block
  is read out of the Compose file (its Postgres service, declared user and
  database, named volumes) and the macOS stub from the Xcode project or fastlane
  lane, with appcast URLs filled from `--host`. What `init` cannot work out is
  printed as a note rather than guessed at.
- `deliver status` and `deliver history` read back what is deployed: the release
  the live symlink points at, when it landed and from which commit, the retained
  releases, and the deploys recorded in `.deliver/history.tsv`. Read-only, one
  connection per target, `--json` for scripts. A target that cannot be read
  exits `1` rather than reporting an empty deployment.
- `deliver deploy` diffs the nginx vhost and Docker Compose file it is about to
  install against the ones running on the target, and asks before applying a
  change. The read is read-only and never fails a release; secrets are elided
  from both sides.

### Changed

- Secret values resolved from the provider chain are now redacted from every
  console path — `plan`, `plan --json`, step labels, rollback messages and
  error chains — as `[redacted:NAME]`.

## 0.1.0 — 2026-08-07

First public beta of the standalone `deliver` CLI.

### Added

- Config discovery and project detection through `deliver init`.
- Read-only release plans and JSON plan output.
- Local, secret, file, tool, and SSH preflight checks.
- Hugo, files, Docker Compose, nginx, macOS app, and custom command deployers.
- Ordered multi-service releases with per-service selection.
- Live checks and automatic rollback for reversible release steps.
- Clean-tree, branch, upstream, version, tag, and post-release notification
  controls.
- Environment, dotenv, SOPS, macOS Keychain, and 1Password secret sources.
- Self-hosted CLI releases through `.deliver.yml`, crates.io, and local macOS
  and Linux release builds uploaded to GitHub after tagging.
- Release-specific previews through `deliver plan --version`.
- Retriable `versioning.after_tag` commands for work that needs the final tag.
