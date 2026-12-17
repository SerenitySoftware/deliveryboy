---
title: "Safety"
description: "Understand what Delivery Boy can change and how to review a release safely."
weight: 6
---

Delivery Boy is a release runner. A config can run local commands, read build inputs, upload files, connect over SSH, and run remote commands. Only run a config you trust.

## Review before execution

Use this order for a production release:

```bash
deliver validate
deliver plan
deliver secrets
deliver preflight
deliver deploy
```

`validate`, `plan`, and `secrets` do not execute release steps. `preflight` checks requirements and network access without building or uploading. `deploy` is the command that changes systems.

Read the plan for:

- the target host and remote directory;
- every selected service and its order;
- local commands and input paths;
- uploaded files and remote commands;
- the live switch and post-release checks.

## What the release changes on the target

`plan` shows the steps and `verify` proves the result. Neither answers the question that matters most on a shared host: what does this release change in the infrastructure config already running there?

Before it executes anything, `deliver deploy` reads the live nginx vhost and Docker Compose file from the target and prints a unified diff against what is about to replace them:

```
▸ Live config on the target
    stack → box.example.com:/var/universal/demo/docker-compose.yml
       ...
       4       environment:
       5 -       - LOG=info
         +       - LOG=debug
       6       ports:
       7 -       - "9090:80"
         +       - "8080:80"
```

A file that already matches says `no changes to live config`, and a file that is not on the target yet is reported as a new file. When anything does change, `deploy` asks before applying it; `--yes` and a run with no terminal skip the question, and `--dry-run` prints the diff without asking.

The read is read-only and never fails a release. If the file cannot be read — no route to the host, a path the release account cannot open — `deliver` says so on that line and carries on. Resolved secrets are elided from both sides of the diff. When a secret has been rotated, the live side holds a value this run never resolved, so in a file whose rendering carries a secret the live side is masked by position: a line shaped like the new one around a secret prints `[NAME: value changed]`, and any other removed line prints as `changed (value hidden)` instead of its text.

## One release at a time

The release model is an atomic symlink swap into `releases/<stamp>` on a single shared host, and two runs reaching that host together do not produce a clean loser: they interleave swaps, restarts and health checks, and the box can end up running one release's artifact behind another's config, with `verify:` passing against whichever won.

`deliver deploy` and `deliver rollback` therefore take an advisory lock on each target before the first step that changes anything, and give it back on every way out — including the rollback unwind after a failed step. A second run refuses and says who has it:

```
▸ Deploy lock
    ✗ production [box.example.com]:/var/universal/demo.deliver-lock — a deploy is already running
    ✗ holder:   jordan@laptop (pid 51234)
    ✗ services: web, nginx
    ✗ release:  v0.4.1 (20260202-bbb2222)
    ✗ started:  2026-02-02T14:02:11Z (7m ago)
```

The lock is a directory beside the target directory, so it is never carried away by the swap it is protecting. `--dry-run` and `deliver verify` change nothing and are not gated on it; `--force` takes a lock another run still holds.

That lock is per app, so two apps on one box would still share nginx unserialized. Every `nginx-vhost` step that writes, tests or reloads it — the vhost install and its undo, the certbot bootstrap, the closing `nginx -t` and reload — therefore also takes a host-wide lock at `/var/lib/deliver/nginx.lock`, held for that step only, so one app's build never waits behind another's. A step that finds it held prints `waiting for the nginx host lock (<dir> <site>)` and waits up to three minutes before failing; a holder older than ten minutes is treated as gone. A host where the lock cannot be created at all prints a line and runs the step unserialized.

A lock older than an hour is treated as abandoned and taken over, because a run that dies outright — a killed process, a closed laptop, a dropped connection — cannot give its lock back, and a lock nobody can release would be worse than one that is briefly too generous. Set `lock: {stale_after: 7200}` on a target whose releases run longer, or `0` to require `--force` instead. Before that window, [`deliver unlock`](../commands/#deliver-unlock) removes a lock whose owner file names this machine and whose recorded deploy process is no longer running. It leaves a lock held by another machine, or by a `deliver` process that is still running. Age is measured from the last step the run started, not from when it began: the lock is refreshed before every step and every soak round, and a run only ever releases a lock that still names its own deploy id, so a lock taken over as stale is left with the run that took it.

A lock whose state cannot be read — no route to the host, a shell that never answered — prints a line and the deploy continues. That is not evidence another release is running, and it is deliberately not treated as such. A lock directory the target refuses to create is different: every step runs under the same account and `sudo` prefix and would fail the same way one step later, so the deploy stops there and names the cause instead of a holder:

```
▸ Deploy lock
    ✗ could not create the deploy lock on production [box.example.com]:/var/universal/demo.deliver-lock — sh: sudo: command not found
    ✗ every step runs under sudo on this target: set `sudo: false` on it for a root login, or install sudo and allow it without a password
```

`deliver preflight` checks the same thing earlier: on a target that uses `sudo` (every remote target, unless `sudo: false`), a missing `sudo` or one that asks for a password is a preflight failure.

## Secrets

Declare secret names in `.deliver.yml` and resolve values from the environment, a gitignored file, SOPS, 1Password, or the macOS Keychain. Delivery Boy hides resolved values in text and JSON plans, but a command you run can still print a secret. Keep logs private and test command output.

A dotenv file is only as private as `.gitignore` makes it. When a `file:` provider's path is committed, `deliver secrets`, `preflight` and `deploy` stop with `✗ .env.deploy is committed to git` and the fix (`git rm --cached`, then ignore it); a file that is present but not ignored gets a `!` warning. Untracking it does not remove the value from history — rotate the secret.

Use a release account with only the access that release needs. Avoid a root SSH account when the target can use a narrower account with specific `sudo` rights.

## Rollback limits

File and Hugo releases use complete release directories and a live symlink, so Delivery Boy can restore the prior directory; the prune that trims them to `keep_releases` runs only after the release has passed its checks and never removes the live or previous release. Docker Compose keeps a rollback image for every image it shipped when one exists, and a copy of the Compose files and `.env` it replaced, which go back first. A first release has nothing before it, so when its checks fail it is taken down rather than left up: a file or Hugo deploy removes the live symlink, Compose runs `docker compose down --remove-orphans` and removes the config it shipped, history records a `none` rollback row, and `deliver status` reads "nothing deployed yet". An nginx vhost goes back to the one it replaced, saved under `.deliver/nginx/`, and nginx reloads it. A macOS app restores the Sparkle appcast it replaced, so clients stop updating into the build; it cannot downgrade a client that already updated, and its DMGs stay published. Not every command can be reversed.

Ctrl-C during `deliver deploy` is treated as a failed step, not a crash. The step in flight is stopped with it, nothing after it runs, the steps that already changed the target are undone in reverse, the lock is given back, a `failed` notice names `interrupted at <step>`, and the run exits `1`. A command running over SSH can still finish on the target after the local `ssh` exits; the undo runs after that. Pressing Ctrl-C again while the rollback runs abandons it, and `deliver` says so — `deliver status` then shows where each service stands.

Database migrations, remote scripts, external API calls, and arbitrary commands may be permanent. Back up data before a migration and write compatible migrations that can run while the old and new app versions overlap.

## Current limits

- Preflight checks the remote tools Delivery Boy's own deployers run (Docker and `docker compose`, nginx and `systemctl`, `tar`, `curl` for an on-target health check). Commands you write yourself — `ssh:` steps, `script:`, a Compose `remote_command` — are not inspected.
- The live config diff covers nginx vhosts and Compose files; other deployers do not yet declare the long-lived files they replace.
- Rollback selects the previous retained release; choosing any older release is planned.
- Delivery Boy does not isolate commands from the local user or remote account that runs them.

Track these limits in the release plan and do not treat a successful preflight as permission to skip review.
