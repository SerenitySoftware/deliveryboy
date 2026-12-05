#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "deliver-exec-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        fs::create_dir_all(dir.join("live/.deliver")).unwrap();
        fs::create_dir_all(dir.join("live/releases/old")).unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        symlink(dir.join("live/releases/old"), dir.join("live/current")).unwrap();
        fs::write(dir.join("live/releases/old/marker"), "LIVE-OLD").unwrap();
        fs::write(
            dir.join("live/.deliver/history.tsv"),
            "1\told\tv1.2.3\tabcdef0123456789\t2026-01-01T00:00:00Z\n",
        )
        .unwrap();
        Self(dir)
    }
    fn config(&self, deployer: &str, extra: &str) {
        fs::write(self.0.join("fixture.yml"), format!("version: 1\napp: fixture\ndefaults: {{target: local}}\ntargets:\n  local:\n    method: local\n    host: localhost\n    dir: {}\nservices:\n  web:\n    deployer: {deployer}\n    config:\n{extra}\n", self.0.join("live").display())).unwrap();
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_deliver"))
            .current_dir(&self.0)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.0.join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("USER", "fixture-operator")
            .args(["--config", "fixture.yml"])
            .args(args)
            .output()
            .unwrap()
    }
    fn docker(&self, text: &str) {
        let path = self.0.join("bin/docker");
        fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn files_exec_uses_live_release_env_and_quotes_arguments_and_records_actor() {
    let f = Fixture::new();
    f.config(
        "files",
        "      src: bundle.tgz\n      unpack: true\n      env: {RELEASE: '{release}'}",
    );
    let out = f.run(&[
        "exec",
        "web",
        "--",
        "sh",
        "-c",
        "cat marker; printf '\\n%s\\n%s\\n' \"$RELEASE\" \"$1\"",
        "sh",
        "a' ; $(touch BAD)",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("LIVE-OLD") && text.contains("v1.2.3") && text.contains("a' ; $(touch BAD)"),
        "{text}"
    );
    assert!(!f.0.join("live/releases/old/BAD").exists());
    let history = fs::read_to_string(f.0.join("live/.deliver/exec-history.tsv")).unwrap();
    assert!(history.contains("fixture-operator") && history.contains("exit:0"));
    assert_eq!(
        fs::read_to_string(f.0.join("live/.deliver/history.tsv"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        f.run(&["exec", "web", "--", "false"]).status.code(),
        Some(1)
    );
    fs::remove_file(f.0.join("live/current")).unwrap();
    assert_eq!(
        f.run(&["exec", "web", "--", "touch", "BAD"]).status.code(),
        Some(2)
    );
}

#[test]
fn compose_uses_deployed_project_and_requires_an_unambiguous_container() {
    let f = Fixture::new();
    f.config(
        "docker-compose",
        "      mode: remote_checkout\n      files: [compose.yml]\n      project: deployed-project",
    );
    f.docker("case \" $* \" in *' ps '*) printf 'api\\ndb\\n';; *' exec '*) printf '%s\\n' \"$PWD\" \"$@\";; *) exit 99;; esac");
    let out = f.run(&["exec", "web", "--", "echo", "ok"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--container"));
    let out = f.run(&["exec", "--container", "api", "web", "--", "echo", "a b"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    for expected in [
        "deployed-project",
        "compose.yml",
        "-T",
        "--interactive=false",
        "api",
        "a b",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(
        f.run(&["exec", "--container", "missing", "web", "--", "true"])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn rejects_missing_command_unknown_services_fleet_and_partial_interactive_flags() {
    let f = Fixture::new();
    f.config("files", "      src: bundle.tgz\n      unpack: true");
    for args in [
        vec!["exec", "web"],
        vec!["exec", "missing", "--", "true"],
        vec!["fleet", "exec", "web", "--", "true"],
        vec!["exec", "-i", "web", "--", "sh"],
        vec!["exec", "-it", "web", "--", "sh"],
    ] {
        assert_eq!(f.run(&args).status.code(), Some(2));
    }
    let path = f.0.join("fixture.yml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("host: localhost", "hosts: [a.example.com, b.example.com]")
            .replace("method: local", "method: ssh"),
    )
    .unwrap();
    let out = f.run(&["exec", "web", "--", "true"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("exactly one host"));
}

#[test]
fn both_streams_and_history_scrub_secrets_before_json_escaping() {
    let f = Fixture::new();
    f.config("files", "      src: bundle.tgz\n      unpack: true");
    let path = f.0.join("fixture.yml");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace(
            "services:",
            "secrets:\n  providers: [env]\n  define: [EXEC_TEST_SECRET]\nservices:",
        ),
    )
    .unwrap();
    let secret = "synthetic-'quoted-exec-token";
    let out = Command::new(env!("CARGO_BIN_EXE_deliver"))
        .current_dir(&f.0)
        .env("EXEC_TEST_SECRET", secret)
        .env("USER", "fixture-operator")
        .args([
            "--config",
            "fixture.yml",
            "exec",
            "web",
            "--",
            "sh",
            "-c",
            "printf '%s' \"$1\"; printf '%s' \"$1\" >&2",
            "sh",
            secret,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for bytes in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(secret));
        assert!(text.contains("[redacted:EXEC_TEST_SECRET]"), "{text}");
    }
    let history = fs::read_to_string(f.0.join("live/.deliver/exec-history.tsv")).unwrap();
    assert!(!history.contains(secret));
    assert!(history.contains("[redacted:EXEC_TEST_SECRET]"));
}

#[test]
fn hugo_and_target_override_use_the_selected_live_directory() {
    let f = Fixture::new();
    f.config("hugo", "      source: .\n      remote_subdir: current");
    let path = f.0.join("fixture.yml");
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("target: local", "target: unused")
        .replace(
            "targets:\n",
            "targets:\n  unused: {method: local, dir: /does-not-exist-deliver}\n",
        );
    fs::write(path, text).unwrap();
    let out = f.run(&["exec", "--target", "local", "web", "--", "cat", "marker"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("LIVE-OLD"));
}

#[test]
fn ssh_transport_honors_config_without_connecting_to_a_host() {
    let f = Fixture::new();
    f.config(
        "docker-compose",
        "      mode: remote_checkout\n      project: fixture",
    );
    let path = f.0.join("fixture.yml");
    fs::write(&path, fs::read_to_string(&path).unwrap().replace("method: local", "method: ssh\n    sudo: false\n    ssh: {user: fixture-user, port: 2222, key: /fixture/key, agent: false, known_hosts: /fixture/hosts}" )).unwrap();
    let ssh = f.0.join("bin/ssh");
    fs::write(&ssh, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 0\n").unwrap();
    fs::set_permissions(ssh, fs::Permissions::from_mode(0o755)).unwrap();
    let out = f.run(&["exec", "web", "--", "true"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for expected in [
        "BatchMode=yes",
        "2222",
        "/fixture/key",
        "IdentitiesOnly=yes",
        "UserKnownHostsFile=/fixture/hosts",
        "StrictHostKeyChecking=yes",
        "fixture-user@localhost",
    ] {
        assert!(text.contains(expected), "{text}");
    }
}
