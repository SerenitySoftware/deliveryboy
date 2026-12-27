#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn deliver() -> Command {
    Command::new(env!("CARGO_BIN_EXE_deliver"))
}

fn tmpdir(label: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "deliver-fsmonitor-{label}-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn real_git() -> PathBuf {
    let out = Command::new("which")
        .arg("git")
        .output()
        .expect("which git");
    assert!(out.status.success(), "git must be on PATH");
    PathBuf::from(String::from_utf8_lossy(&out.stdout).trim())
}

fn run_git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_sample_repo(dir: &Path) {
    run_git(dir, &["init", "-q"]);
    run_git(dir, &["config", "user.email", "test@example.com"]);
    run_git(dir, &["config", "user.name", "Test"]);
    std::fs::write(dir.join(".gitignore"), ".env.local\n").unwrap();
    std::fs::write(dir.join(".env.local"), "APP_SECRET=demo\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"version: 1
app: demo
defaults:
  target: prod
targets:
  prod:
    host: example.com
    user: deploy
    dir: /srv/demo
secrets:
  providers:
    - file: .env.local
versioning:
  from: commit
services:
  web:
    deployer: files
    config:
      src: dist
      dest: /srv/demo/web
"#,
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("dist")).unwrap();
    std::fs::write(dir.join("dist/index.html"), "<h1>ok</h1>\n").unwrap();
    run_git(
        dir,
        &["add", ".gitignore", ".deliver.yml", "dist/index.html"],
    );
    run_git(dir, &["commit", "-qm", "initial"]);
}

#[test]
fn deliver_validate_and_deploy_dry_run_pass_core_fsmonitor_false_to_every_git_call() {
    let dir = tmpdir("argv");
    let repo = dir.join("repo");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    init_sample_repo(&repo);

    let git_path = real_git();
    let log = dir.join("git-invocations.log");
    let shim = bin.join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            git_path.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());

    for args in [&["validate"][..], &["deploy", "--dry-run"][..]] {
        let out = deliver()
            .current_dir(&repo)
            .env("PATH", &path_env)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "deliver {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let invocations = std::fs::read_to_string(&log).expect("git shim should have logged calls");
    let lines: Vec<&str> = invocations.lines().filter(|l| !l.is_empty()).collect();
    assert!(
        !lines.is_empty(),
        "expected deliver validate / deploy --dry-run to invoke git"
    );
    for line in &lines {
        assert!(
            line.contains("-c core.fsmonitor=false"),
            "git invocation missing `-c core.fsmonitor=false`: {line}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deliver_validate_and_deploy_dry_run_do_not_trigger_repo_fsmonitor_hook() {
    let dir = tmpdir("hook");
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_sample_repo(&repo);

    let sentinel = dir.join("fsmonitor-invoked");
    let hook = dir.join("fsmonitor-hook.sh");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho invoked > '{}'\nexit 1\n",
            sentinel.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    run_git(&repo, &["config", "core.fsmonitor", hook.to_str().unwrap()]);

    for args in [&["validate"][..], &["deploy", "--dry-run"][..]] {
        let out = deliver().current_dir(&repo).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "deliver {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    assert!(
        !sentinel.exists(),
        "repo core.fsmonitor hook should not have been invoked"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deliver_tagged_release_worktree_deploy_does_not_trigger_fsmonitor_hook() {
    let dir = tmpdir("worktree");
    let repo = dir.join("repo");
    let live = dir.join("live");
    let pwd_log = dir.join("step-pwd.txt");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&live).unwrap();

    run_git(&repo, &["init", "-q"]);
    run_git(&repo, &["config", "user.email", "test@example.com"]);
    run_git(&repo, &["config", "user.name", "Test"]);
    std::fs::write(
        repo.join(".deliver.yml"),
        format!(
            r#"version: 1
app: fsmonitor-worktree-demo
defaults:
  target: local
targets:
  local:
    host: localhost
    method: local
    sudo: false
    dir: {}
versioning:
  from: tag
services:
  check:
    deployer: commands
    config:
      steps:
        - name: inspect worktree git status
          command: "pwd > '{}' && test -z \"$(git status --porcelain)\""
"#,
            live.display(),
            pwd_log.display()
        ),
    )
    .unwrap();
    run_git(&repo, &["add", ".deliver.yml"]);
    run_git(&repo, &["commit", "-qm", "initial"]);
    run_git(&repo, &["tag", "v1.0.0"]);

    let sentinel = dir.join("fsmonitor-invoked");
    let hook = dir.join("fsmonitor-hook.sh");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\necho invoked > '{}'\nexit 1\n",
            sentinel.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    run_git(&repo, &["config", "core.fsmonitor", hook.to_str().unwrap()]);

    let out = deliver()
        .current_dir(&repo)
        .args(["deploy", "--yes"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "deliver deploy --yes failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let step_pwd = std::fs::read_to_string(&pwd_log).expect("step should have recorded pwd");
    let step_pwd = Path::new(step_pwd.trim());
    assert_ne!(
        step_pwd,
        repo.canonicalize().unwrap().as_path(),
        "tagged release step should have run in an ephemeral scratch worktree, not the main checkout"
    );
    assert!(
        !sentinel.exists(),
        "repo core.fsmonitor hook should not have been invoked in the scratch worktree"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
