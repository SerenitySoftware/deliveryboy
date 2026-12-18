---
title: "Commands"
description: "Delivery Boy CLI command reference."
weight: 4
---

## Global options

Pass `--config PATH` before or after a command to use a specific config instead of searching from the current directory:

```bash
deliver --config ops/production.yml plan
```

Pass `--target NAME` to aim the same config at another of its `targets:` — ship to staging, look, then ship the same commit to production without editing the file:

```bash
deliver deploy --dry-run --target production   # what would this do to prod?
deliver deploy --target staging
```

It replaces `defaults.target` for this run, so every service without its own `target:` follows it; a service that pins its own target keeps it, and the "Loading configuration" phase says so. The name must be one the config defines, and it is echoed there and in the release confirmation (`Deploy release v1.4.0 (abc1234) to staging, …?`). It works with every command that reads the config — `plan`, `preflight`, `deploy`, `verify`, `status`, `history`, `logs`, `rollback` and `unlock` — but not with `fleet`, where each repo names its own targets.

`deliver --version` prints the CLI version. `deliver --help` and `deliver COMMAND --help` show the installed command surface.

## `deliver exec`

Run a program on one service's live target using the config's SSH user, key,
port and host checks:

```bash
deliver exec --target production web -- ls -la
deliver exec app --container api -- python manage.py migrate
deliver exec app --container api -it -- python manage.py shell
```

Put all program arguments after `--`. Each argument stays literal; use
`sh -c 'first && second'` when you want shell syntax. Normal runs close stdin,
scrub stdout and stderr through the existing secrets scrubber, and return 0 on
success, 1 on a command or connection failure, or 2 for config or usage errors.

For `files` and `hugo`, exec changes into the current release directory. Plain
file copies have no release directory and cannot use exec. Values in `config.env`
reach the command, with version placeholders taken from the live deploy record.
Target `sudo` applies to the command and its history writes.

For `docker-compose`, exec uses the deployed Compose directory, files and project
name. The command inherits the running container's rendered environment; exec
does not upload today's local environment or restart containers. It selects the
running Compose service with the same name as the Delivery Boy service, or the
only running service. With several choices, pass `--container NAME`.

`-it` requires a terminal and prints a warning: **raw terminal input and output
bypass the secrets scrubber**. Only use it when you accept that console bytes can
show secrets. Both flags must appear together.

Each attempt appends a start and exit record to `.deliver/exec-history.tsv`,
beside the service's deploy history (outside the served release). Records include
UTC time, a run ID, the local operator, SSH user, service, command arguments and
console mode. Known secrets are scrubbed before recording. An unwritable history
stops the command; a start without an exit means its outcome is unknown. Exec
records do not change the deploy rows shown by `deliver history` or `status`.
Commands can change live data, so choose them with the same care as a manual
console command. Exec accepts one service on one host; fleet exec is unavailable.

## `deliver completions`

Print a completion script to stdout for `bash`, `zsh`, or `fish`. The command
works without a config. Keep `deliver` on your `PATH` so the script can call it
when you press Tab.

For bash, add this line to `~/.bashrc`:

```bash
source <(deliver completions bash)
```

For zsh, add these lines to `~/.zshrc` (skip `compinit` if your shell setup
already runs it):

```zsh
autoload -Uz compinit
compinit
source <(deliver completions zsh)
```

For fish, create `~/.config/fish/completions/deliver.fish` containing:

```fish
deliver completions fish | source
```

Open a new shell, or run the lines above in your current shell. Generate the
script on shell startup as shown, so it stays in step with the installed CLI
after an upgrade. You can also save the output with
`deliver completions bash > deliver.bash`; regenerate saved scripts after
upgrading.

Tab completes commands, options, `--service` names and `--target` names. Names
come from the current project's `.deliver.yml` each time, so config edits and
changing directories take effect without reinstalling completions. The usual
config search applies (including parent directories and other supported config
filenames), and an already typed `--config PATH` or `-c PATH` selects that file.
A missing, unreadable or invalid config quietly gives no service or target
suggestions; command and option completion still works. Completion reads config
only; it runs no build, secret provider or deployment command.

## `deliver init`

Inspect a repository, report supported project shapes, and prepare `.deliver.yml`.

```bash
deliver init
deliver init --write --host example.com --dir /var/www/example
```

It scaffolds every shape it can map to a deployer: a Hugo site, a built front-end, an nginx vhost, a Docker Compose project, and a macOS app. What it writes comes from what the repo says — the Compose file's own Postgres service and named volumes become the `backup:` block, an Xcode project becomes the `xcodebuild:` block, a `fastlane/Fastfile` becomes a lane — and `--host` fills in the URLs.

A front-end is anything with a `package.json` that declares a `build` script — Vite, Next.js, Astro, SvelteKit, Nuxt, Angular, Create React App, Vue CLI or Parcel — at the repo root or in `apps/web`, `web`, `frontend`, `client` or `ui`. It becomes a `files` service with a `build:` step: the install command follows whichever lockfile is actually present (`pnpm-lock.yaml` → `pnpm install --frozen-lockfile`, no lockfile at all → `npm install`, since `npm ci` needs one), and `src` is the framework's output directory — or, if the project has been built once already, whatever directory is really on disk.

The file starts with a `# yaml-language-server: $schema=…` line, so an editor with a YAML language server completes and checks it as you edit.

Every service it writes also gets a `verify:` block — the only thing that can roll a bad release back on its own — derived from what `init` was told rather than from a placeholder: the site root on `--host`, the appcast URL it just wrote, `nginx -t`, or a container-up probe using the same compose files and project the deploy will use.

Anything it cannot work out is printed as a `!` note under the finding rather than guessed at. In particular no `env_file:` block is scaffolded: that block makes Delivery Boy *render* the env file from literals and resolved secrets, so an empty one would ship an empty `.env` over a working one. Add it yourself with `from_secrets:` once the secret names are declared. A front-end always gets the note that matters most for it: the build runs locally and bakes its variables into the bundle, so every `VITE_*` (or `NEXT_PUBLIC_*`, `REACT_APP_*` …) the build reads has to be declared in an `env:` block — a missing one does not fail the build, it silently ships the development default.

### From a GitHub Actions workflow

```bash
deliver init --from-workflow .github/workflows/deploy.yml --host example.com
```

Reads the workflow an app already deploys with and scaffolds from what it declares, not from the shape of the tree. Each job becomes a `commands` service, and its `needs:` carry over. `run:` steps become `command:` steps, run with `set -e` when they span several lines (the runner used `bash -e`). The workflow's `env:` literals are exported into each step, and `working-directory` becomes a `cd`. An `appleboy/ssh-action` script becomes one `ssh:` step, and its literal host, user and port become the target (`--host` overrides the host). `appleboy/scp-action` becomes an `scp` command to that target. `docker/build-push-action` becomes the `docker-compose` service plain `init` would write, when the repo has a compose file. `on: push: tags:` or `on: release:` becomes a tag release. A push to one branch becomes `versioning: {from: commit, branch: …}`.

Every `secrets.*` a step reads is declared under `secrets:` with the `env` provider. The ones the workflow only used to reach the box or a registry (the ssh key, the registry login) are named and left out, because `deliver` uses your own ssh config and `docker login`. Runner setup (`actions/checkout`, `actions/setup-*`, caches, buildx) is listed as skipped.

The rest is reported as **N steps I could not map**, each with its reason, instead of being dropped. That covers any other action, a `run:` that uses a `${{ … }}` expression, a step whose `env:` sets a variable from a secret (a `command:` step has no secret substitution), a matrix job and a call to a reusable workflow. A step or job `if:` is dropped with a note, because `deliver` runs every step. The output is a starting point: review it before passing `--write`.

## `deliver validate`

Check the config schema, service references, deployer names, and target names. Warns when a sibling config in the same repository for another app targets the same host and directory.

## `deliver schema`

Print the JSON Schema for `.deliver.yml`. It needs no config and runs anywhere; point an editor at the output (`deliver schema > .deliver.schema.json`) when it cannot reach the published copy. See [Editor support](../configuration/#editor-support).

## `deliver plan`

Compile and print every step without running it. Add `--json` for machine-readable output, `--service NAME` to select services, or `--version VERSION` to preview the exact release placeholders that a later deploy will use.

```bash
deliver plan --version 1.2.3
```

## `deliver preflight`

Check local tools, input files, secrets, SSH access, and the tools each target must have. It reports every problem it can find in one pass.

The target check is one ssh call per host, asking for the binaries the deployers declared for their steps — `docker` and `docker compose`, `nginx` and `systemctl`, `tar` for a release unpack, `curl` for an on-target health check — with the sbin directories on `PATH`, where `sudo` would find them. It runs only once the host is reachable, and `--dry-run` skips it with the rest of the remote checks. Commands you wrote (`ssh:` steps, `script:`, a Compose `remote_command`) are not inspected, and neither is `certbot`, which the nginx deployer installs when it is absent.

A `docker-compose` service's project is also validated locally, with no daemon and nothing remote: preflight copies the Compose files and each `include:` into a scratch directory laid out as the target's root, renders the `.env` there at `0600` when the service has an `env_file:` block, and runs `docker compose -f … -p … config --quiet` over it. A file that does not parse or merge stops the run before the image is built; an unset `${VAR}` is printed as a warning. Without `docker compose` installed locally, or when the project reads an env file this deploy does not render (one kept on the target by hand), the check is skipped with a warning rather than failing the release. The scratch copy is removed once Compose has answered.

That includes a service whose plan will not compile: unlike every other command, `preflight` reports it as one more finding and keeps checking, so a broken config and a missing `hugo` show up in the same run. Exit code `2` when anything is wrong.

## `deliver deploy`

Run preflight, build, stage, activate, and verify. Use `--dry-run` to walk the flow without changing anything.

```bash
deliver deploy
deliver deploy --service web
deliver deploy --version 1.2.3
```

`--service NAME` can be repeated. `--version` supplies the release version without a prompt. `--yes` accepts a tag already present on `HEAD`; it does not invent an untagged release.

A release is built from its commit, not from the folder `deploy` runs in. When `--version`'s tag already exists (`git tag -a v1.2.3 -m v1.2.3 main`, then `deliver deploy --version 1.2.3`), the release is the commit that tag names; otherwise it is `HEAD`'s commit, tagged once the release is live when `versioning.tag` is on. `deploy` checks that commit out cleanly with `git worktree` in its own scratch directory, uses the commit's own `.deliver.yml`, runs every step there, and removes the copy when it finishes. Uncommitted or untracked files, another branch or a detached `HEAD` in the checkout never reach the target; the "Release source" phase says when the checkout differs from what ships. What git ignores is read from the checkout instead: secrets providers such as `file: .env.deploy`, a relative `ssh.key`, and a relative `dir` of a `method: local` target. A file the config ships has to be committed — or built by a step — to be in the release, and preflight says so when it is only in the checkout. `versioning.from: commit` and `commit-count` still deploy the working tree, and `plan`, `preflight` and `validate` read the checkout.

After preflight, `deploy` reads what each target has live and lists the commits it is about to ship — `git log <live>..HEAD`, from the sha the last deploy recorded — and a tag found on `HEAD` is confirmed with that range in the question: `Deploy release v1.2.3 (abc1234), shipping 7 commit(s) since live v1.2.2 (def4567)?`. It also says when a deploy re-ships the live commit or moves the target backwards. The range covers the services that keep a deploy record (`files`, `hugo`, `docker-compose`); a dry run reads only `method: local` targets, as it skips remote reachability in preflight. An unreadable target or a live commit this clone does not have is reported, never fatal.

A service with a [`soak:`](../configuration/#soak) window keeps `deploy` attached after the release is live, re-running its checks until the window closes; a failure inside it rolls back like any failed check. `--no-soak` skips the windows (the checks still run once).

Before the first step that changes anything, `deploy` takes an advisory lock on each target and refuses if another run holds it (exit code `2`, nothing built or shipped). `--force` takes the lock anyway. A dry run takes no lock. See [Safety](../safety/).

## `deliver unlock`

Remove a deploy lock left behind by this machine.

```bash
deliver unlock
deliver unlock --service web
```

`deploy` and `rollback` release that lock when they finish, including after a failed step. A run that dies — a killed process, a closed laptop, a dropped connection — can leave it in place. `deliver unlock` removes it only when the lock's owner file names this machine and the recorded deploy process is no longer running. A lock held by another machine is refused, and so is a lock whose `deliver` process is still running on this machine. A missing lock is success: there is nothing to remove.

With no `--service`, every enabled service's target is checked (or every target, when none of the enabled services name one). Repeat `--service NAME` to limit the run. `--target` follows the usual target rules. The command exits `0` when every checked lock is absent or removed, and `1` when any lock is refused or cannot be removed. A removal that fails prints a manual command for that lock directory. Config and usage errors exit `2`.

A lock older than the target's stale window is still taken over by the next `deploy` (see [Safety](../safety/)). `unlock` clears a lock from this machine before that window, without `--force`.

## `deliver maintenance on|off`

```sh
deliver maintenance on --service ingress
deliver maintenance off --service ingress
```

Select managed nginx services with `--service` (repeat it for several), or omit it
to select every nginx service with `config.maintenance`. `--target` follows the
usual target rules. The command takes the same target lock as a release, so it
refuses to change the switch during a running deploy.

`on` prepares the installed vhost, validates and reloads nginx, then covers all
requests except the configured health path. Visitors receive HTTP 503, a
`Retry-After` header in seconds, and a plain “Back shortly” page. You can supply
one HTML file in the nginx service's settings. The vhost must already exist; on
a new target, deploy nginx before a release that asks for maintenance.

`off` removes the switch without a reload or an app restart. It works even if
the optional local HTML file has gone. A failed release keeps maintenance on;
check the app and run the printed `deliver maintenance off` command when it is
ready for visitors. A separate `deliver verify` never changes maintenance.

Status also includes the covering nginx service when an app names it with
`maintenance`, even if that nginx service is disabled for normal deploys.

## `deliver status`

Read back what is live on the target right now: the release the live symlink points at, when it was deployed and from which commit, how many releases are retained, the newest Compose backup and how many there are, and how many deploys are on record. Nothing is modified — it is one read per target.

```bash
deliver status
deliver status --service web --json
```

Services deployed with `files` or `hugo` answer from the release symlink; `docker-compose` services have no symlink, so they answer from the newest recorded deploy and also run `docker compose ps --all --format json` (and `docker inspect` for restart counts) over the same connection to report live container state (running, healthy, uptime, restarting, exited, or nothing running). For images owned by the deployer (configured via `image`/`images`, or the app's default image name), any container whose non-`latest` tag differs from the recorded deploy id, release, or commit SHA is flagged as drift; unrelated sidecar images (such as `postgres` or `redis`) and `:latest` tags are not flagged. An unreachable Docker daemon is reported on its own line rather than as "nothing running". `--json` includes `docker_reachable` for Compose services, plus a `containers` array when the daemon answered (omitted when the query failed or the project directory does not exist yet). A target that cannot be read is reported as such and exits `1`, so a failed read never looks like "nothing is deployed".

Managed `nginx-vhost` services show maintenance as `ON`, `off`, or `unknown`, whether each conf is installed and its `sites-enabled` link points to it, whether `nginx -t` passes, and the whole days remaining for each declared Let's Encrypt certificate. Expired, missing and unreadable certificates are named explicitly. These checks share the existing connection per target; they do not install, reload or renew anything. `--json` includes an `ingress` array with these results, including `maintenance` as true, false, or null. Script-managed nginx services cannot declare their installed paths and are not probed.

## `deliver history`

List the deploys recorded on the target, newest first, marking the one that is live.

```bash
deliver history
deliver history --limit 0
```

`--limit N` shows the newest `N` per service (default 10); `--limit 0` shows every recorded deploy.

Managed nginx services show their ingress checks and state that nginx installs do not record release history.

A deploy that failed and was unwound is followed by a `(rollback)` row for the release it restored, so the live marker stays on what is actually running. Each row also records the app and service name so multiple configs sharing a target directory show only their own deploys (older rows recorded before those columns existed still appear).

## `deliver logs`

Tail what the deploy is running, without an ssh session.

```bash
deliver logs
deliver logs --service api --follow
deliver logs --tail 200
deliver logs --service api --json
```

`--tail N` sets how many existing lines to show first (default 50) and
`--follow` keeps the stream open. Following tails one service at a time: with
several services in range it lists them and asks you to narrow the run with
`--service NAME`, rather than interleaving two streams into something neither
of them said.

A `docker-compose` service uses the deploy’s own Compose invocation, with the
same `-f` files and `-p` project. An `nginx-vhost` service tails the `access_log`
and `error_log` files named in the conf Delivery Boy installs, including rendered
values. It skips `off`, syslog and stderr destinations. Omitted directives use
`/var/log/nginx/access.log` and `/var/log/nginx/error.log`; the source is marked
`[deployer, nginx default]` when it includes these assumed paths. A host may set
different inherited defaults, so use a [`logs:` block](../configuration/#where-the-logs-are)
to override them. Delivery Boy does not read nginx includes or the host’s `http` config.

A `files` or `hugo` service needs its own `logs:` block, or select the
`nginx-vhost` service that serves it with `--service NAME`. A service with
neither a declared nor a deployer source is reported as such and exits `2`.

The command it runs is printed before it runs, and the read is read-only.

`--json` writes NDJSON: one JSON object per source line on stdout, flushed as
it arrives, including with `--follow`. Each object has `body` (the original
line without its final newline), `stream` (`stdout` or `stderr`),
`observed_time_unix_nano` (the CLI's observation time, as a decimal string),
and a `resource` object containing `service.name` and `host.name`.
CLI messages stay on stderr. Source stderr, including SSH diagnostics, becomes
records on stdout; it does not imply an error severity. Each channel keeps its
own line order; order between channels is unspecified. Invalid UTF-8 becomes
replacement characters, and a final line without a newline still gets a record.

When target read-back can match a live release to its history row, `resource`
also includes `service.version`, `deployment.id` and `vcs.revision`. These
describe the live release observed before reading logs, not necessarily the
release that wrote an older line. Missing or unreadable history leaves those
attributes out; the CLI never substitutes its local checkout version. Metadata
stays fixed for that read, even if a deploy happens during `--follow`.
The body keeps source timestamps and prefixes; the CLI does not guess a log's
event time or severity. JSON output is an envelope, not OTLP. A failed source
command still exits `1`, even if it emitted records first.

For example, select just the bodies with
`deliver logs --json | jq -r '.body'`. Log reads stay on demand and end with
the command; JSON mode adds no background collection or shipping.

## `deliver verify`

Run only the checks from the selected services.

It checks what is live, so it needs no release of its own: it runs on any commit, tagged or not. The release it reports — and the one deployer-generated checks are built for — is read from the target (`live release:   v1.4.0 (read from the target)`); when the target records none, or services disagree, it is `HEAD`'s own, which is `untagged` on an untagged commit. It never creates or pushes a tag, and it exits `1` when a check fails.

## `deliver rollback`

Restore the previous release for services that support rollback.

```bash
deliver rollback
deliver rollback --to 20260202-1000-bbb2222
```

Without `--to`, each service goes one step back, to the release that was live
before the last deploy. `--to <deploy-id>` restores any release still retained
on the target instead, so you can skip past a release that was itself bad.
`deliver history` lists the ids.

The target is read before anything is changed. A deploy id that is no longer
retained is refused with the list of ids that are, an id that is already live
is left alone, and a deployer that keeps no release directories (`docker-compose`
replaces containers in place) is told to use plain `deliver rollback`. If any
selected service cannot be satisfied, nothing is changed anywhere — so a
multi-service rollback never half-lands. Narrow the run with `--service NAME`
when only one app should move. A plain `deliver rollback` of a service whose
first release is the only one on the target is refused the same way, dry run
included — `nothing to roll back to — this is the first release` — since there
is no earlier release to go to.

Before it acts, every rollback prints both ends for each service —
`web: live 20260202-1000-bbb2222 (v0.2.0) → back to 20260101-0900-aaa1111 (v0.1.0)` —
and asks. `--yes` skips the question (so does a run with no terminal on stdin),
and `--dry-run` reads the target, prints the same preview and changes nothing.

After the swap it appends a row to the target's `.deliver/history.tsv` for each
restored release, marked as a rollback (`deliver history` shows `(rollback)`),
runs the restored services' `verify:` checks and Compose health checks, and
sends a `rolled_back` notice. A restored release that fails its checks exits
`1` — the rollback still landed, and `deliver status` says what is live.

## `deliver fleet`

Run one command across every repo listed in `deliver.fleet.yml`, instead of
`cd`-ing through them one at a time.

```bash
deliver fleet status
deliver fleet preflight
deliver fleet deploy
deliver fleet --repo conduit deploy
```

For repos with managed nginx services, the fleet summary includes the lowest certificate day count across all their vhosts. It also flags expired, missing or unreadable certs, so a healthy certificate cannot hide a failed read of another one.

The fleet file is a list of repo paths, relative to the file itself (`~` works):

```yaml
version: 1
repos:
  - ../conduit
  - ../toothpick
  - ~/dev/ampersand
```

It is found by searching up from the current directory, so the command works
from the fleet directory or from inside any of its repos; `--fleet PATH` names
one explicitly. `--repo NAME` narrows the run and can be repeated, matching
either a repo's directory name or the path as written in the file — a selector
that matches nothing stops the run and lists what the file holds, rather than
quietly running a smaller fleet than you asked for.

Each repo is entered and the ordinary per-repo command runs there, exactly as
if you had typed it in that directory: it discovers that repo's own
`.deliver.yml`, resolves that repo's release, and runs relative commands
against that repo's files. `--service NAME` applies inside every repo.

`deliver fleet deploy` stops at the first repo that fails — that repo has
already unwound itself, and the ones after it are reported as `not attempted`.
Pass `--keep-going` to run them anyway. `fleet preflight` and `fleet status`
never stop early, because the whole answer is the point of asking. `--dry-run`
and `--yes` mean on a fleet deploy what they mean on a single one; without
`--yes` each repo asks about its own release in turn.

Every run ends with a summary naming each repo and what happened to it, and the
fleet exits with the worst code any repo returned — the same answer you would
get running them one at a time and keeping the worst.

```
▸ Fleet summary
    ✓ conduit    ok
    ✗ toothpick  failed (exit 1)
    - ampersand  not attempted
```

This is a loop, not a scheduler: no state is kept, nothing runs in parallel, and
there is no cross-repo dependency graph. It is the multi-app view of one host —
run history, schedules and approvals across a fleet are what
[Teams](../teams/) is for.

## `deliver secrets`

Show every declared secret and whether a configured provider can resolve it. Values are not printed.

## `deliver clean`

Remove Delivery Boy build artifacts from the system temporary directory, and forget the clean copy (`git worktree prune`) of any release that was killed before it could remove its own.

## Exit codes

- `0` — the command completed successfully.
- `1` — a release step or live check failed.
- `2` — the config, command use, or release guard was invalid.
