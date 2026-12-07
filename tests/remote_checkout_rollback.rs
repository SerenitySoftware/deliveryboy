//! Fixture-only integration tests for `docker-compose` `mode: remote_checkout`,
//! per-service image rollback, `deliver deploy --json` NDJSON events, explicit
//! `--sha`, output redaction, and exit codes.

#![cfg(unix)]

use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

fn deliver_bin() -> &'static str {
    env!("CARGO_BIN_EXE_deliver")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "deliver-remote-checkout-{name}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Minimal loopback HTTP fixture serving a fixed status code.
struct HttpFixture {
    url: String,
    _handle: thread::JoinHandle<()>,
}

impl HttpFixture {
    fn start(status: u16, requests: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let reason = match status {
            200 => "OK",
            503 => "Service Unavailable",
            _ => "Status",
        };
        let body = Arc::new(format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
        ));
        let handle = thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(body.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            url: format!("http://{addr}/health"),
            _handle: handle,
        }
    }
}

/// Install a fake `docker` binary in `bin_dir` that logs every invocation to
/// `log_path` and simulates Compose service discovery, image tagging, and
/// optional missing rollback tags or secret leakage.
fn write_fake_docker(bin_dir: &Path, log_path: &Path, script_body: &str) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let docker = bin_dir.join("docker");
    let full = format!(
        "#!/bin/sh\nset -e\nprintf '%s\\n' \"$*\" >> '{}'\n{script_body}\n",
        log_path.display()
    );
    std::fs::write(&docker, full).unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn path_with(bin_dir: &Path) -> String {
    let existing = std::env::var("PATH").unwrap_or_default();
    format!("{}:{existing}", bin_dir.display())
}

fn run_deliver(config: &Path, bin_dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(deliver_bin());
    cmd.env("PATH", path_with(bin_dir))
        .arg("--config")
        .arg(config)
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn parse_ndjson(stdout: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(stdout);
    let mut events = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let parsed: Value = serde_json::from_str(line).unwrap_or_else(|e| {
            panic!(
                "stdout line {} is not valid JSON: {e}\nline: {line:?}\nfull stdout:\n{text}",
                idx + 1
            )
        });
        events.push(parsed);
    }
    assert!(!events.is_empty(), "expected NDJSON events on stdout");
    events
}

const MULTI_SERVICE_FAKE_DOCKER: &str = r#"
case "$1" in
  compose)
    shift
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -p|-f) shift 2 ;;
        *) break ;;
      esac
    done
    case "$1" in
      version) echo "Docker Compose version v2.29.0" ;;
      config)
        case "$2" in
          --services) printf 'web\nworker\n' ;;
          --images)
            if [ -n "$3" ]; then echo "myapp-$3:latest";
            else printf 'myapp-web:latest\nmyapp-worker:latest\n'; fi ;;
          *) printf 'services:\n  web:\n    image: myapp-web:latest\n  worker:\n    image: myapp-worker:latest\n' ;;
        esac
        ;;
      ps)
        case "$3" in
          web) echo "cid-web" ;;
          worker) echo "cid-worker" ;;
        esac
        ;;
      up|down) ;;
    esac
    ;;
  inspect)
    fmt="$3"
    cid="$4"
    case "$fmt:$cid" in
      '{{.Image}}:cid-web') echo "sha256:oldweb" ;;
      '{{.Config.Image}}:cid-web') echo "myapp-web:latest" ;;
      '{{.Image}}:cid-worker') echo "sha256:oldworker" ;;
      '{{.Config.Image}}:cid-worker') echo "myapp-worker:latest" ;;
    esac
    ;;
  image)
    case "$2" in
      inspect)
        tag="$3"
        if [ -n "$MISSING_ROLLBACK_TAG" ] && [ "$tag" = "$MISSING_ROLLBACK_TAG" ]; then
          exit 1
        fi
        ;;
      prune) ;;
    esac
    ;;
  tag) ;;
esac
"#;

// Unlike the log-only fixture, this tracks tags and container image IDs. Compose
// starts the images its config selects, so retagging a historical name cannot
// make a rollback pass when the active config uses another name.
const STATEFUL_DOCKER: &str = r#"
case "$1" in
  compose)
    shift
    override=''
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -p) shift 2 ;;
        -f) case "$2" in *.override.yml) override="$2" ;; esac; shift 2 ;;
        *) break ;;
      esac
    done
    case "$1" in
      version) echo 'Docker Compose version v2.29.0' ;;
      config)
        case "$2" in
          --services) printf 'web\nworker\n' ;;
          --images) echo "myapp-$3:latest" ;;
          *) printf 'services:\n  web:\n    image: myapp-web:latest\n  worker:\n    image: myapp-worker:latest\n' ;;
        esac ;;
      ps) [ ! -f "$STATE_DIR/$3.image" ] || echo "cid-$3" ;;
      up)
        if [ -z "$override" ]; then
          for svc in web worker; do
            echo "sha256:new$svc" > "$STATE_DIR/myapp-$svc:latest"
            echo "sha256:new$svc" > "$STATE_DIR/$svc.image"
          done
        else
          for svc in web worker; do
            # Read the image from this service's override entry.
            selected=$(awk -v service="\"$svc\":" '$1==service {getline; gsub(/"/, "", $2); print $2}' "$override")
            [ -n "$selected" ]
            if [ "$IGNORE_OVERRIDE_SERVICE" = "$svc" ]; then selected="myapp-$svc:latest"; fi
            case "$selected" in
              sha256:*) echo "$selected" > "$STATE_DIR/$svc.image" ;;
              *) cat "$STATE_DIR/$selected" > "$STATE_DIR/$svc.image" ;;
            esac
          done
        fi ;;
      down) rm -f "$STATE_DIR/web.image" "$STATE_DIR/worker.image" ;;
    esac ;;
  inspect)
    svc="${4#cid-}"
    case "$3" in
      '{{.Image}}') cat "$STATE_DIR/$svc.image" ;;
      '{{.Config.Image}}') echo "myapp-$svc:v1" ;;
    esac ;;
  image)
    if [ "$2" = inspect ]; then
      if [ "$3" = --format ]; then ref="$5"; else ref="$3"; fi
      case "$ref" in
        sha256:*) id="$ref" ;;
        *) [ -f "$STATE_DIR/$ref" ] || exit 1; id=$(cat "$STATE_DIR/$ref") ;;
      esac
      [ "$3" != --format ] || echo "$id"
    fi ;;
  tag)
    case "$2" in
      sha256:*) id="$2" ;;
      *) id=$(cat "$STATE_DIR/$2") ;;
    esac
    echo "$id" > "$STATE_DIR/$3" ;;
esac
"#;

fn check_saved_images(name: &str, missing_worker: bool, ignore_override: bool) {
    let tmp = TempDir::new(name);
    let checkout = tmp.path().join("checkout");
    let state = tmp.path().join("state");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    for svc in ["web", "worker"] {
        if svc != "worker" || !missing_worker {
            std::fs::write(
                state.join(format!("{svc}.image")),
                format!("sha256:old{svc}\n"),
            )
            .unwrap();
            std::fs::write(
                state.join(format!("myapp-{svc}:v1")),
                format!("sha256:old{svc}\n"),
            )
            .unwrap();
        }
    }
    let bin = tmp.path().join("bin");
    let log = tmp.path().join("docker.log");
    write_fake_docker(&bin, &log, STATEFUL_DOCKER);
    let server = HttpFixture::start(503, 1);
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(&cfg, format!(
        "version: 1\napp: myapp\ndefaults: {{target: box}}\ntargets:\n  box:\n    method: local\n    dir: {}\n    sudo: false\nservices:\n  app:\n    deployer: docker-compose\n    config:\n      mode: remote_checkout\n      project: myapp\n      health:\n        url: {}\n        retries: 1\n        interval: 0\n",
        checkout.display(), server.url
    )).unwrap();
    let out = run_deliver(
        &cfg,
        &bin,
        &[
            "deploy",
            "--yes",
            "--json",
            "--no-soak",
            "--sha",
            "1234567890abcdef1234567890abcdef12345678",
        ],
        &[
            ("STATE_DIR", state.to_str().unwrap()),
            (
                "IGNORE_OVERRIDE_SERVICE",
                if ignore_override { "worker" } else { "" },
            ),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    let events = parse_ndjson(&out.stdout);
    let outcome = events.last().unwrap();
    let docker_log = std::fs::read_to_string(&log).unwrap();
    let failed = missing_worker || ignore_override;
    assert_eq!(outcome["rolled_back"], usize::from(!failed), "{outcome}");
    assert_eq!(outcome["rollback_failed"], usize::from(failed), "{outcome}");
    if failed {
        assert!(outcome["rollback_steps"][0]["restored_services"]
            .as_object()
            .unwrap()
            .is_empty());
    }
    let mut actual = serde_json::Map::new();
    for svc in ["web", "worker"] {
        let image = std::fs::read_to_string(state.join(format!("{svc}.image"))).unwrap();
        let expected = if missing_worker || (ignore_override && svc == "worker") {
            "new"
        } else {
            "old"
        };
        assert_eq!(
            image.trim(),
            format!("sha256:{expected}{svc}"),
            "{docker_log}"
        );
        actual.insert(svc.to_string(), Value::String(image.trim().to_string()));
    }
    let manifest = std::fs::read_dir(checkout.join(".deliver/rollback"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "tsv"))
        .unwrap();
    let manifest_text = std::fs::read_to_string(&manifest).unwrap();
    assert_eq!(manifest_text.lines().count(), 2, "{manifest_text}");
    if missing_worker {
        assert!(
            manifest_text.contains("worker\tabsent\t-\t-"),
            "{manifest_text}"
        );
        assert!(!docker_log.contains("up -d --no-build"), "{docker_log}");
        assert!(outcome["rollback_steps"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("worker"));
    } else if ignore_override {
        assert!(outcome["rollback_steps"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("rollback image mismatch for worker"));
        assert!(!docker_log.contains("tag myapp-web:deliver-rollback myapp-web:v1"));
    } else {
        assert!(docker_log.contains(".compose.yml -f "), "{docker_log}");
        assert!(
            docker_log.contains(".override.yml up -d --no-build --remove-orphans --pull never"),
            "{docker_log}"
        );
        for svc in ["web", "worker"] {
            assert_eq!(
                outcome["rollback_steps"][0]["restored_services"][svc],
                format!("myapp-{svc}:deliver-rollback")
            );
        }
    }
    // Optional proof capture uses only disposable fixture data and survives the
    // temp directory cleanup. It does not change the fixture's assertions.
    if let Some(dir) = std::env::var_os("DELIVER_ROLLBACK_PROOF_DIR") {
        let dir = PathBuf::from(dir).join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stdout.ndjson"), &out.stdout).unwrap();
        std::fs::write(dir.join("stderr.txt"), &out.stderr).unwrap();
        std::fs::write(dir.join("docker.txt"), &docker_log).unwrap();
        std::fs::write(dir.join("manifest.tsv"), manifest_text).unwrap();
        std::fs::write(
            dir.join("container-images.json"),
            serde_json::to_string_pretty(&actual).unwrap(),
        )
        .unwrap();
    }
}

#[test]
fn remote_checkout_absent_prior_service_refuses_rollback_for_the_whole_project() {
    check_saved_images("missing-prior-service", true, false);
}

#[test]
fn remote_checkout_changed_image_reference_restarts_every_saved_image_id() {
    check_saved_images("changed-image-tag", false, false);
}

#[test]
fn remote_checkout_wrong_restarted_image_reports_rollback_failure() {
    check_saved_images("wrong-restarted-image", false, true);
}

#[test]
fn remote_checkout_failed_health_rolls_back_all_services_and_emits_ndjson() {
    let tmp = TempDir::new("health-fail");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let log_path = tmp.path().join("docker.log");
    write_fake_docker(&bin_dir, &log_path, MULTI_SERVICE_FAKE_DOCKER);

    let server = HttpFixture::start(503, 1);
    let sha = "1234567890abcdef1234567890abcdef12345678";
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
      health:
        url: {url}
        expect_status: 200
        retries: 1
        interval: 0
"#,
            dir = target_dir.display(),
            url = server.url,
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--no-soak", "--sha", sha],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "failed health check must exit 1 even when rollback succeeds\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let events = parse_ndjson(&out.stdout);
    assert!(events.iter().any(|e| e["event"] == "step.started"));
    assert!(events
        .iter()
        .any(|e| e["event"] == "step.finished" && e["ok"] == false));
    assert!(events
        .iter()
        .any(|e| e["event"] == "rollback.started" && e["count"] == 1));
    assert!(events.iter().any(|e| {
        e["event"] == "rollback.step"
            && e["ok"] == true
            && e["restored_services"]["web"] == "myapp-web:deliver-rollback"
            && e["restored_services"]["worker"] == "myapp-worker:deliver-rollback"
    }));

    let outcome = events.last().unwrap();
    assert_eq!(outcome["event"], "deploy.outcome");
    assert_eq!(outcome["ok"], false);
    assert_eq!(outcome["sha"], sha);
    assert_eq!(outcome["release"], "1234567");
    assert_eq!(outcome["rolled_back"], 1);
    assert_eq!(outcome["rollback_failed"], 0);
    assert_eq!(outcome["abandoned"], false);
    assert_eq!(outcome["interrupted"], false);
    assert_eq!(outcome["rollback_steps"][0]["label"], "start services");
    assert_eq!(outcome["rollback_steps"][0]["ok"], true);
    assert_eq!(
        outcome["rollback_steps"][0]["restored_services"]["web"],
        "myapp-web:deliver-rollback"
    );
    assert_eq!(
        outcome["rollback_steps"][0]["restored_services"]["worker"],
        "myapp-worker:deliver-rollback"
    );

    let docker_log = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        docker_log.contains("tag sha256:oldweb myapp-web:deliver-rollback"),
        "{docker_log}"
    );
    assert!(
        docker_log.contains("tag sha256:oldworker myapp-worker:deliver-rollback"),
        "{docker_log}"
    );
    assert!(
        docker_log.contains("up -d --build --remove-orphans"),
        "{docker_log}"
    );
    assert!(!docker_log.contains("tag myapp-web:deliver-rollback myapp-web:latest"));
    let snapshots = target_dir.join(".deliver/rollback");
    let override_file = std::fs::read_dir(snapshots)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".override.yml"))
        .unwrap();
    let saved: Value =
        serde_yaml::from_str(&std::fs::read_to_string(override_file).unwrap()).unwrap();
    assert_eq!(saved["services"]["web"]["image"], "sha256:oldweb");
    assert_eq!(saved["services"]["worker"]["image"], "sha256:oldworker");
    assert!(
        docker_log.contains("up -d --no-build --remove-orphans"),
        "{docker_log}"
    );
}

#[test]
fn remote_checkout_incomplete_image_set_fails_rollback_without_mixed_stack() {
    let tmp = TempDir::new("incomplete-images");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let log_path = tmp.path().join("docker.log");
    write_fake_docker(&bin_dir, &log_path, MULTI_SERVICE_FAKE_DOCKER);

    let server = HttpFixture::start(503, 1);
    let sha = "abcdef0123456789abcdef0123456789abcdef01";
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
      health:
        url: {url}
        expect_status: 200
        retries: 1
        interval: 0
"#,
            dir = target_dir.display(),
            url = server.url,
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--no-soak", "--sha", sha],
        &[("MISSING_ROLLBACK_TAG", "myapp-worker:deliver-rollback")],
    );
    assert_eq!(out.status.code(), Some(1));

    let events = parse_ndjson(&out.stdout);
    let outcome = events.last().unwrap();
    assert_eq!(outcome["event"], "deploy.outcome");
    assert_eq!(outcome["ok"], false);
    assert_eq!(outcome["rolled_back"], 0);
    assert_eq!(outcome["rollback_failed"], 1);
    assert_eq!(outcome["rollback_steps"][0]["ok"], false);
    let detail = outcome["rollback_steps"][0]["detail"]
        .as_str()
        .unwrap_or("");
    assert!(
        detail.contains("no rollback image recorded for:") && detail.contains("worker"),
        "expected missing-service rollback detail, got: {detail:?}"
    );

    let docker_log = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        !docker_log.contains("up -d --no-build"),
        "must not start a mixed stack when a rollback image is missing:\n{docker_log}"
    );
}

#[test]
fn remote_checkout_first_release_unwinds_with_down_and_records_none() {
    let tmp = TempDir::new("first-release");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let log_path = tmp.path().join("docker.log");
    write_fake_docker(
        &bin_dir,
        &log_path,
        r#"
case "$1" in
  compose)
    shift
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -p|-f) shift 2 ;;
        *) break ;;
      esac
    done
    case "$1" in
      version) echo "Docker Compose version v2.29.0" ;;
      config)
        case "$2" in
          --services) printf 'web\nworker\n' ;;
          --images) printf 'myapp-web:latest\nmyapp-worker:latest\n' ;;
        esac
        ;;
      ps) ;; # no running containers
      up|down) ;;
    esac
    ;;
  image)
    case "$2" in
      inspect) exit 1 ;; # no prior images exist on first release
      prune) ;;
    esac
    ;;
esac
"#,
    );

    let server = HttpFixture::start(503, 1);
    let sha = "fedcba9876543210fedcba9876543210fedcba98";
    let cfg = tmp.path().join("deliver.yml");
    // Use `verify:` (runs after `record deploy`) so we exercise first-release
    // history recording (`none` + `rollback` row in `.deliver/history.tsv`).
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
    verify:
      - http:
          url: {url}
          expect_status: 200
          retries: 1
          interval: 0
"#,
            dir = target_dir.display(),
            url = server.url,
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--no-soak", "--sha", sha],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));

    let events = parse_ndjson(&out.stdout);
    let outcome = events.last().unwrap();
    assert_eq!(outcome["event"], "deploy.outcome");
    assert_eq!(outcome["ok"], false);
    assert_eq!(outcome["rolled_back"], 1);
    assert_eq!(outcome["rollback_failed"], 0);
    assert_eq!(outcome["rollback_steps"][0]["ok"], true);
    assert!(
        outcome["rollback_steps"][0]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("first release"),
        "outcome: {outcome}"
    );

    let docker_log = std::fs::read_to_string(&log_path).unwrap();
    assert!(docker_log.contains("down --remove-orphans"), "{docker_log}");
    assert!(!docker_log.contains("up -d --no-build"), "{docker_log}");

    let history = std::fs::read_to_string(target_dir.join(".deliver/history.tsv")).unwrap();
    assert!(
        history.contains("\tnone\t") && history.contains("\trollback"),
        "expected first-release unwind to record none in history.tsv:\n{history}"
    );
}

#[test]
fn deploy_json_redacts_secrets_in_stdout_and_stderr() {
    let tmp = TempDir::new("redaction");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let log_path = tmp.path().join("docker.log");
    let secret = "fixture-secret-token-7741";
    write_fake_docker(
        &bin_dir,
        &log_path,
        &format!(
            r#"
{MULTI_SERVICE_FAKE_DOCKER}
echo "leaked-out {secret}"
echo "leaked-err {secret}" >&2
"#
        ),
    );

    let server = HttpFixture::start(503, 1);
    let sha = "00112233445566778899aabbccddeeff00112233";
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
secrets:
  providers: [env]
  define: [DEPLOY_TOKEN]
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
      health:
        url: {url}?token={secret}
        expect_status: 200
        retries: 1
        interval: 0
"#,
            dir = target_dir.display(),
            url = server.url,
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--no-soak", "--sha", sha],
        &[("DEPLOY_TOKEN", secret)],
    );
    assert_eq!(out.status.code(), Some(1));

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stdout.contains(secret),
        "secret leaked to NDJSON stdout:\n{stdout}"
    );
    assert!(
        !stderr.contains(secret),
        "secret leaked to stderr:\n{stderr}"
    );
    let events = parse_ndjson(&out.stdout);
    assert_eq!(events.last().unwrap()["event"], "deploy.outcome");
}

#[test]
fn remote_checkout_happy_path_with_explicit_sha_exits_0_and_records_history() {
    let tmp = TempDir::new("happy-path");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let log_path = tmp.path().join("docker.log");
    write_fake_docker(&bin_dir, &log_path, MULTI_SERVICE_FAKE_DOCKER);

    let server = HttpFixture::start(200, 1);
    let sha = "aabbccddeeff00112233445566778899aabbccdd";
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
      health:
        url: {url}
        expect_status: 200
        retries: 1
        interval: 0
"#,
            dir = target_dir.display(),
            url = server.url,
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--no-soak", "--sha", sha],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let events = parse_ndjson(&out.stdout);
    let outcome = events.last().unwrap();
    assert_eq!(outcome["event"], "deploy.outcome");
    assert_eq!(outcome["ok"], true);
    assert_eq!(outcome["sha"], sha);
    assert_eq!(outcome["release"], "aabbccd");
    assert_eq!(outcome["rolled_back"], 0);
    assert_eq!(outcome["rollback_failed"], 0);
    assert_eq!(outcome["rollback_steps"], serde_json::json!([]));

    let history = std::fs::read_to_string(target_dir.join(".deliver/history.tsv")).unwrap();
    assert!(
        history.contains(sha),
        "expected explicit sha in history:\n{history}"
    );
}

#[test]
fn invalid_explicit_sha_exits_2() {
    let tmp = TempDir::new("bad-sha");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
"#,
            dir = target_dir.display(),
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--sha", "not-a-sha"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn remote_checkout_git_ref_detaches_and_restores_branch() {
    let tmp = TempDir::new("git-ref");
    let target_dir = tmp.path().join("checkout");
    std::fs::create_dir_all(&target_dir).unwrap();

    let git = |args: &[&str]| -> String {
        let out = Command::new("git")
            .current_dir(&target_dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(target_dir.join("version.txt"), "v1\n").unwrap();
    git(&["add", "version.txt"]);
    git(&["commit", "-m", "v1"]);
    let sha_v1 = git(&["rev-parse", "HEAD"]);
    std::fs::write(target_dir.join("version.txt"), "v2\n").unwrap();
    git(&["add", "version.txt"]);
    git(&["commit", "-m", "v2"]);

    let bin_dir = tmp.path().join("bin");
    let log_path = tmp.path().join("docker.log");
    let seen_ref_path = tmp.path().join("seen-head.txt");
    write_fake_docker(
        &bin_dir,
        &log_path,
        &format!(
            r#"
if [ "$1" = "compose" ] && printf '%s' "$*" | grep -q -- "--build"; then
  git rev-parse HEAD > '{}'
fi
{MULTI_SERVICE_FAKE_DOCKER}
"#,
            seen_ref_path.display()
        ),
    );

    let server = HttpFixture::start(200, 1);
    let cfg = tmp.path().join("deliver.yml");
    std::fs::write(
        &cfg,
        format!(
            r#"
version: 1
app: myapp
defaults: {{target: box}}
targets:
  box:
    method: local
    dir: {dir}
    sudo: false
services:
  app:
    deployer: docker-compose
    config:
      mode: remote_checkout
      project: myapp
      git_ref: "{sha_v1}"
      health:
        url: {url}
        expect_status: 200
        retries: 1
        interval: 0
"#,
            dir = target_dir.display(),
            url = server.url,
        ),
    )
    .unwrap();

    let out = run_deliver(
        &cfg,
        &bin_dir,
        &["deploy", "--yes", "--json", "--no-soak", "--sha", &sha_v1],
        &[],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&seen_ref_path).unwrap().trim(),
        sha_v1,
        "build must run at detached git_ref"
    );
    assert_eq!(
        git(&["symbolic-ref", "--short", "HEAD"]),
        "main",
        "original branch must be restored on exit"
    );
}
