---
title: "Configuration"
description: "Define targets, services, secrets, checks, and release rules in .deliver.yml."
weight: 3
---

Delivery Boy keeps the release contract in `.deliver.yml` at the root of your repository.

Treat this file as executable release code. Review changes to it with the same care as a shell script: deployers can run local commands, upload files, and run commands on remote hosts.

## Editor support

A JSON Schema for the file is published at `https://deliveryboy.app/schema/v1.json`, and `deliver schema` prints the same schema offline. `deliver init` starts the file it writes with the modeline that YAML language servers read (the VS Code YAML extension, Zed, Helix, Neovim with `yamlls`):

```yaml
# yaml-language-server: $schema=https://deliveryboy.app/schema/v1.json
```

That gives completion, inline descriptions and an underline on a mistyped key while you write the file. Add the line to an existing config to get the same. The schema is as strict as `deliver validate` on the file's own structure — an unknown key under a target, service or `versioning:` is an error in both — and describes each deployer's `config:` keys without refusing ones it does not list. `deliver validate` is still the final check.

## A small Hugo site

```yaml
version: 1
app: example-site

defaults:
  target: production

targets:
  production:
    hosts: [example.com]
    dir: /var/www/example
    ssh:
      user: deploy
      key: ~/.ssh/example.pem

services:
  web:
    deployer: hugo
    config:
      source: .
      minify: true
      remote_subdir: web
      owner: www-data:www-data
    verify:
      - http:
          url: https://example.com/
          expect_status: 200
```

## Targets

A target describes where a release goes. A target can name more than one host. SSH defaults to port 22 and supports a key or the running SSH agent. Local deployers such as [`terraform`](../deployers/#terraform) run on a `method: local` target (with `dir: .` or a local state directory) instead of over SSH.

```yaml
targets:
  production:
    hosts: [app-1.example.com, app-2.example.com]
    dir: /var/www/example
    ssh:
      user: deploy
      port: 22
      key: ~/.ssh/example.pem
```

A target is also the unit `deliver deploy` and `deliver rollback` lock, so two runs never change it at once. An abandoned lock is taken over after an hour; `lock: stale_after` sets that window in seconds, and `0` means a lock is never taken over automatically. A running release refreshes its lock before every step and every soak round, so a release that outlives the window is not taken over while it is still running — a single step that runs longer than the window on its own is the one case that can still be. A lock that was taken over anyway is left in place when the first run finishes, and that run says so.

```yaml
targets:
  production:
    host: app-1.example.com
    dir: /var/www/example
    lock:
      stale_after: 7200
```

When a target serves an `nginx-vhost` that issues certificates, preflight looks up every name the certificate will cover and compares it with the address the target's host resolves to. A name that does not resolve yet, or resolves elsewhere, is printed as `! example.com resolves to 203.0.113.9 — target app-1.example.com is 198.51.100.4` — before the temporary ACME vhost is installed and before Let's Encrypt counts a failed authorization against its rate limit. The lookup uses this machine's resolver and is skipped in a dry run. A name behind a CDN or proxy legitimately points elsewhere, so the default only warns; `preflight: {dns: fail}` stops the run instead, and `dns: skip` does not look.

```yaml
targets:
  production:
    host: app-1.example.com
    dir: /var/www/example
    preflight:
      dns: fail      # warn (default) | fail | skip
```

## Services and order

Each service uses one deployer. Use `needs` to order related services (for example, running a [`terraform`](../deployers/#terraform) `infra` service before an application service that reads its `outputs_file`):

```yaml
services:
  web:
    deployer: hugo
    config: {source: apps/site, remote_subdir: web}

  nginx:
    deployer: nginx-vhost
    needs: [web]
    config:
      conf: nginx/example.conf
```

Run only part of a release with `--service`:

```bash
deliver plan --service web
deliver deploy --service web
```

## Secrets

Declare names in the config and resolve values from the environment, a gitignored file, the macOS Keychain, 1Password, or SOPS. Plans show names and hidden placeholders, never values. A `file:` provider inside the repo must stay out of git: `secrets`, `preflight` and `deploy` refuse a committed one (exit `2`) and warn about one `.gitignore` does not cover.

```yaml
secrets:
  providers:
    - env
    - file: .env.deploy
    - keychain: {prefix: "example-"}
  define:
    DATABASE_PASSWORD: {}
    OPTIONAL_TOKEN: {required: false}
```

Check them without deploying:

```bash
deliver secrets
```

Keep secret values out of `.deliver.yml`. Use a provider and commit only the secret names. `deliver plan --json` also hides resolved values.

## Checks

Checks run after activation. A failed check fails the release and rolls back reversible steps.

```yaml
verify:
  - remote_file: web/index.html
  - contains:
      remote_file: web/index.html
      text: Example
  - http:
      url: https://example.com/health
      expect_status: 200
      retries: 5
      interval: 5
      follow_redirects: true
```

HTTP checks compare the exact status (200 by default). `follow_redirects` defaults
to `false`: a 301 fails an expected 200, and passes an expected 301. Set it to
`true` to follow redirects and compare the final response instead.

Compose's local `config.health.url` check accepts the same option:

```yaml
config:
  health:
    url: https://example.com/health
    follow_redirects: true
```

This option applies to `verify.http` and Compose `health.url`. Compose
`health.remote_url` and `health.command` keep their own behavior.

Failed HTTP checks report the last status, expected status, a safe redirect
destination when available, and a fixed curl failure reason when the request
fails. These details also appear in the final failure, including check and soak
failures. Displayed URLs omit userinfo, queries and fragments. Ambiguous URLs
are hidden, output is bounded, and registered secrets are scrubbed. Raw curl
stderr, headers and bodies never appear in these diagnostics.

### Soak

A check that passes the moment a release goes live proves it started, not that
it stays up. A container that answers one probe and dies ninety seconds later
on a missing env var, a failed migration or an out-of-memory kill has already
been reported as a good deploy. `soak:` keeps `deliver deploy` attached after
every service has shipped and re-runs the service's checks on a schedule:

```yaml
services:
  api:
    deployer: docker-compose
    verify:
      - http: {url: https://api.example.com/health}
    soak: {for: 5m, every: 30s}
```

Each round prints a pass line. A check that fails inside the window fails the
release and rolls back reversible steps, exactly as a check that failed on
arrival does, and the release is not tagged. Durations are seconds or a number
followed by `s`, `m` or `h`. `soak:` needs at least one `verify:` check, and
`every` cannot be longer than `for`. There is no soak unless a service asks for
one; `deliver deploy --no-soak` skips every window for a scripted run, and
`deliver verify` never soaks.

A check is the only thing that can roll a bad release back on its own, so
`deliver init` scaffolds one for every deployer it writes, built from what it
was actually told: the site root on the `--host` it was given for `hugo` and
`files`, the appcast URL it just wrote for `macos-app`, `nginx -t` for
`nginx-vhost`, and for `docker-compose` a container-up probe using the same
`-f` files and `-p` project the deploy will bring the project up with. What it
still cannot know — whether the site is served from `/`, whether the deploy
user can reach `docker` without `sudo` — is printed as a note under the
finding rather than guessed at inside the check, because a check that fails on
a *good* release is worse than no check at all.

Services that end up with none are named by `deliver plan`, so shipping blind
is a decision rather than an oversight:

```
▸ Compiling plan
    2 service(s), 7 step(s): migrate → web
  no verification step: migrate — a failed release there cannot roll itself back.
```

## Where the logs are

`deliver logs` uses the deploy’s Compose invocation for `docker-compose`, and
the installed conf’s file log paths for `nginx-vhost`. Omitted nginx log directives
use `/var/log/nginx/access.log` and `/var/log/nginx/error.log`, marked
`[deployer, nginx default]`; override these when the host inherits other paths.
Other services declare a source with exactly one of `unit:`, `files:` or `command:`.
A `logs:` block also overrides any deployer source, as in the nginx example below:

```yaml
services:
  api:
    deployer: commands
    logs:
      unit: example-api        # journalctl -u example-api
  site:
    deployer: nginx-vhost
    config: {conf: nginx/site.conf}
    logs:
      files:                   # tail -F
        - /var/log/nginx/example.com.access.log
        - /var/log/nginx/example.com.error.log
  worker:
    deployer: commands
    logs:
      command: "docker logs {follow} --tail {tail} worker"
```

`command:` runs verbatim on the target: `{tail}` becomes the line count and
`{follow}` becomes `-f` when `--follow` is given. `unit:` and `files:` are read
with the target's own `sudo`, because that is how the deploy wrote them;
`command:` is not, on the grounds that whoever wrote the command wrote all of
it.

A `logs:` block wins over what the deployer declares, so a Compose project
fronted by nginx can be pointed at the access log instead.

## Version rules

Projects can refuse releases from the wrong branch, or of a commit that has not been pushed:

```yaml
versioning:
  require_clean: true
  require_pushed: true
  branch: main
  tag:
    enabled: true
    name: "v{version}"
    push: true
  after_tag:
    - command: ./scripts/publish-release.sh {version} {work}
```

Tags are created only after the release and its checks succeed. The number is
checked before anything ships. `--version` whose tag already exists in this
clone releases the commit that tag names (see
[`deliver deploy`](../commands/#deliver-deploy)); one whose tag only the remote
has — asked when `tag.push` is set — is refused until it is fetched. A number
chosen at the version prompt is a new release of `HEAD`: one whose tag already
sits on another commit is refused up front, and the prompt skips a taken number
and offers the next free one, saying why.
`after_tag` commands run only after the tag exists and a configured tag push
succeeds. They can publish artifacts that earlier steps placed in `{work}`.
They run only for a full deploy, not one selected with `--service`. Make these
commands safe to retry: the tag and any earlier public step may already exist.

A release is built from a clean copy of its commit (see [`deliver deploy`](../commands/#deliver-deploy)), so the rules are about that commit, wherever the checkout stands: `branch` requires it to be on that branch (locally or on the tag remote's copy), and `require_pushed` requires it to be on the branch's upstream — or, without `branch`, on any pushed branch. `require_clean` is met by construction, since uncommitted files never reach the copy. With `versioning.from: commit` or `commit-count`, which deploy the working tree, they keep their checkout meaning: the tree must be clean, on `branch`, and level with its upstream.

Use `versioning.branch` and `versioning.require_pushed` for production releases. They keep an unmerged or unpushed commit from becoming a release no one else can reproduce.
