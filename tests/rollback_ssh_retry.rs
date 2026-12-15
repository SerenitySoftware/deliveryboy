//! End-to-end tests for retrying rollback steps and deploy lock release on SSH
//! connection errors, cleaning up partial uploads during rollback, printing
//! exact manual recovery commands when retries are exhausted, and `deliver unlock`.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn deliver_bin() -> &'static str {
    env!("CARGO_BIN_EXE_deliver")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "deliver-rollback-retry-{name}-{}-{n}",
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

fn write_executable(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup_fake_nginx_tools(bin_dir: &Path, nginx_dir: &Path) {
    std::fs::create_dir_all(nginx_dir.join("sites-available")).unwrap();
    std::fs::create_dir_all(nginx_dir.join("sites-enabled")).unwrap();
    write_executable(&bin_dir.join("nginx"), "#!/bin/sh\nexit 0\n");
    write_executable(&bin_dir.join("systemctl"), "#!/bin/sh\nexit 0\n");
    write_executable(
        &bin_dir.join("scp"),
        r#"#!/bin/sh
# Minimal local stand-in for scp: copies source into the target path after ':'.
set -e
src=""
dest=""
skip_next=0
for arg in "$@"; do
    if [ "$skip_next" = 1 ]; then
        skip_next=0
        continue
    fi
    case "$arg" in
        -o|-i|-P|-F|-J) skip_next=1 ;;
        -*) ;;
        *)
            if [ -z "$src" ]; then
                src="$arg"
            else
                dest="$arg"
            fi
            ;;
    esac
done
dest_path="${dest#*:}"
if [ -d "$src" ]; then
    mkdir -p "$dest_path"
    cp -R "$src" "$dest_path/"
else
    mkdir -p "$(dirname "$dest_path")"
    cp "$src" "$dest_path"
fi
"#,
    );
}

fn run_deliver(repo: &Path, bin_dir: &Path, nginx_dir: &Path, args: &[&str]) -> Output {
    let base_path = std::env::var("PATH").unwrap_or_default();
    let path_env = format!("{}:{base_path}", bin_dir.display());
    Command::new(deliver_bin())
        .current_dir(repo)
        .args(args)
        .env("PATH", path_env)
        .env("DELIVER_NGINX_DIR", nginx_dir)
        .env("DELIVER_NGINX_LOCK", nginx_dir.join("nginx.lock"))
        .env("DELIVER_ROLLBACK_RETRY_DELAYS_MS", "10,10,10,10")
        .output()
        .unwrap()
}

/// Write a repo with an nginx-vhost service and a second service whose step
/// triggers the failure. Returns `(repo_dir, target_dir, nginx_dir, bin_dir)`.
fn setup_fixture(tmp: &TempDir, second_service_yaml: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let repo = tmp.path().join("repo");
    let target_dir = tmp.path().join("target");
    let nginx_dir = tmp.path().join("nginx");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(repo.join("nginx")).unwrap();
    std::fs::create_dir_all(&target_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    setup_fake_nginx_tools(&bin_dir, &nginx_dir);

    // Pre-existing live vhost on the target so rollback has a `.previous` to restore.
    std::fs::write(
        nginx_dir.join("sites-available/demo.conf"),
        "server { listen 80; server_name demo.example.com; # OLD }\n",
    )
    .unwrap();
    // New vhost in the repo.
    std::fs::write(
        repo.join("nginx/demo.conf"),
        "server { listen 80; server_name demo.example.com; # NEW }\n",
    )
    .unwrap();

    let deliver_yml = format!(
        r#"version: 1
app: demo
versioning:
  from: commit
defaults:
  target: prod
targets:
  prod:
    method: ssh
    host: app.example.com
    dir: {dir}
    sudo: false
    ssh:
      user: deploy
services:
  vhost:
    deployer: nginx-vhost
    config:
      conf: nginx/demo.conf
      ssl: false
{second_service_yaml}
"#,
        dir = target_dir.display(),
    );
    std::fs::write(repo.join(".deliver.yml"), deliver_yml).unwrap();
    (repo, target_dir, nginx_dir, bin_dir)
}

#[test]
fn ssh_cut_during_step_and_restored_later_rolls_back_and_releases_lock_automatically() {
    let tmp = TempDir::new("recovers");
    let (repo, target_dir, nginx_dir, bin_dir) = setup_fixture(
        &tmp,
        r#"  app:
    deployer: commands
    needs: [vhost]
    config:
      steps:
        - ssh: echo TRIGGER_LINK_DROP
"#,
    );

    let state_file = tmp.path().join("ssh-drop-count");
    let fake_ssh = bin_dir.join("ssh");
    // Fake ssh:
    // - Runs commands normally until it sees `TRIGGER_LINK_DROP`.
    // - On `TRIGGER_LINK_DROP`, arms a link outage lasting 3 failed SSH calls
    //   (1 for the failing step + 2 during rollback), then recovers on the 3rd
    //   rollback attempt and stays up for lock release.
    write_executable(
        &fake_ssh,
        &format!(
            r#"#!/bin/sh
cmd=""
for arg in "$@"; do
    cmd="$arg"
done
STATE="{state}"
case "$cmd" in
    *TRIGGER_LINK_DROP*)
        echo "2" > "$STATE"
        echo "ssh: connect to host app.example.com port 22: Undefined error: 0" >&2
        exit 255
        ;;
esac
if [ -f "$STATE" ]; then
    rem=$(cat "$STATE")
    if [ "$rem" -gt 0 ]; then
        echo $((rem - 1)) > "$STATE"
        echo "ssh: connect to host app.example.com port 22: Undefined error: 0" >&2
        exit 255
    fi
fi
exec sh -c "$cmd"
"#,
            state = state_file.display()
        ),
    );

    let out = run_deliver(&repo, &bin_dir, &nginx_dir, &["deploy", "--yes"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        !out.status.success(),
        "deploy should fail when step drops SSH:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains("rollback connection failed") && stderr.contains("retrying in"),
        "expected rollback retry log on stderr:\n{stderr}"
    );
    let live_vhost = std::fs::read_to_string(nginx_dir.join("sites-available/demo.conf")).unwrap();
    assert!(
        live_vhost.contains("# OLD"),
        "previous vhost should be restored automatically after SSH recovers, got:\n{live_vhost}"
    );
    let lock_dir = PathBuf::from(format!("{}.deliver-lock", target_dir.display()));
    assert!(
        !lock_dir.exists(),
        "deploy lock should be released automatically after SSH recovers"
    );
}

#[test]
fn ssh_down_through_all_retries_prints_exact_manual_commands_for_vhost_partial_upload_and_lock() {
    let tmp = TempDir::new("exhausted");
    let (repo, _target_dir, nginx_dir, bin_dir) = setup_fixture(
        &tmp,
        r#"  web:
    deployer: files
    needs: [vhost]
    config:
      src: dist
      unpack: true
"#,
    );
    std::fs::create_dir_all(repo.join("dist")).unwrap();
    std::fs::write(repo.join("dist/index.html"), "<h1>hi</h1>").unwrap();

    let outage_flag = tmp.path().join("ssh-down");
    let rollback_attempts = tmp.path().join("rollback-attempts");
    let lock_attempts = tmp.path().join("lock-attempts");

    // Override scp so shipping the files tarball simulates a dropped upload
    // that leaves a partial tarball behind and triggers a lasting SSH outage.
    write_executable(
        &bin_dir.join("scp"),
        &format!(
            r#"#!/bin/sh
set -e
src=""
dest=""
skip_next=0
for arg in "$@"; do
    if [ "$skip_next" = 1 ]; then
        skip_next=0
        continue
    fi
    case "$arg" in
        -o|-i|-P|-F|-J) skip_next=1 ;;
        -*) ;;
        *)
            if [ -z "$src" ]; then
                src="$arg"
            else
                dest="$arg"
            fi
            ;;
    esac
done
dest_path="${{dest#*:}}"
case "$src" in
    *.tar.gz)
        mkdir -p "$dest_path"
        printf 'partial-bytes' > "$dest_path/$(basename "$src")"
        touch "{outage}"
        echo "Connection reset by peer" >&2
        exit 255
        ;;
esac
if [ -d "$src" ]; then
    mkdir -p "$dest_path"
    cp -R "$src" "$dest_path/"
else
    mkdir -p "$(dirname "$dest_path")"
    cp "$src" "$dest_path"
fi
"#,
            outage = outage_flag.display()
        ),
    );

    write_executable(
        &bin_dir.join("ssh"),
        &format!(
            r#"#!/bin/sh
cmd=""
for arg in "$@"; do
    cmd="$arg"
done
if [ -f "{outage}" ]; then
    case "$cmd" in
        *".deliver-lock"*)
            n=0; [ -f "{lock_attempts}" ] && n=$(cat "{lock_attempts}")
            echo $((n + 1)) > "{lock_attempts}"
            ;;
        *)
            n=0; [ -f "{rb_attempts}" ] && n=$(cat "{rb_attempts}")
            echo $((n + 1)) > "{rb_attempts}"
            ;;
    esac
    echo "ssh: connect to host app.example.com port 22: Undefined error: 0" >&2
    exit 255
fi
exec sh -c "$cmd"
"#,
            outage = outage_flag.display(),
            lock_attempts = lock_attempts.display(),
            rb_attempts = rollback_attempts.display(),
        ),
    );

    let out = run_deliver(&repo, &bin_dir, &nginx_dir, &["deploy", "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success());
    // 2 rollback steps (partial upload cleanup + vhost undo) * 5 tries each = 10 attempts.
    assert_eq!(
        std::fs::read_to_string(&rollback_attempts).unwrap().trim(),
        "10",
        "expected 5 tries for each of the 2 rollback steps:\n{stderr}"
    );
    // Lock release retried 5 times.
    assert_eq!(
        std::fs::read_to_string(&lock_attempts).unwrap().trim(),
        "5",
        "expected 5 tries for lock release:\n{stderr}"
    );
    assert!(
        !stderr.contains("resolve by hand"),
        "should print exact manual commands instead of vague 'resolve by hand':\n{stderr}"
    );
    // Exact manual command for partial upload removal.
    assert!(
        stderr.contains("ssh deploy@app.example.com 'rm -f ")
            && stderr.contains("demo-dist.tar.gz"),
        "expected exact manual rm command for partial upload:\n{stderr}"
    );
    // Exact manual command for restoring demo.conf.
    assert!(
        stderr.contains("demo.conf.previous")
            && stderr.contains("sites-available/demo.conf")
            && stderr.contains("nginx -t"),
        "expected exact manual vhost restore command:\n{stderr}"
    );
    // Exact manual command for removing the lock dir + deliver unlock mention.
    assert!(
        stderr.contains(".deliver-lock/owner")
            && stderr.contains("rmdir ")
            && stderr.contains("deliver unlock"),
        "expected exact manual lock removal command and deliver unlock hint:\n{stderr}"
    );
}

#[test]
fn rollback_command_error_does_not_retry() {
    let tmp = TempDir::new("cmd-error");
    let (repo, _target_dir, nginx_dir, bin_dir) = setup_fixture(
        &tmp,
        r#"  app:
    deployer: commands
    needs: [vhost]
    config:
      steps:
        - ssh: echo TRIGGER_STEP_FAIL && exit 1
"#,
    );

    let failed_flag = tmp.path().join("step-failed");
    let rollback_attempts = tmp.path().join("rollback-attempts");

    write_executable(
        &bin_dir.join("ssh"),
        &format!(
            r#"#!/bin/sh
cmd=""
for arg in "$@"; do
    cmd="$arg"
done
case "$cmd" in
    *TRIGGER_STEP_FAIL*)
        touch "{flag}"
        exit 1
        ;;
esac
if [ -f "{flag}" ]; then
    case "$cmd" in
        *"restored previous vhost"*)
            n=0; [ -f "{attempts}" ] && n=$(cat "{attempts}")
            echo $((n + 1)) > "{attempts}"
            echo "nginx: configuration file test failed" >&2
            exit 1
            ;;
    esac
fi
exec sh -c "$cmd"
"#,
            flag = failed_flag.display(),
            attempts = rollback_attempts.display(),
        ),
    );

    let out = run_deliver(&repo, &bin_dir, &nginx_dir, &["deploy", "--yes"]);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(!out.status.success());
    assert_eq!(
        std::fs::read_to_string(&rollback_attempts).unwrap().trim(),
        "1",
        "command error (exit 1) during rollback must not retry:\n{stderr}"
    );
    assert!(
        !stderr.contains("retrying in"),
        "must not log retry for command error:\n{stderr}"
    );
    assert!(
        stderr.contains("run by hand:") && stderr.contains("demo.conf.previous"),
        "should still print exact manual vhost restore command:\n{stderr}"
    );
}

#[test]
fn deliver_unlock_cli_removes_stale_own_lock_and_refuses_foreign_lock() {
    let tmp = TempDir::new("unlock-cli");
    let repo = tmp.path().join("repo");
    let target_dir = tmp.path().join("target");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&target_dir).unwrap();

    let deliver_yml = format!(
        r#"version: 1
app: demo
defaults:
  target: local
targets:
  local:
    method: local
    host: localhost
    dir: {dir}
    sudo: false
services:
  app:
    deployer: commands
    config:
      steps:
        - command: "true"
"#,
        dir = target_dir.display()
    );
    std::fs::write(repo.join(".deliver.yml"), deliver_yml).unwrap();

    let lock_dir = PathBuf::from(format!("{}.deliver-lock", target_dir.display()));
    std::fs::create_dir_all(&lock_dir).unwrap();

    // 1. Foreign machine lock -> refused (exit 1), lock preserved.
    std::fs::write(
        lock_dir.join("owner"),
        "owner=alice@other-machine.example\npid=999999\ndeploy=20261215-abc1234\n",
    )
    .unwrap();
    let foreign = Command::new(deliver_bin())
        .current_dir(&repo)
        .arg("unlock")
        .output()
        .unwrap();
    assert_eq!(foreign.status.code(), Some(1));
    assert!(lock_dir.exists(), "foreign lock must stay in place");

    // 2. Own machine lock with a non-running pid -> removed (exit 0).
    let host =
        String::from_utf8_lossy(&Command::new("hostname").output().expect("hostname").stdout)
            .trim()
            .to_string();
    std::fs::write(
        lock_dir.join("owner"),
        format!("owner=tester@{host}\npid=999999\ndeploy=20261215-abc1234\n"),
    )
    .unwrap();
    let unlocked = Command::new(deliver_bin())
        .current_dir(&repo)
        .arg("unlock")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&unlocked.stdout);
    let stderr = String::from_utf8_lossy(&unlocked.stderr);
    assert!(
        unlocked.status.success(),
        "expected unlock to succeed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(!lock_dir.exists(), "stale own lock must be removed");

    // 3. Running `deliver unlock` again when no lock exists -> succeeds cleanly.
    let again = Command::new(deliver_bin())
        .current_dir(&repo)
        .arg("unlock")
        .output()
        .unwrap();
    assert!(again.status.success());
}
