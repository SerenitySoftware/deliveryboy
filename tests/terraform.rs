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
