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
cmd="${{1-}}"
shift || true
case "$cmd" in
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
            plan_kind = plan_kind
        );
        let path = self.dir.join("bin/terraform");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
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
