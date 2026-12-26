//! End-to-end terraform deployer checks with a fake `terraform` binary.
//! No cloud credentials or network access.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "deliver-terraform-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("infra")).unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("infra/main.tf"), "# fixture\n").unwrap();
        Self { dir }
    }

    fn shim(&self, plan_kind: &str) {
        let log = self.dir.join("terraform.log");
        let script = format!(
            r#"#!/bin/sh
set -eu
LOG='{log}'
KIND='{plan_kind}'
printf '%s\n' "$*" >> "$LOG"
if [ -n "${{TF_TEST_ENV:-}}" ]; then
  printf 'env:%s=%s\n' "${{1-}}" "$TF_TEST_ENV" >> "$LOG"
fi
cmd="${{1-}}"
shift || true
case "$cmd" in
  version)
    echo "Terraform v0.0.0-fixture"
    exit 0
    ;;
  validate)
    if [ -f "{dir}/validate-fails" ]; then
      printf 'Error: Unsupported argument\n  on main.tf line 1: bogus = true\n' >&2
      exit 1
    fi
    exit 0
    ;;
  init|apply)
    exit 0
    ;;
  plan)
    out=""
    for arg in "$@"; do
      case "$arg" in
        -out=*) out="${{arg#-out=}}" ;;
        -var-file=*)
          vf="${{arg#-var-file=}}"
          if [ -f "$vf" ]; then
            printf 'var-file:%s=%s\n' "$vf" "$(cat "$vf")" >> "$LOG"
          fi
          ;;
      esac
    done
    if [ -z "$out" ]; then
      echo "missing -out" >&2
      exit 1
    fi
    mkdir -p "$(dirname "$out")"
    printf 'fake-plan\n' > "$out"
    exit 0
    ;;
  show)
    case "$KIND" in
      delete)
        cat <<'JSON'
{{"resource_changes":[{{"address":"null_resource.gone","change":{{"actions":["delete"]}}}}]}}
JSON
        ;;
      replace)
        cat <<'JSON'
{{"resource_changes":[{{"address":"null_resource.app","change":{{"actions":["delete","create"]}}}}]}}
JSON
        ;;
      *)
        cat <<'JSON'
{{"resource_changes":[{{"address":"null_resource.web","change":{{"actions":["create"]}}}},{{"address":"null_resource.cfg","change":{{"actions":["update"]}}}}]}}
JSON
        ;;
    esac
    exit 0
    ;;
  output)
    cat <<'JSON'
{{"endpoint":{{"sensitive":false,"type":"string","value":"https://app.example.test"}},"db_password":{{"sensitive":true,"type":"string","value":"tf-output-secret-value"}}}}
JSON
    exit 0
    ;;
  *)
    echo "unexpected terraform command: $cmd" >&2
    exit 1
    ;;
esac
"#,
            log = log.display(),
            dir = self.dir.display(),
            plan_kind = plan_kind
        );
        for name in ["terraform", "tofu"] {
            let path = self.dir.join("bin").join(name);
            fs::write(&path, &script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn config(&self, extra: &str) {
        fs::write(
            self.dir.join(".deliver.yml"),
            format!(
                "version: 1\napp: demo\ndefaults: {{target: local}}\ntargets:\n  local: {{method: local, dir: .}}\nservices:\n  infra:\n    deployer: terraform\n    config:\n      dir: infra\n{extra}"
            ),
        )
        .unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Command::new(env!("CARGO_BIN_EXE_deliver"))
            .current_dir(&self.dir)
            .env("PATH", path)
            .args(args)
            .output()
            .unwrap()
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("terraform.log")).unwrap_or_default()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn deploy(fixture: &Fixture) -> Output {
    fixture.run(&[
        "deploy",
        "--yes",
        "--no-soak",
        "--sha",
        "1234567890abcdef1234567890abcdef12345678",
    ])
}

#[test]
fn clean_plan_applies() {
    let fixture = Fixture::new("clean");
    fixture.shim("clean");
    fixture.config("      outputs_file: tf-outputs.json\n");
    let out = deploy(&fixture);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    let log = fixture.log();
    assert!(log.contains("init "), "{log}");
    assert!(log.contains("plan "), "{log}");
    assert!(log.contains("show -json"), "{log}");
    assert!(log.contains("apply "), "{log}");
    assert!(log.contains("output -json"), "{log}");
}

#[test]
fn delete_plan_aborts_before_apply_unless_allowed() {
    let blocked = Fixture::new("delete-blocked");
    blocked.shim("delete");
    blocked.config("");
    let out = deploy(&blocked);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(body.contains("null_resource.gone"), "{body}");
    assert!(body.contains("allow_destroy: true"), "{body}");
    let log = blocked.log();
    assert!(log.contains("show -json"), "{log}");
    assert!(!log.lines().any(|line| line.starts_with("apply")), "{log}");

    let allowed = Fixture::new("delete-allowed");
    allowed.shim("delete");
    allowed.config("      allow_destroy: true\n");
    let out = deploy(&allowed);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    let log = allowed.log();
    assert!(log.lines().any(|line| line.starts_with("apply")), "{log}");
    assert!(!log.contains("show -json"), "{log}");
}

#[test]
fn replace_plan_aborts_before_apply_unless_allowed() {
    let blocked = Fixture::new("replace-blocked");
    blocked.shim("replace");
    blocked.config("");
    let out = deploy(&blocked);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(body.contains("null_resource.app"), "{body}");
    let log = blocked.log();
    assert!(!log.lines().any(|line| line.starts_with("apply")), "{log}");

    let allowed = Fixture::new("replace-allowed");
    allowed.shim("replace");
    allowed.config("      allow_destroy: true\n");
    let out = deploy(&allowed);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    assert!(
        allowed.log().lines().any(|line| line.starts_with("apply")),
        "{}",
        allowed.log()
    );
}

#[test]
fn outputs_file_is_written_with_mode_0600_and_values_stay_out_of_logs() {
    let fixture = Fixture::new("outputs");
    fixture.shim("clean");
    fixture.config("      outputs_file: tf-outputs.json\n");
    let out = deploy(&fixture);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    let path = fixture.dir.join("tf-outputs.json");
    let json = fs::read_to_string(&path).unwrap();
    assert!(json.contains("https://app.example.test"), "{json}");
    assert!(json.contains("tf-output-secret-value"), "{json}");
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "mode {mode:o}");
    assert!(
        !body.contains("tf-output-secret-value"),
        "sensitive output leaked into logs:\n{body}"
    );
    assert!(
        !body.contains("https://app.example.test"),
        "output values leaked into logs:\n{body}"
    );
}

#[test]
fn env_is_forwarded_to_destroy_guard_and_outputs_without_leaking_secrets() {
    let fixture = Fixture::new("env-forward");
    fixture.shim("clean");
    fs::write(
        fixture.dir.join(".env.tf"),
        "TF_BACKEND_TOKEN=tf-backend-secret-token-99\n",
    )
    .unwrap();
    fs::write(
        fixture.dir.join(".deliver.yml"),
        "version: 1\napp: demo\nsecrets:\n  providers:\n    - file: .env.tf\n  vars:\n    TF_BACKEND_TOKEN: {required: true}\ndefaults: {target: local}\ntargets:\n  local: {method: local, dir: .}\nservices:\n  infra:\n    deployer: terraform\n    config:\n      dir: infra\n      outputs_file: tf-outputs.json\n      env:\n        TF_TEST_ENV: \"{secret:TF_BACKEND_TOKEN}\"\n",
    )
    .unwrap();

    let plan_out = fixture.run(&["plan", "--json"]);
    let plan_body = text(&plan_out);
    assert!(plan_out.status.success(), "{plan_body}");
    assert!(
        !plan_body.contains("tf-backend-secret-token-99"),
        "secret leaked into plan --json:\n{plan_body}"
    );

    let out = deploy(&fixture);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    assert!(
        !body.contains("tf-backend-secret-token-99"),
        "secret leaked into deploy output:\n{body}"
    );
    let log = fixture.log();
    assert!(
        log.contains("env:show=tf-backend-secret-token-99"),
        "show -json did not receive config.env:\n{log}"
    );
    assert!(
        log.contains("env:output=tf-backend-secret-token-99"),
        "output -json did not receive config.env:\n{log}"
    );
}

fn preflight(fixture: &Fixture) -> Output {
    fixture.run(&["preflight"])
}

#[test]
fn preflight_passes_offline_and_never_plans_or_applies() {
    let fixture = Fixture::new("pf-pass");
    fixture.shim("clean");
    fixture.config("");
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    assert!(body.contains("`terraform version` answers"), "{body}");
    assert!(body.contains("`terraform validate` passes"), "{body}");
    let log = fixture.log();
    assert!(log.contains("init -input=false -backend=false"), "{log}");
    assert!(log.contains("validate -no-color"), "{log}");
    for forbidden in ["plan ", "apply ", "workspace ", "output ", "show "] {
        assert!(!log.contains(forbidden), "{log}");
    }
}

#[test]
fn preflight_skips_init_when_already_initialized() {
    let fixture = Fixture::new("pf-initialized");
    fixture.shim("clean");
    fixture.config("");
    fs::create_dir_all(fixture.dir.join("infra/.terraform")).unwrap();
    let out = preflight(&fixture);
    assert!(out.status.success(), "{}", text(&out));
    let log = fixture.log();
    assert!(!log.contains("init"), "{log}");
    assert!(log.contains("validate -no-color"), "{log}");
}

#[test]
fn preflight_init_opt_in_initializes_the_backend() {
    let fixture = Fixture::new("pf-init");
    fixture.shim("clean");
    fixture.config("      preflight_init: true\n      backend_config: [backend.hcl, \"bucket=demo\"]\n      env: {TF_TEST_ENV: preflight-fixture-value}\n");
    fs::write(fixture.dir.join("infra/backend.hcl"), "# fixture\n").unwrap();
    let out = preflight(&fixture);
    assert!(out.status.success(), "{}", text(&out));
    let log = fixture.log();
    assert!(
        log.contains(
            "init -input=false -backend-config=backend.hcl -backend-config=bucket=demo -no-color"
        ),
        "{log}"
    );
    assert!(log.contains("env:init=preflight-fixture-value"), "{log}");
    assert!(!log.contains("-backend=false"), "{log}");
}

#[test]
fn preflight_uses_the_configured_binary() {
    let fixture = Fixture::new("pf-tofu");
    fixture.shim("clean");
    fixture.config("      binary: tofu\n");
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(out.status.success(), "{body}");
    assert!(body.contains("`tofu validate` passes"), "{body}");
}

#[test]
fn preflight_refuses_a_missing_binary() {
    let fixture = Fixture::new("pf-nobin");
    fixture.shim("clean");
    fixture.config("      binary: tofu-missing\n");
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert_eq!(
        body.matches("required tool not installed locally: tofu-missing")
            .count(),
        1,
        "{body}"
    );
}

#[test]
fn preflight_refuses_a_missing_dir_var_file_and_backend_file() {
    let fixture = Fixture::new("pf-inputs");
    fixture.shim("clean");
    fixture.config(
        "      var_files: [prod.tfvars]\n      backend_config: [backend.hcl, \"bucket=demo\"]\n",
    );
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(body.contains("infra/prod.tfvars"), "{body}");
    assert!(body.contains("infra/backend.hcl"), "{body}");
    assert!(!body.contains("bucket=demo"), "{body}");
    assert!(!fixture.log().contains("validate"), "{}", fixture.log());

    fs::remove_dir_all(fixture.dir.join("infra")).unwrap();
    let body = text(&preflight(&fixture));
    assert!(
        body.contains("missing file referenced by config: infra"),
        "{body}"
    );
}

#[test]
fn preflight_checks_input_files_relative_to_the_terraform_root() {
    let fixture = Fixture::new("pf-relative-files");
    fixture.shim("clean");
    fixture.config("      var_files: [prod.tfvars]\n      backend_config: [backend.hcl]\n");
    // Files at the repository root are not the files Terraform will read.
    for name in ["prod.tfvars", "backend.hcl"] {
        fs::write(fixture.dir.join(name), "# wrong location\n").unwrap();
    }
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(body.contains("infra/prod.tfvars"), "{body}");
    assert!(body.contains("infra/backend.hcl"), "{body}");

    // A directory is not a readable input file either.
    fs::create_dir(fixture.dir.join("infra/prod.tfvars")).unwrap();
    fs::write(fixture.dir.join("infra/backend.hcl"), "# fixture\n").unwrap();
    assert!(!preflight(&fixture).status.success());

    fs::remove_dir(fixture.dir.join("infra/prod.tfvars")).unwrap();
    fs::write(fixture.dir.join("infra/prod.tfvars"), "# fixture\n").unwrap();
    let out = preflight(&fixture);
    assert!(out.status.success(), "{}", text(&out));
}

#[test]
fn preflight_refuses_a_root_without_terraform_files() {
    let fixture = Fixture::new("pf-empty");
    fixture.shim("clean");
    fixture.config("");
    fs::remove_file(fixture.dir.join("infra/main.tf")).unwrap();
    fs::write(fixture.dir.join("infra/notes.txt"), "x").unwrap();
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(body.contains("has no .tf or .tf.json files"), "{body}");

    fs::write(fixture.dir.join("infra/main.tf.json"), "{}").unwrap();
    assert!(preflight(&fixture).status.success());
}

#[test]
fn preflight_reports_a_failing_validate_cleanly() {
    let fixture = Fixture::new("pf-validate");
    fixture.shim("clean");
    fixture.config("");
    fs::write(fixture.dir.join("validate-fails"), "").unwrap();
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(
        body.contains("`terraform validate` rejects infra"),
        "{body}"
    );
    assert!(body.contains("Unsupported argument"), "{body}");
    assert!(!fixture.log().contains("plan "), "{}", fixture.log());
}

#[test]
fn preflight_names_env_secrets_nothing_provides() {
    let fixture = Fixture::new("pf-secret");
    fixture.shim("clean");
    fs::write(
        fixture.dir.join(".deliver.yml"),
        "version: 1\napp: demo\nsecrets:\n  vars:\n    TF_BACKEND_TOKEN: {required: true}\ndefaults: {target: local}\ntargets:\n  local: {method: local, dir: .}\nservices:\n  infra:\n    deployer: terraform\n    config:\n      dir: infra\n      env:\n        TF_TOKEN: \"{secret:TF_BACKEND_TOKEN}\"\n",
    )
    .unwrap();
    let out = preflight(&fixture);
    let body = text(&out);
    assert!(!out.status.success(), "{body}");
    assert!(
        body.contains("env TF_TOKEN needs secret 'TF_BACKEND_TOKEN'"),
        "{body}"
    );
}

#[test]
fn status_and_history_read_back_local_terraform_applies_without_ssh() {
    let fixture = Fixture::new("status-history");
    fixture.shim("clean");
    fixture.config("");

    let sha1 = "1111111111111111111111111111111111111111";
    let sha2 = "2222222222222222222222222222222222222222";

    let out1 = fixture.run(&[
        "deploy",
        "--yes",
        "--no-soak",
        "--version",
        "v1.0.0",
        "--sha",
        sha1,
    ]);
    assert!(out1.status.success(), "{}", text(&out1));

    let out2 = fixture.run(&[
        "deploy",
        "--yes",
        "--no-soak",
        "--version",
        "v1.1.0",
        "--sha",
        sha2,
    ]);
    assert!(out2.status.success(), "{}", text(&out2));

    let history_file = fixture.dir.join(".deliver/history.tsv");
    let raw_history = fs::read_to_string(&history_file).expect("history.tsv written");
    let rows: Vec<&str> = raw_history.lines().collect();
    assert_eq!(rows.len(), 2, "{raw_history}");
    for (idx, (row, (ver, sha))) in rows
        .iter()
        .zip([("v1.0.0", sha1), ("v1.1.0", sha2)])
        .enumerate()
    {
        let cols: Vec<&str> = row.split('\t').collect();
        assert_eq!(cols.len(), 8, "{row}");
        assert_eq!(cols[0], (idx + 1).to_string());
        assert_eq!(cols[2], ver);
        assert_eq!(cols[3], sha);
        assert_eq!(cols[5], "deploy");
        assert_eq!(cols[6], "demo");
        assert_eq!(cols[7], "infra");
    }

    let status_out = fixture.run(&["status"]);
    let status_body = text(&status_out);
    assert!(status_out.status.success(), "{status_body}");
    assert!(status_body.contains("infra"), "{status_body}");
    assert!(status_body.contains("v1.1.0"), "{status_body}");
    assert!(status_body.contains(&sha2[..10]), "{status_body}");
    assert!(
        status_body.contains("2 deploy(s) recorded"),
        "{status_body}"
    );

    let status_json_out = fixture.run(&["status", "--json"]);
    assert!(
        status_json_out.status.success(),
        "{}",
        text(&status_json_out)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&status_json_out.stdout).expect("valid status --json");
    let arr = parsed.as_array().expect("status array");
    assert_eq!(arr.len(), 1, "{parsed}");
    assert_eq!(arr[0]["service"], "infra");
    assert_eq!(arr[0]["reachable"], true);
    assert_eq!(arr[0]["live"]["kind"], "not_applicable");
    assert!(arr[0]["live_path"].is_null(), "{}", arr[0]);
    let hist = arr[0]["history"].as_array().expect("history array");
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0]["release"], "v1.1.0");
    assert_eq!(hist[0]["sha"], sha2);
    assert_eq!(hist[1]["release"], "v1.0.0");
    assert_eq!(hist[1]["sha"], sha1);

    let history_out = fixture.run(&["history"]);
    let history_body = text(&history_out);
    assert!(history_out.status.success(), "{history_body}");
    assert!(history_body.contains("v1.1.0"), "{history_body}");
    assert!(history_body.contains("v1.0.0"), "{history_body}");
    assert!(history_body.contains(&sha2[..10]), "{history_body}");
    assert!(history_body.contains(&sha1[..10]), "{history_body}");
}

#[test]
fn plan_and_plan_json_never_print_secret_vars_or_env_values() {
    let fixture = Fixture::new("plan-secrets");
    fixture.shim("clean");
    fs::write(
        fixture.dir.join(".env.tf"),
        "TF_VAR_SECRET=var'secret-token-99\nTF_SHORT_VAR=s3cr\nTF_ENV_SECRET=env'secret-token-88\nTF_SHORT_ENV=e4cr\n",
    )
    .unwrap();
    fs::write(
        fixture.dir.join(".deliver.yml"),
        "version: 1\napp: demo\nsecrets:\n  providers:\n    - file: .env.tf\n  vars:\n    TF_VAR_SECRET: {required: true}\n    TF_SHORT_VAR: {required: true}\n    TF_ENV_SECRET: {required: true}\n    TF_SHORT_ENV: {required: true}\ndefaults: {target: local}\ntargets:\n  local: {method: local, dir: .}\nservices:\n  infra:\n    deployer: terraform\n    config:\n      dir: infra\n      vars:\n        api_key: \"{secret:TF_VAR_SECRET}\"\n        short_pin: \"{secret:TF_SHORT_VAR}\"\n        app_version: \"{version}\"\n      env:\n        TF_TEST_ENV: \"{secret:TF_ENV_SECRET}\"\n        TF_SHORT_FLAG: \"{secret:TF_SHORT_ENV}\"\n",
    )
    .unwrap();

    let secrets = ["var'secret-token-99", "s3cr", "env'secret-token-88", "e4cr"];

    let plan_out = fixture.run(&["plan"]);
    let plan_body = text(&plan_out);
    assert!(plan_out.status.success(), "{plan_body}");
    assert!(
        plan_body.contains("-var=api_key=${DELIVER_TF_SECRET_VAR_0}"),
        "{plan_body}"
    );
    for secret in secrets {
        assert!(
            !plan_body.contains(secret),
            "secret '{secret}' leaked into `deliver plan`:\n{plan_body}"
        );
    }

    let json_out = fixture.run(&["plan", "--json"]);
    let json_body = text(&json_out);
    assert!(json_out.status.success(), "{json_body}");
    let parsed: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("valid plan --json");
    assert!(parsed.as_array().is_some_and(|a| !a.is_empty()));
    for secret in secrets {
        assert!(
            !json_body.contains(secret),
            "secret '{secret}' leaked into `deliver plan --json`:\n{json_body}"
        );
    }

    let deploy_out = deploy(&fixture);
    let deploy_body = text(&deploy_out);
    assert!(deploy_out.status.success(), "{deploy_body}");
    for secret in secrets {
        assert!(
            !deploy_body.contains(secret),
            "secret '{secret}' leaked into `deliver deploy`:\n{deploy_body}"
        );
    }
    let log = fixture.log();
    assert!(
        log.contains("env:plan=env'secret-token-88"),
        "plan did not receive secret env:\n{log}"
    );
    assert!(
        log.contains("-var=api_key=var'secret-token-99") && log.contains("-var=short_pin=s3cr"),
        "plan did not receive secret -var arguments:\n{log}"
    );
}

#[test]
fn rollback_and_rollback_to_refuse_terraform_with_actionable_message() {
    let fixture = Fixture::new("rollback-refusal");
    fixture.shim("clean");
    fixture.config("");

    let deploy_out = deploy(&fixture);
    assert!(deploy_out.status.success(), "{}", text(&deploy_out));

    // Read the recorded deploy id so we can also test `rollback --to <id>`.
    let status_json = fixture.run(&["status", "--json"]);
    assert!(status_json.status.success(), "{}", text(&status_json));
    let parsed: serde_json::Value = serde_json::from_slice(&status_json.stdout).unwrap();
    let deploy_id = parsed[0]["history"][0]["deploy_id"]
        .as_str()
        .expect("deploy_id")
        .to_string();

    for args in [
        vec!["rollback", "--yes"],
        vec!["rollback", "--dry-run"],
        vec!["rollback", "--yes", "--to", deploy_id.as_str()],
    ] {
        let out = fixture.run(&args);
        let body = text(&out);
        assert_eq!(out.status.code(), Some(2), "{args:?}:\n{body}");
        assert!(body.contains("infra:"), "{args:?}:\n{body}");
        assert!(
            body.contains("terraform infrastructure state cannot be rolled back"),
            "{args:?}:\n{body}"
        );
        assert!(body.contains("revert the git commit"), "{args:?}:\n{body}");
        assert!(body.contains("deliver deploy"), "{args:?}:\n{body}");
        assert!(
            body.contains("nothing was changed on the target"),
            "{args:?}:\n{body}"
        );
    }
}

#[test]
fn successful_apply_is_recorded_when_outputs_cannot_be_written() {
    let fixture = Fixture::new("review-output-failure");
    fixture.shim("clean");
    fixture.config("      outputs_file: blocked/outputs.json\n");
    fs::write(fixture.dir.join("blocked"), "not a directory").unwrap();
    let out = deploy(&fixture);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(fixture.log().lines().any(|l| l.starts_with("apply ")));
    assert!(
        fixture.dir.join(".deliver/history.tsv").is_file(),
        "successful apply was not recorded after output export failed:\n{}",
        text(&out)
    );
    let status = fixture.run(&["status", "--json"]);
    assert!(status.status.success(), "{}", text(&status));
    let parsed: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(parsed[0]["history"].as_array().unwrap().len(), 1);
    assert_eq!(
        parsed[0]["history"][0]["sha"],
        "1234567890abcdef1234567890abcdef12345678"
    );
}

#[test]
fn secret_collection_and_string_vars_preserve_terraform_var_semantics() {
    let fixture = Fixture::new("secret-collections-shim");
    fixture.shim("clean");
    fs::write(
        fixture.dir.join(".env.tf"),
        concat!(
            "DUMMY_STR=str'with$meta and spaces\n",
            "DUMMY_RAW_BRACES={literal-string-not-map}\n",
            "DUMMY_MAP={token=\"dummy-map-token\"}\n",
            "DUMMY_LIST=[\"alpha-secret\",\"beta-secret\"]\n",
            "DUMMY_OBJ={host=\"db.internal.test\",port=5432}\n",
        ),
    )
    .unwrap();
    fs::write(
        fixture.dir.join(".deliver.yml"),
        concat!(
            "version: 1\n",
            "app: demo-secret-collections\n",
            "secrets:\n",
            "  providers:\n",
            "    - file: .env.tf\n",
            "  vars:\n",
            "    DUMMY_STR: {required: true}\n",
            "    DUMMY_RAW_BRACES: {required: true}\n",
            "    DUMMY_MAP: {required: true}\n",
            "    DUMMY_LIST: {required: true}\n",
            "    DUMMY_OBJ: {required: true}\n",
            "defaults: {target: local}\n",
            "targets:\n",
            "  local: {method: local, dir: .}\n",
            "services:\n",
            "  infra:\n",
            "    deployer: terraform\n",
            "    config:\n",
            "      dir: infra\n",
            "      vars:\n",
            "        api_token: \"{secret:DUMMY_STR}\"\n",
            "        raw_braces: \"{secret:DUMMY_RAW_BRACES}\"\n",
            "        credentials: \"{secret:DUMMY_MAP}\"\n",
            "        items: \"{secret:DUMMY_LIST}\"\n",
            "        endpoint: \"{secret:DUMMY_OBJ}\"\n",
        ),
    )
    .unwrap();

    let secrets = [
        "str'with$meta and spaces",
        "{literal-string-not-map}",
        "dummy-map-token",
        "alpha-secret",
        "beta-secret",
        "db.internal.test",
    ];

    for args in [vec!["plan"], vec!["plan", "--json"]] {
        let out = fixture.run(&args);
        let body = text(&out);
        assert!(out.status.success(), "{args:?}:\n{body}");
        for secret in secrets {
            assert!(
                !body.contains(secret),
                "secret '{secret}' leaked into {args:?}:\n{body}"
            );
        }
    }

    let deploy_out = deploy(&fixture);
    let deploy_body = text(&deploy_out);
    assert!(deploy_out.status.success(), "{deploy_body}");
    for secret in secrets {
        assert!(
            !deploy_body.contains(secret),
            "secret '{secret}' leaked into `deliver deploy`:\n{deploy_body}"
        );
    }

    let log = fixture.log();
    assert!(
        log.contains("-var=api_token=str'with$meta and spaces"),
        "{log}"
    );
    assert!(
        log.contains("-var=raw_braces={literal-string-not-map}"),
        "{log}"
    );
    assert!(
        log.contains("-var=credentials={token=\"dummy-map-token\"}"),
        "{log}"
    );
    assert!(
        log.contains("-var=items=[\"alpha-secret\",\"beta-secret\"]"),
        "{log}"
    );
    assert!(
        log.contains("-var=endpoint={host=\"db.internal.test\",port=5432}"),
        "{log}"
    );
}

#[test]
fn real_terraform_parses_secret_strings_maps_lists_and_objects_provider_free() {
    match Command::new("terraform").arg("version").output() {
        Ok(out) if out.status.success() => {}
        _ => {
            eprintln!("skipping real_terraform test: terraform binary not available on PATH");
            return;
        }
    }

    let fixture = Fixture::new("real-tf-secret-types");
    // Do not install the fake shim so `deliver` invokes the real `terraform` on PATH.
    fs::write(
        fixture.dir.join("infra/main.tf"),
        r#"
variable "api_token" {
  type = string
}

variable "raw_braces" {
  type = string
}

variable "credentials" {
  type = map(string)
}

variable "items" {
  type = list(string)
}

variable "endpoint" {
  type = object({
    host = string
    port = number
  })
}

output "api_token" {
  value     = var.api_token
  sensitive = true
}

output "raw_braces" {
  value     = var.raw_braces
  sensitive = true
}

output "credentials" {
  value     = var.credentials
  sensitive = true
}

output "items" {
  value     = var.items
  sensitive = true
}

output "endpoint" {
  value     = var.endpoint
  sensitive = true
}
"#,
    )
    .unwrap();
    fs::write(
        fixture.dir.join("infra/defaults.tfvars"),
        "credentials = { token = \"default-placeholder\" }\n",
    )
    .unwrap();
    fs::write(
        fixture.dir.join(".env.tf"),
        concat!(
            "DUMMY_STR=str'with$meta and spaces\n",
            "DUMMY_RAW_BRACES={literal-string-not-map}\n",
            "DUMMY_MAP={token=\"dummy-map-token\"}\n",
            "DUMMY_LIST=[\"alpha-secret\",\"beta-secret\"]\n",
            "DUMMY_OBJ={host=\"db.internal.test\",port=5432}\n",
        ),
    )
    .unwrap();
    fs::write(
        fixture.dir.join(".deliver.yml"),
        concat!(
            "version: 1\n",
            "app: demo-real-tf\n",
            "secrets:\n",
            "  providers:\n",
            "    - file: .env.tf\n",
            "  vars:\n",
            "    DUMMY_STR: {required: true}\n",
            "    DUMMY_RAW_BRACES: {required: true}\n",
            "    DUMMY_MAP: {required: true}\n",
            "    DUMMY_LIST: {required: true}\n",
            "    DUMMY_OBJ: {required: true}\n",
            "defaults: {target: local}\n",
            "targets:\n",
            "  local: {method: local, dir: .}\n",
            "services:\n",
            "  infra:\n",
            "    deployer: terraform\n",
            "    config:\n",
            "      dir: infra\n",
            "      var_files: [defaults.tfvars]\n",
            "      outputs_file: tf-outputs.json\n",
            "      env:\n",
            "        CHECKPOINT_DISABLE: \"1\"\n",
            "      vars:\n",
            "        api_token: \"{secret:DUMMY_STR}\"\n",
            "        raw_braces: \"{secret:DUMMY_RAW_BRACES}\"\n",
            "        credentials: \"{secret:DUMMY_MAP}\"\n",
            "        items: \"{secret:DUMMY_LIST}\"\n",
            "        endpoint: \"{secret:DUMMY_OBJ}\"\n",
        ),
    )
    .unwrap();

    let secrets = [
        "str'with$meta and spaces",
        "{literal-string-not-map}",
        "dummy-map-token",
        "alpha-secret",
        "beta-secret",
        "db.internal.test",
    ];

    for args in [vec!["plan"], vec!["plan", "--json"]] {
        let out = fixture.run(&args);
        let body = text(&out);
        assert!(out.status.success(), "{args:?}:\n{body}");
        for secret in secrets {
            assert!(
                !body.contains(secret),
                "secret '{secret}' leaked into {args:?}:\n{body}"
            );
        }
    }

    let deploy_out = deploy(&fixture);
    let deploy_body = text(&deploy_out);
    assert!(deploy_out.status.success(), "{deploy_body}");
    for secret in secrets {
        assert!(
            !deploy_body.contains(secret),
            "secret '{secret}' leaked into `deliver deploy`:\n{deploy_body}"
        );
    }

    let outputs_raw =
        fs::read_to_string(fixture.dir.join("tf-outputs.json")).expect("tf-outputs.json exported");
    let outputs: serde_json::Value =
        serde_json::from_str(&outputs_raw).expect("valid tf-outputs.json");
    assert_eq!(outputs["api_token"]["value"], "str'with$meta and spaces");
    assert_eq!(outputs["raw_braces"]["value"], "{literal-string-not-map}");
    assert_eq!(
        outputs["credentials"]["value"],
        serde_json::json!({"token": "dummy-map-token"})
    );
    assert_eq!(
        outputs["items"]["value"],
        serde_json::json!(["alpha-secret", "beta-secret"])
    );
    assert_eq!(
        outputs["endpoint"]["value"],
        serde_json::json!({"host": "db.internal.test", "port": 5432})
    );
}

#[test]
fn examples_terraform_config_passes_deliver_validate() {
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/terraform/.deliver.yml");
    let out = Command::new(env!("CARGO_BIN_EXE_deliver"))
        .arg("--config")
        .arg(&example)
        .arg("validate")
        .output()
        .unwrap();
    let body = text(&out);
    assert!(
        out.status.success(),
        "examples/terraform/.deliver.yml failed `deliver validate`:\n{body}"
    );
}

#[test]
fn deliver_init_scaffolds_valid_terraform_config() {
    let fixture = Fixture::new("init-roundtrip");
    let tf_dir = fixture.dir.join("infra/terraform");
    fs::create_dir_all(&tf_dir).unwrap();
    fs::write(tf_dir.join("main.tf"), "terraform {}\n").unwrap();
    // Remove the fixture's default `infra/main.tf` so `infra/terraform/` is detected.
    let _ = fs::remove_file(fixture.dir.join("infra/main.tf"));

    let init_out = Command::new(env!("CARGO_BIN_EXE_deliver"))
        .args(["init", "--path"])
        .arg(&fixture.dir)
        .arg("--write")
        .output()
        .unwrap();
    let init_body = text(&init_out);
    assert!(init_out.status.success(), "{init_body}");
    assert!(init_body.contains("deployer: terraform"), "{init_body}");
    assert!(init_body.contains("method: local"), "{init_body}");

    let cfg = fixture.dir.join(".deliver.yml");
    assert!(cfg.exists());

    let validate_out = Command::new(env!("CARGO_BIN_EXE_deliver"))
        .current_dir(&fixture.dir)
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    let validate_body = text(&validate_out);
    assert!(validate_out.status.success(), "{validate_body}");

    let plan_out = Command::new(env!("CARGO_BIN_EXE_deliver"))
        .current_dir(&fixture.dir)
        .arg("--config")
        .arg(&cfg)
        .arg("plan")
        .output()
        .unwrap();
    let plan_body = text(&plan_out);
    assert!(plan_out.status.success(), "{plan_body}");
    assert!(plan_body.contains("terraform init"), "{plan_body}");
    assert!(plan_body.contains("terraform plan"), "{plan_body}");
    assert!(plan_body.contains("terraform apply"), "{plan_body}");
}
