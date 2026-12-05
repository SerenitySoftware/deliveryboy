# Delivery Boy GitHub Action

`action.yml` at the repo root is a composite action that installs the `deliver`
CLI and runs one command. It does not host anything: it runs the same local-first
CLI on the GitHub runner.

```yaml
- uses: actions/checkout@v5
- uses: SerenitySoftware/deliveryboy@main
  with:
    command: plan
```

## Inputs

| Input | Default | Meaning |
| --- | --- | --- |
| `command` | `plan` | `deliver` subcommand (`validate`, `plan`, `preflight`, `deploy`, `status`, ...). |
| `args` | | Extra arguments, split on whitespace (`--service web --json`). |
| `config` | | `--config` path. |
| `target` | | `--target` name. |
| `working-directory` | `.` | Where to run. |
| `version` | `latest` | Release to install (`0.4.1`), or `source` to `cargo install` the action's own checkout. |

## Outputs

`version` (`deliver --version`) and `exit-code` (0 ok, 1 step failure, 2 config/usage error).
A non-zero exit fails the step.

## Install and safety

- Release installs download the archive for the runner (Linux and macOS, x86-64 and arm64) and
  verify it against the release `SHA256SUMS` before use. Windows runners are not supported yet.
- The default command is `plan`, which executes nothing. `deploy` only happens when a workflow asks for it.
- Deploys need SSH access from the runner. Provide keys through repository secrets and gate the
  job with a protected `environment:`; see [`examples/action/workflow.yml`](../examples/action/workflow.yml).
- Pin the action to a tag or commit SHA rather than `main` in production workflows.

## Self-test

[`examples/action/self-test.yml`](../examples/action/self-test.yml) is a non-running
example that checks the action against [`examples/action`](../examples/action) with
both the released binary and a source build. It checks the outputs and that a bad
config fails the step. To opt in for a repository containing this action and fixture,
copy it to `.github/workflows/action-test.yml`; `uses: ./` tests that checkout.
This repository does not enable the example as a workflow.
