//! Compile-path tests: config loading, ordering, and deployer output.
//! No execution, so these run anywhere.

use std::process::Command;

fn deliver() -> Command {
    Command::new(env!("CARGO_BIN_EXE_deliver"))
}

#[cfg(unix)]
#[test]
fn compose_status_reports_containers_restarts_drift_empty_and_unreachable_daemon() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmpdir("compose-status-readback");
    let bin = dir.join("bin");
    let remote_root = dir.join("remote/demo");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(remote_root.join(".deliver")).unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  api:\n    image: demo:latest\n  worker:\n    image: demo:latest\n  db:\n    image: postgres:16-alpine\n",
    )
    .unwrap();
    std::fs::write(
        remote_root.join(".deliver/history.tsv"),
        "1\t20261001T120000Z-aaaaaaa\tv1.1.0\taaaaaaa1234\t2026-10-01T12:00:00Z\n\
         2\t20261015T120000Z-bbbbbbb\tv1.2.0\tbbbbbbb1234\t2026-10-15T12:00:00Z\n",
    )
    .unwrap();

    let calls = dir.join("connections");
    let docker_args = dir.join("docker-args");
    let ps_file = dir.join("ps-output");
    let ids_file = dir.join("ids-output");
    let inspect_file = dir.join("inspect-output");
    let daemon_down = dir.join("daemon-down");

    let ssh = format!(
        "#!/bin/sh\necho connection >> {}\nfor arg do script=$arg; done\nprintf %s \"$script\" | sh\n",
        calls.display()
    );
    let docker = format!(
        "#!/bin/sh\necho \"$PWD :: $*\" >> {}\nif [ -f {} ]; then echo 'Cannot connect to the Docker daemon' >&2; exit 1; fi\ncase \"$*\" in\n  *\" -q\"*) cat {} ;;\n  inspect*) cat {} ;;\n  *) cat {} ;;\nesac\n",
        docker_args.display(),
        daemon_down.display(),
        ids_file.display(),
        inspect_file.display(),
        ps_file.display()
    );
    for (name, content) in [("ssh", ssh), ("docker", docker)] {
        let path = bin.join(name);
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let config = format!(
        "version: 1\napp: demo\ndefaults: {{target: box}}\ntargets:\n  box: {{host: example.com, user: deploy, sudo: false, dir: {}}}\nservices:\n  stack:\n    deployer: docker-compose\n    config:\n      project: demo\n      files: [docker-compose.yml]\n",
        remote_root.display()
    );
    std::fs::write(dir.join(".deliver.yml"), config).unwrap();

    let run = |args: &[&str]| {
        deliver()
            .current_dir(&dir)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .args(args)
            .output()
            .unwrap()
    };

    // 1. All 3 containers running, matching recorded release, over a single SSH connection.
    std::fs::write(
        &ps_file,
        "{\"Service\":\"api\",\"Name\":\"demo-api-1\",\"Image\":\"demo:20261015T120000Z-bbbbbbb\",\"State\":\"running\",\"Status\":\"Up 2 hours (healthy)\",\"Health\":\"healthy\"}\n\
         {\"Service\":\"worker\",\"Name\":\"demo-worker-1\",\"Image\":\"demo:20261015T120000Z-bbbbbbb\",\"State\":\"running\",\"Status\":\"Up 2 hours\"}\n\
         {\"Service\":\"cache\",\"Name\":\"demo-cache-1\",\"Image\":\"redis:v7.4\",\"State\":\"running\",\"Status\":\"Up 2 hours\"}\n",
    )
    .unwrap();
    std::fs::write(&ids_file, "aaa\nbbb\nccc\n").unwrap();
    std::fs::write(
        &inspect_file,
        "/demo-api-1 0\n/demo-worker-1 0\n/demo-cache-1 0\n",
    )
    .unwrap();
    let out = run(&["status"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("services      3/3 running (api healthy, worker up 2h, cache up 2h)"),
        "{text}"
    );
    assert!(!text.contains("drift"), "{text}");
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    let logged = std::fs::read_to_string(&docker_args).unwrap();
    assert!(
        logged.contains("compose -f docker-compose.yml -p demo ps --all --format json"),
        "{logged}"
    );

    // 2. Crash-looping worker (restart count from docker inspect) + exited container + drifted api image tag (human + --json).
    std::fs::write(
        &ps_file,
        "{\"Service\":\"api\",\"Name\":\"demo-api-1\",\"Image\":\"demo:20261001T120000Z-aaaaaaa\",\"State\":\"running\",\"Status\":\"Up 3 days (healthy)\",\"Health\":\"healthy\"}\n\
         {\"Service\":\"worker\",\"Name\":\"demo-worker-1\",\"Image\":\"demo:20261015T120000Z-bbbbbbb\",\"State\":\"restarting\",\"Status\":\"Restarting (1) 4 seconds ago\"}\n\
         {\"Service\":\"jobs\",\"Name\":\"demo-jobs-1\",\"Image\":\"demo:20261015T120000Z-bbbbbbb\",\"State\":\"exited\",\"Status\":\"Exited (1) 2 minutes ago\",\"ExitCode\":1}\n\
         {\"Service\":\"cache\",\"Name\":\"demo-cache-1\",\"Image\":\"redis:v7.4\",\"State\":\"running\",\"Status\":\"Up 2 hours\"}\n",
    )
    .unwrap();
    std::fs::write(&ids_file, "aaa\nbbb\nccc\nddd\n").unwrap();
    std::fs::write(
        &inspect_file,
        "/demo-api-1 0\n/demo-worker-1 4\n/demo-jobs-1 0\n/demo-cache-1 0\n",
    )
    .unwrap();
    let out = run(&["status"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("services      2/4 running (api healthy, worker restarting ×4, jobs exited (1), cache up 2h)"),
        "{text}"
    );
    assert!(
        text.contains(
            "drift         api runs demo:20261001T120000Z-aaaaaaa but the record says demo:20261015T120000Z-bbbbbbb"
        ),
        "{text}"
    );
    assert!(!text.contains("cache runs"), "{text}");

    let json_out = run(&["status", "--json"]);
    assert!(json_out.status.success());
    let rows: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(rows[0]["docker_reachable"], true);
    let containers = rows[0]["containers"].as_array().unwrap();
    assert_eq!(containers.len(), 4);
    assert_eq!(containers[0]["service"], "api");
    assert!(containers[0]["image_drift"]
        .as_str()
        .unwrap()
        .contains("20261001T120000Z-aaaaaaa"));
    assert_eq!(containers[1]["service"], "worker");
    assert_eq!(containers[1]["restart_count"], 4);
    assert_eq!(containers[2]["service"], "jobs");
    assert_eq!(containers[2]["exit_code"], 1);

    // 3. Nothing running (empty `ps --all --format json` output).
    std::fs::write(&ps_file, "").unwrap();
    std::fs::write(&ids_file, "").unwrap();
    std::fs::write(&inspect_file, "").unwrap();
    let out = run(&["status"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("services      nothing running"), "{text}");
    let json_out = run(&["status", "--json"]);
    let rows: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(rows[0]["docker_reachable"], true);
    assert!(rows[0]["containers"].as_array().unwrap().is_empty());

    // 4. Unreachable Docker daemon — its own line, never "nothing running".
    std::fs::write(&daemon_down, "").unwrap();
    let out = run(&["status"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("docker        daemon unreachable"), "{text}");
    assert!(!text.contains("nothing running"), "{text}");
    let json_out = run(&["status", "--json"]);
    let rows: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(rows[0]["docker_reachable"], false);
    assert!(rows[0].get("containers").is_none());
}

#[cfg(unix)]
#[test]
fn ingress_status_history_and_fleet_read_all_vhosts_in_one_connection() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tmpdir("ingress-readback");
    let bin = dir.join("bin");
    let etc = dir.join("nginx-state");
    for path in [
        &bin,
        &etc.join("sites-available"),
        &etc.join("sites-enabled"),
        &dir.join("nginx"),
        &dir.join("certs/live/example.com"),
    ] {
        std::fs::create_dir_all(path).unwrap();
    }
    let cert = dir.join("certs/live/example.com/fullchain.pem");
    let generated = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "9",
            "-subj",
            "/CN=example.com",
            "-keyout",
        ])
        .arg(dir.join("key.pem"))
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let before = std::fs::read(&cert).unwrap();
    std::fs::write(dir.join("nginx/plain.conf"), "server {}\n").unwrap();
    let calls = dir.join("connections");
    let ssh = format!("#!/bin/sh\n[ ! -f offline ] || exit 1\necho connection >> {}\nfor arg do script=$arg; done\nprintf %s \"$script\" | sed 's#/etc/letsencrypt#{}#g' | sh\n", calls.display(), dir.join("certs").display());
    let nginx = format!("#!/bin/sh\n[ ! -f {} ]\n", dir.join("fail-nginx").display());
    for (name, content) in [("ssh", ssh), ("nginx", nginx)] {
        let path = bin.join(name);
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(dir.join("nginx/site.conf"), "server {\n server_name __DOMAIN__;\n ssl_certificate /etc/letsencrypt/live/__DOMAIN__/fullchain.pem;\n}\n").unwrap();
    std::fs::write(dir.join("nginx/api.conf"), "server {\n server_name api.__DOMAIN__;\n ssl_certificate /etc/letsencrypt/live/api.__DOMAIN__/fullchain.pem;\n}\n").unwrap();
    let config = format!("version: 1\napp: example\ndefaults: {{target: box}}\ntargets:\n  box: {{host: example.com, user: example, sudo: false, dir: {}}}\nservices:\n  ingress:\n    deployer: nginx-vhost\n    config:\n      provider: none\n      vhosts: [{{conf: nginx/site.conf}}, {{conf: nginx/api.conf}}]\n      render: {{__DOMAIN__: example.com}}\n  plain:\n    deployer: nginx-vhost\n    config: {{conf: nginx/plain.conf, ssl: false}}\n", dir.display());
    std::fs::write(dir.join(".deliver.yml"), config).unwrap();
    std::fs::write(etc.join("sites-available/site.conf"), "installed site").unwrap();
    symlink(
        "../sites-available/site.conf",
        etc.join("sites-enabled/site.conf"),
    )
    .unwrap();
    // A wrong link must not count as enabled, even if its target exists.
    symlink(
        "../sites-available/site.conf",
        etc.join("sites-enabled/api.conf"),
    )
    .unwrap();
    let run = |args: &[&str]| {
        deliver()
            .current_dir(&dir)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("DELIVER_NGINX_DIR", &etc)
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["status", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    let ingress = &rows[0]["ingress"];
    assert!(rows[1]["ingress"][0]["certificates"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(ingress.as_array().unwrap().len(), 2);
    assert_eq!(ingress[0]["installed"], true);
    assert_eq!(ingress[0]["enabled"], true);
    assert_eq!(ingress[0]["nginx_test"], true);
    assert_eq!(ingress[1]["installed"], false);
    assert_eq!(ingress[1]["enabled"], false);
    assert_eq!(ingress[0]["certificates"][0]["name"], "example.com");
    let days = ingress[0]["certificates"][0]["health"]["days_remaining"]
        .as_u64()
        .unwrap();
    assert!((8..=9).contains(&days));
    assert_eq!(ingress[1]["certificates"][0]["health"]["kind"], "missing");
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    std::fs::write(dir.join("fail-nginx"), "").unwrap();
    let status = run(&["status"]);
    let text = fleet_text(&status);
    assert!(
        text.contains("nginx -t      fails") && text.contains("day(s) remaining"),
        "{text}"
    );
    assert!(
        !text.contains("Nothing to read back") && !text.contains("nothing deployed yet"),
        "{text}"
    );
    let history = fleet_text(&run(&["history"]));
    assert!(
        history.contains("do not record release history"),
        "{history}"
    );
    std::fs::write(dir.join("deliver.fleet.yml"), "version: 1\nrepos: [.]\n").unwrap();
    let fleet = fleet_text(&run(&["fleet", "status"]));
    let summary = fleet.split("Fleet summary").nth(1).unwrap();
    assert!(
        summary.contains("day(s) remaining (minimum)") && summary.contains("missing/unreadable"),
        "{fleet}"
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 4);
    std::fs::write(dir.join("offline"), "").unwrap();
    let offline = run(&["status", "--json"]);
    assert_eq!(offline.status.code(), Some(1));
    let unread: serde_json::Value = serde_json::from_slice(&offline.stdout).unwrap();
    assert_eq!(unread[0]["reachable"], false);
    assert_eq!(
        unread[0]["ingress"][0]["installed"],
        serde_json::Value::Null
    );
    assert_eq!(
        unread[0]["ingress"][0]["certificates"][0]["health"]["kind"],
        "unreadable"
    );
    assert_eq!(std::fs::read(&cert).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(etc.join("sites-available/site.conf")).unwrap(),
        "installed site"
    );
    assert_eq!(
        std::fs::read_link(etc.join("sites-enabled/site.conf"))
            .unwrap()
            .to_str(),
        Some("../sites-available/site.conf")
    );
}

const SAMPLE: &str = r#"
version: 1
app: sample
defaults: {target: production}
targets:
  production: {host: sample.md, user: root, dir: /var/universal/sample}
services:
  web:
    deployer: hugo
    before: [{command: "python3 scripts/release-notes.py --check-all"}]
    config: {source: apps/web, minify: true, remote_subdir: web, owner: www-data:www-data}
    verify: [{http: {url: "https://sample.md/", expect_status: 200}}]
  nginx:
    deployer: nginx-vhost
    needs: [web]
    config: {strategy: script, conf: nginx/sample.conf, script: "nginx/bootstrap-tls.sh activate"}
"#;

fn write_config(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
    let path = dir.join("cfg.yml");
    std::fs::write(&path, body).unwrap();
    path
}

fn tmpdir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("deliver-test-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn validate_accepts_sample_config() {
    let dir = tmpdir("validate");
    let cfg = write_config(&dir, SAMPLE);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sample"), "{stdout}");
    assert!(stdout.contains("2 service(s)"), "{stdout}");
}

#[test]
fn validate_accepts_terraform_fixture() {
    let dir = tmpdir("validate-terraform");
    std::fs::create_dir_all(dir.join("infra/terraform")).unwrap();
    std::fs::write(dir.join("infra/terraform/prod.tfvars"), "name = \"demo\"\n").unwrap();
    let cfg = write_config(
        &dir,
        r#"
version: 1
app: demo
defaults: {target: local}
targets:
  local: {method: local, dir: .}
services:
  infra:
    deployer: terraform
    config:
      dir: infra/terraform
      binary: tofu
      workspace: staging
      var_files: [infra/terraform/prod.tfvars]
      vars:
        app_version: "{version}"
"#,
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("demo"), "{stdout}");
    assert!(stdout.contains("1 service(s)"), "{stdout}");
}

#[test]
fn plan_compiles_the_real_sample_recipe() {
    let dir = tmpdir("plan");
    let cfg = write_config(&dir, SAMPLE);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("plan")
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);

    for expected in [
        "release-notes.py --check-all",
        "hugo --minify",
        "sample-web.tar.gz -C apps/web/public .",
        "install -d -m 755 -o www-data -g www-data",
        "chown -R www-data:www-data",
        "bootstrap-tls.sh activate",
        "verify http https://sample.md/",
    ] {
        assert!(
            text.contains(expected),
            "plan missing {expected:?}:\n{text}"
        );
    }
    // `needs` ordering: web before nginx.
    assert!(
        text.find("▸ web").unwrap() < text.find("▸ nginx").unwrap(),
        "{text}"
    );
}

#[test]
fn plan_json_is_machine_readable() {
    let dir = tmpdir("json");
    let cfg = write_config(&dir, SAMPLE);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .args(["plan", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(parsed.as_array().unwrap().len(), 2);
    assert_eq!(parsed[0]["service"], "web");
}

#[test]
fn plan_version_expands_release_placeholders_without_running() {
    let dir = tmpdir("plan-version");
    let cfg = write_config(
        &dir,
        r#"
version: 1
app: self-release
defaults: {target: local}
targets:
  local: {method: local, dir: .}
services:
  publish:
    deployer: commands
    config:
      steps:
        - command: echo release-{release}-version-{version}
"#,
    );
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .args(["plan", "--version", "1.2.3"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("planned release: v1.2.3"), "{text}");
    assert!(text.contains("echo release-v1.2.3-version-1.2.3"), "{text}");
}

#[test]
fn unsupported_version_is_a_config_error() {
    let dir = tmpdir("version");
    let cfg = write_config(&dir, &SAMPLE.replace("version: 1", "version: 9"));
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported config version"));
}

#[test]
fn notification_channel_and_events_are_validated() {
    let dir = tmpdir("notification-validation");
    let bad_channel =
        format!("{SAMPLE}\nnotifications:\n  - channel: email\n    webhook_secret: NOTICE_URL\n");
    let cfg = write_config(&dir, &bad_channel);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("notification channel 'email'"));

    let bad_event = format!(
        "{SAMPLE}\nnotifications:\n  - channel: slack\n    webhook_secret: NOTICE_URL\n    events: [maybe]\n"
    );
    let cfg = write_config(&dir, &bad_event);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("notification event 'maybe'"));
}

#[test]
fn unknown_deployer_is_reported() {
    let dir = tmpdir("deployer");
    let cfg = write_config(&dir, &SAMPLE.replace("deployer: hugo", "deployer: nope"));
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("plan")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown deployer"));
}

#[test]
fn dependency_cycle_is_detected() {
    let dir = tmpdir("cycle");
    let body = r#"
version: 1
app: x
defaults: {target: t}
targets: {t: {host: h, dir: /d}}
services:
  a: {deployer: hugo, needs: [b], config: {}}
  b: {deployer: hugo, needs: [a], config: {}}
"#;
    let cfg = write_config(&dir, body);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .arg("plan")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("dependency cycle"));
}

#[test]
fn service_filter_limits_the_plan() {
    let dir = tmpdir("filter");
    let cfg = write_config(&dir, SAMPLE);
    let out = deliver()
        .arg("--config")
        .arg(&cfg)
        .args(["plan", "--service", "nginx"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("▸ nginx"));
    assert!(!text.contains("▸ web"), "{text}");
}

// Two sources make --follow list the compiled sources before any remote read.
fn nginx_log_choices(name: &str, conf: &str, override_logs: &str) -> String {
    let dir = nginx_repo(
        name,
        conf,
        "      conf: nginx/site.conf\n      ssl: false\n",
    );
    let path = dir.join(".deliver.yml");
    // Keep the fixture local even if discovery regresses to a single source.
    let mut config = std::fs::read_to_string(&path).unwrap().replace(
        "host: example.md, user: root, dir: /var/universal/example",
        &format!(
            "host: localhost, method: local, sudo: false, dir: {}",
            dir.display()
        ),
    );
    config.push_str(override_logs);
    config.push_str("  other:\n    deployer: commands\n    config: {steps: [{command: \"true\"}]}\n    logs: {command: \"true\"}\n");
    std::fs::write(path, config).unwrap();
    let out = run_in(&dir, &["logs", "--follow"]);
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("More than one service"), "{text}");
    text
}

#[test]
fn nginx_logs_use_the_installed_confs_file_paths() {
    let text = nginx_log_choices("nginx-log-paths", "server {\n access_log /var/log/nginx/x.access.log combined;\n error_log /var/log/nginx/x.error.log warn;\n}\n", "");
    assert!(
        text.contains("nginx — /var/log/nginx/x.access.log, /var/log/nginx/x.error.log [deployer]"),
        "{text}"
    );
}

#[test]
fn nginx_logs_use_and_label_defaults_when_the_conf_names_neither() {
    let text = nginx_log_choices("nginx-log-defaults", "server {}\n", "");
    assert!(
        text.contains(
            "nginx — /var/log/nginx/access.log, /var/log/nginx/error.log [deployer, nginx default]"
        ),
        "{text}"
    );
}

#[test]
fn nginx_logs_access_off_leaves_only_the_error_log() {
    let text = nginx_log_choices("nginx-log-off", "server {\n access_log off;\n}\n", "");
    assert!(
        text.contains("nginx — /var/log/nginx/error.log [deployer, nginx default]"),
        "{text}"
    );
    assert!(!text.contains("/var/log/nginx/access.log"), "{text}");
}

#[test]
fn nginx_logs_explicit_logs_block_wins() {
    let text = nginx_log_choices(
        "nginx-log-override",
        "server {}\n",
        "    logs: {files: [/custom/site.log]}\n",
    );
    assert!(text.contains("nginx — /custom/site.log [logs:]"), "{text}");
    assert!(!text.contains("nginx default"), "{text}");
}

#[test]
fn nginx_logs_tail_the_discovered_files_locally() {
    let dir = nginx_repo(
        "nginx-log-read",
        "server {}\n",
        "      conf: nginx/site.conf\n      ssl: false\n",
    );
    let access = dir.join("access.log");
    let error = dir.join("error.log");
    std::fs::write(&access, "site request served\n").unwrap();
    std::fs::write(&error, "site error detail\n").unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        format!(
            "server {{\n access_log \"{}\" combined;\n error_log \"{}\" warn;\n}}\n",
            access.display(),
            error.display()
        ),
    )
    .unwrap();
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "host: example.md, user: root, dir: /var/universal/example",
        &format!(
            "host: localhost, method: local, sudo: false, dir: {}",
            dir.display()
        ),
    );
    std::fs::write(cfg, body).unwrap();
    let out = run_in(&dir, &["logs", "--tail", "1"]);
    let text = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(text.contains("site request served"), "{text}");
    assert!(text.contains("site error detail"), "{text}");
    assert!(stderr.contains("[deployer]"), "{stderr}");
}

#[test]
fn compose_remote_health_can_set_the_host_header() {
    let dir = tmpdir("compose-health-host");
    std::fs::write(dir.join("Dockerfile"), "FROM scratch\n").unwrap();
    std::fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
    let body = r#"
version: 1
app: example
defaults: {target: production}
targets: {production: {host: example.com, dir: /srv/example}}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      image: {tag: example/app:latest, context: ., transport: tarball}
      health:
        remote_url: http://127.0.0.1:8000/healthz
        host: example.com
"#;
    std::fs::write(dir.join(".deliver.yml"), body).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("-H 'Host: example.com'"), "{text}");
    assert!(text.contains("|| STATUS=000"), "{text}");
    assert!(!text.contains("HTTP 400000"), "{text}");
}

#[test]
fn compose_deploy_history_is_recorded_on_the_target() {
    let dir = compose_repo("compose-history", "");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("record deploy"), "{text}");
    assert!(text.contains(".deliver/history.tsv"), "{text}");
}

#[test]
fn init_detects_a_hugo_repo() {
    let dir = tmpdir("init");
    let web = dir.join("apps/web");
    std::fs::create_dir_all(web.join("content")).unwrap();
    std::fs::write(web.join("hugo.toml"), "baseURL = 'https://x/'\n").unwrap();
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(dir.join("nginx/site.conf"), "server {}\n").unwrap();

    let out = deliver()
        .args(["init", "--path"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Hugo site at apps/web"), "{text}");
    assert!(text.contains("deployer: hugo"), "{text}");
    assert!(text.contains("nginx vhost nginx/site.conf"), "{text}");
    // No install script present → managed strategy.
    assert!(text.contains("strategy: managed"), "{text}");
}

#[test]
fn deploy_dry_run_executes_nothing() {
    let dir = tmpdir("dryrun");
    let marker = dir.join("should-not-exist.txt");
    let body = format!(
        r#"
version: 1
app: t
defaults: {{target: local}}
targets: {{local: {{host: localhost, dir: /tmp/nope}}}}
services:
  a:
    deployer: files
    before: [{{command: 'touch {}'}}]
    config: {{src: x.txt}}
"#,
        marker.display()
    );
    std::fs::write(dir.join("x.txt"), "payload\n").unwrap(); // preflight checks inputs exist
    let cfg = write_config(&dir, &body);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .args(["deploy", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!marker.exists(), "dry run must not execute steps");
}

#[test]
fn dry_run_with_version_compiles_the_release_without_tagging() {
    let dir = local_deploy_repo("dryrun-version");
    git_init_tagged(&dir, "v1.0.0");
    std::fs::write(dir.join("payload.txt"), "next\n").unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-qm", "next"]] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
    }
    let out = run_in(&dir, &["deploy", "--dry-run", "--version", "1.1.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("release:        v1.1.0"), "{text}");
    assert!(!tag_exists(&dir, "v1.1.0"), "dry run must not tag");
}

// --- config discovery -------------------------------------------------------

fn run_in(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    deliver()
        .current_dir(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn discovers_deliver_yml_in_cwd() {
    let dir = tmpdir("discover-cwd");
    std::fs::write(dir.join(".deliver.yml"), SAMPLE).unwrap();
    let out = run_in(&dir, &["validate"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains(".deliver.yml"), "{text}");
}

#[test]
fn discovers_deliveryboy_config_dir() {
    let dir = tmpdir("discover-dir");
    std::fs::create_dir_all(dir.join(".deliveryboy")).unwrap();
    std::fs::write(dir.join(".deliveryboy/config.yml"), SAMPLE).unwrap();
    let out = run_in(&dir, &["validate"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).replace('\\', "/");
    assert!(text.contains(".deliveryboy/config.yml"), "{text}");
}

#[test]
fn discovers_config_from_a_subdirectory() {
    let dir = tmpdir("discover-up");
    std::fs::write(dir.join(".deliver.yml"), SAMPLE).unwrap();
    let nested = dir.join("apps/web/deep");
    std::fs::create_dir_all(&nested).unwrap();
    let out = run_in(&nested, &["validate"]);
    assert!(
        out.status.success(),
        "walking up failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn plain_file_wins_over_config_dir() {
    let dir = tmpdir("discover-order");
    std::fs::write(dir.join(".deliver.yml"), SAMPLE).unwrap();
    std::fs::create_dir_all(dir.join(".deliveryboy")).unwrap();
    std::fs::write(dir.join(".deliveryboy/config.yml"), SAMPLE).unwrap();
    let out = run_in(&dir, &["validate"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(".deliver.yml") && !text.contains(".deliveryboy/config.yml"),
        "{text}"
    );
}

#[test]
fn missing_config_explains_where_it_looked() {
    let dir = tmpdir("discover-none");
    // .git stops the upward walk so we don't find a real config above tmp.
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let out = run_in(&dir, &["validate"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no config file found"), "{err}");
    assert!(err.contains(".deliveryboy/config.yml"), "{err}");
    assert!(err.contains("deliver init"), "{err}");
}

#[test]
fn explicit_config_flag_overrides_discovery() {
    let dir = tmpdir("discover-explicit");
    std::fs::write(dir.join(".deliver.yml"), SAMPLE).unwrap();
    let other = dir.join("other.yml");
    std::fs::write(&other, SAMPLE.replace("app: sample", "app: elsewhere")).unwrap();
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&other)
        .arg("validate")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("elsewhere"));
}

// --- init write prompt ------------------------------------------------------

fn hugo_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    let web = dir.join("apps/web");
    std::fs::create_dir_all(web.join("content")).unwrap();
    std::fs::write(web.join("hugo.toml"), "baseURL = 'https://x/'\n").unwrap();
    dir
}

#[test]
fn init_without_write_and_no_input_does_not_write() {
    let dir = hugo_repo("init-eof");
    let out = deliver()
        .args(["init", "--path"])
        .arg(&dir)
        .stdin(std::process::Stdio::null()) // EOF
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Write "), "should have prompted: {text}");
    assert!(text.contains("no input"), "{text}");
    assert!(!dir.join(".deliver.yml").exists(), "must not write on EOF");
}

#[test]
fn init_prompt_accepts_yes_from_stdin() {
    use std::io::Write;
    let dir = hugo_repo("init-yes");
    let mut child = deliver()
        .args(["init", "--path"])
        .arg(&dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"y\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(
        dir.join(".deliver.yml").exists(),
        "expected the config to be written"
    );
    let body = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    assert!(body.contains("deployer: hugo"), "{body}");
}

#[test]
fn init_prompt_declines_on_n() {
    use std::io::Write;
    let dir = hugo_repo("init-no");
    let mut child = deliver()
        .args(["init", "--path"])
        .arg(&dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"n\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(!dir.join(".deliver.yml").exists());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Not written"));
}

#[test]
fn init_write_flag_skips_the_prompt() {
    let dir = hugo_repo("init-write");
    let out = deliver()
        .args(["init", "--write", "--path"])
        .arg(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(dir.join(".deliver.yml").exists());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("[y/N]"));
}

#[test]
fn init_refuses_to_clobber_without_force() {
    let dir = hugo_repo("init-exists");
    std::fs::write(dir.join(".deliver.yml"), "# mine\n").unwrap();
    let out = deliver()
        .args(["init", "--write", "--path"])
        .arg(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("--force"));
    assert_eq!(
        std::fs::read_to_string(dir.join(".deliver.yml")).unwrap(),
        "# mine\n"
    );
}

// --- nginx_vhost managed strategy -------------------------------------------

/// Mirrors sample's real vhost: an HTTP redirect block, an apex HTTPS block
/// with its own cert, and a www block with a *different* cert.
const TWO_CERT_VHOST: &str = r#"
server {
    listen 80;
    server_name example.md www.example.md;
    location /.well-known/acme-challenge/ { root /var/www/le; }
    location / { return 301 https://example.md$request_uri; }
}
server {
    listen 443 ssl;
    server_name example.md;
    ssl_certificate /etc/letsencrypt/live/example.md/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/example.md/privkey.pem;
    root /var/www/example/web;
}
server {
    listen 443 ssl;
    server_name www.example.md;
    ssl_certificate /etc/letsencrypt/live/www.example.md/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/www.example.md/privkey.pem;
    return 301 https://example.md$request_uri;
}
"#;

fn nginx_repo(name: &str, vhost: &str, service_cfg: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(dir.join("nginx/site.conf"), vhost).unwrap();
    let cfg = format!(
        r#"
version: 1
app: example
defaults: {{target: production}}
targets:
  production: {{host: example.md, user: root, dir: /var/universal/example}}
services:
  nginx:
    deployer: nginx-vhost
    config:
{service_cfg}
"#
    );
    std::fs::write(dir.join(".deliver.yml"), cfg).unwrap();
    dir
}

#[test]
fn managed_pairs_each_cert_with_only_its_own_domains() {
    let dir = nginx_repo(
        "nginx-two-certs",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      certbot:\n        email: ops@example.md\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);

    // Two separate cert steps, each scoped to its own cert name.
    assert!(
        text.contains("certbot: ensure example.md covers ["),
        "{text}"
    );
    assert!(
        text.contains("certbot: ensure www.example.md covers ["),
        "{text}"
    );
    assert!(text.contains("--cert-name example.md"), "{text}");
    assert!(text.contains("--cert-name www.example.md"), "{text}");
    // The apex cert must NOT claim the www domain (that was the bug).
    let apex = text.split("certbot: ensure www.example.md").next().unwrap();
    let apex_step = apex.split("certbot: ensure example.md").nth(1).unwrap();
    assert!(
        !apex_step.contains("-d www.example.md"),
        "apex cert grabbed www: {apex_step}"
    );
}

#[test]
fn managed_is_idempotent_and_installs_with_rollback() {
    let dir = nginx_repo(
        "nginx-managed",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      certbot:\n        email: ops@example.md\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Skips issuance when the cert is already there.
    assert!(text.contains("already covers"), "idempotent skip: {text}");
    // Stages, validates, and restores the previous vhost on failure.
    assert!(
        text.contains("install vhost site.conf (validate + rollback on failure)"),
        "{text}"
    );
    assert!(text.contains("restoring previous vhost"), "{text}");
    assert!(text.contains("nginx -t"), "{text}");
}

#[test]
fn managed_needs_no_bootstrap_script() {
    let dir = nginx_repo(
        "nginx-no-script",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      certbot:\n        email: ops@example.md\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        !text.contains("bootstrap-tls"),
        "managed should not need a repo script: {text}"
    );
}

#[test]
fn managed_without_certbot_email_fails_loudly_at_runtime() {
    let dir = nginx_repo(
        "nginx-no-email",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // The guard is inside the step (we can't know remotely whether a cert exists).
    assert!(text.contains("certbot.email is not set"), "{text}");
}

#[test]
fn domains_override_is_rejected_when_ambiguous() {
    let dir = nginx_repo(
        "nginx-ambiguous",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      domains: [only.example.md]\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("ambiguous"));
}

#[test]
fn http_only_vhost_needs_no_cert_step() {
    let vhost = "server {\n    listen 80;\n    server_name plain.example.md;\n    root /srv;\n}\n";
    let dir = nginx_repo("nginx-plain", vhost, "      conf: nginx/site.conf\n");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(!text.contains("certbot: ensure"), "{text}");
    assert!(text.contains("install vhost site.conf"), "{text}");
}

#[test]
fn vhost_install_keeps_the_replaced_vhost_and_carries_an_undo() {
    let vhost = "server {\n    listen 80;\n    server_name plain.example.md;\n    root /srv;\n}\n";
    let dir = nginx_repo("nginx-undo-plan", vhost, "      conf: nginx/site.conf\n");
    let out = run_in(&dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let install = plan[0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .starts_with("install vhost")
        })
        .expect("no install step");
    let previous = "/var/universal/example/.deliver/nginx/site.conf.previous";
    let take = install["kind"]["Ssh"]["command"].as_str().unwrap();
    let undo = install["rollback"].as_str().expect("install has no undo");
    assert!(take.contains(previous), "{take}");
    assert!(undo.contains(previous), "{undo}");
    assert!(
        undo.contains("/etc/nginx/sites-available/site.conf"),
        "{undo}"
    );
    // Both sides of the shared-nginx window take the host-wide lock, not just
    // this app's deploy lock.
    let host_lock = "L='/var/lib/deliver/nginx.lock'";
    assert!(take.starts_with(host_lock), "{take}");
    assert!(undo.starts_with(host_lock), "{undo}");
    let reload = plan[0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["label"] == "verify: nginx -t, then reload")
        .expect("no verify reload step");
    assert!(
        reload["kind"]["Ssh"]["command"]
            .as_str()
            .unwrap()
            .starts_with(host_lock),
        "{reload}"
    );

    // A vhost-only config is no longer "nothing rollback-able".
    let out = run_in(&dir, &["rollback", "--dry-run"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(
        !text.contains("nothing in this config is rollback-able"),
        "{text}"
    );
    assert!(text.contains("undo \"install vhost site.conf"), "{text}");
}

/// A scratch nginx for the vhost install and undo scripts: `/etc/nginx` is a
/// directory under the test's tree, and `nginx`/`systemctl` are shims that
/// log each call and fail while a `fail-<name>` file exists.
#[cfg(unix)]
struct ScratchNginx {
    dir: std::path::PathBuf,
    install: String,
    undo: String,
}

#[cfg(unix)]
impl ScratchNginx {
    fn new(name: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmpdir(name);
        let (etc, bin, target) = (dir.join("etc-nginx"), dir.join("bin"), dir.join("target"));
        for d in [
            etc.join("sites-available"),
            etc.join("sites-enabled"),
            bin.clone(),
            target.join("nginx"),
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        for shim in ["nginx", "systemctl"] {
            let path = bin.join(shim);
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\necho \"{shim} $*\" >> {log}\n[ ! -e {fail} ]\n",
                    log = dir.join("calls.log").display(),
                    fail = dir.join(format!("fail-{shim}")).display(),
                ),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::create_dir_all(dir.join("nginx")).unwrap();
        std::fs::write(dir.join("nginx/site.conf"), "server {}\n").unwrap();
        std::fs::write(
            dir.join(".deliver.yml"),
            format!(
                r#"
version: 1
app: example
defaults: {{target: production}}
targets:
  production: {{method: local, dir: {}}}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/site.conf
"#,
                target.display()
            ),
        )
        .unwrap();
        let out = deliver()
            .current_dir(&dir)
            .env("DELIVER_NGINX_DIR", &etc)
            .env("DELIVER_NGINX_LOCK", dir.join("nginx.lock"))
            .args(["plan", "--json"])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let install = plan[0]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| {
                s["label"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("install vhost")
            })
            .expect("no install step")
            .clone();
        ScratchNginx {
            install: install["kind"]["Ssh"]["command"].as_str().unwrap().into(),
            undo: install["rollback"].as_str().unwrap().into(),
            dir,
        }
    }

    /// Ship `body` as the vhost this deploy installs.
    fn ship(&self, body: &str) {
        std::fs::write(self.dir.join("target/nginx/site.conf"), body).unwrap();
    }

    fn run(&self, script: &str) -> std::process::Output {
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        std::process::Command::new("sh")
            .args(["-c", script])
            .env("PATH", path)
            .output()
            .unwrap()
    }

    fn available(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.join("etc-nginx/sites-available/site.conf")).ok()
    }

    fn enabled(&self) -> bool {
        self.dir
            .join("etc-nginx/sites-enabled/site.conf")
            .symlink_metadata()
            .is_ok()
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.join("calls.log")).unwrap_or_default()
    }

    fn lock(&self) -> std::path::PathBuf {
        self.dir.join("nginx.lock")
    }

    /// Hold the host nginx lock as another app's deploy would, stamped
    /// `epoch` seconds.
    fn hold_lock(&self, epoch: u64) {
        std::fs::create_dir(self.lock()).unwrap();
        std::fs::write(
            self.lock().join("owner"),
            format!("{epoch} /var/universal/other other.conf\n"),
        )
        .unwrap();
    }
}

#[cfg(unix)]
fn now_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[cfg(unix)]
#[test]
fn vhost_install_waits_for_another_apps_nginx_window() {
    let n = std::sync::Arc::new(ScratchNginx::new("nginx-host-lock-wait"));
    n.ship("root /srv/v1;\n");
    n.hold_lock(now_epoch());

    let runner = std::sync::Arc::clone(&n);
    let install = std::thread::spawn(move || runner.run(&runner.install));
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert!(
        n.available().is_none(),
        "installed while another app held the nginx lock"
    );
    assert!(n.calls().is_empty(), "{}", n.calls());

    // The other app's reload is done: this one goes ahead.
    std::fs::remove_file(n.lock().join("owner")).unwrap();
    std::fs::remove_dir(n.lock()).unwrap();
    let out = install.join().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stderr.contains("waiting for the nginx host lock (")
            && stderr.contains("/var/universal/other other.conf"),
        "{stderr}"
    );
    assert_eq!(n.available().as_deref(), Some("root /srv/v1;\n"));
    assert!(!n.lock().exists(), "the install kept the nginx lock");
}

#[cfg(unix)]
#[test]
fn the_nginx_host_lock_is_given_back_on_failure_and_a_stale_one_is_broken() {
    let n = ScratchNginx::new("nginx-host-lock-stale");
    n.ship("root /srv/v1;\n");

    // A failed `nginx -t` exits 1 — and still releases the lock.
    std::fs::write(n.dir.join("fail-nginx"), "").unwrap();
    assert!(!n.run(&n.install).status.success());
    assert!(!n.lock().exists(), "a failed install kept the nginx lock");
    std::fs::remove_file(n.dir.join("fail-nginx")).unwrap();

    // A holder that died an hour ago does not block the next app.
    n.hold_lock(now_epoch() - 3600);
    let out = n.run(&n.install);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("breaking stale nginx host lock"));
    assert!(!n.lock().exists());

    // The undo serializes the same way.
    n.hold_lock(now_epoch() - 3600);
    let out = n.run(&n.undo);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("breaking stale nginx host lock"));
    assert!(!n.lock().exists());
}

#[cfg(unix)]
#[test]
fn vhost_undo_puts_back_the_vhost_a_deploy_replaced() {
    let n = ScratchNginx::new("nginx-undo-replace");
    std::fs::write(
        n.dir.join("etc-nginx/sites-available/site.conf"),
        "root /srv/v1;\n",
    )
    .unwrap();
    n.ship("root /srv/v2;\n");
    assert!(n.run(&n.install).status.success());
    assert_eq!(n.available().as_deref(), Some("root /srv/v2;\n"));
    assert!(n.enabled());

    // A later step failed (or `deliver rollback`): the undo restores v1.
    let out = n.run(&n.undo);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("restored previous vhost site.conf"));
    assert_eq!(n.available().as_deref(), Some("root /srv/v1;\n"));
    assert!(n.enabled());
    assert!(
        n.calls().ends_with("nginx -t\nsystemctl reload nginx\n"),
        "{}",
        n.calls()
    );

    // An undo whose reload is refused fails rather than claiming the restore.
    std::fs::write(n.dir.join("fail-nginx"), "").unwrap();
    assert!(!n.run(&n.undo).status.success());
}

#[cfg(unix)]
#[test]
fn vhost_undo_removes_a_first_install() {
    let n = ScratchNginx::new("nginx-undo-first");
    n.ship("root /srv/v1;\n");
    assert!(n.run(&n.install).status.success());
    assert!(n.available().is_some() && n.enabled());

    let out = n.run(&n.undo);
    assert!(out.status.success(), "{out:?}");
    assert!(n.available().is_none());
    assert!(!n.enabled());
}

#[cfg(unix)]
#[test]
fn a_first_vhost_install_whose_reload_fails_is_removed() {
    let n = ScratchNginx::new("nginx-undo-reload");
    n.ship("root /srv/v1;\n");
    std::fs::write(n.dir.join("fail-systemctl"), "").unwrap();
    let out = n.run(&n.install);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nginx reload failed"));
    assert!(n.available().is_none(), "the new vhost stayed installed");
    assert!(!n.enabled(), "the new vhost stayed enabled");
}

#[cfg(unix)]
#[test]
fn vhost_undo_refuses_without_a_recorded_previous_vhost() {
    let n = ScratchNginx::new("nginx-undo-none");
    let out = n.run(&n.undo);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("no previous vhost recorded — cannot roll back site.conf"));
}

#[test]
fn script_strategy_still_supported() {
    let dir = nginx_repo(
        "nginx-script",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      strategy: script\n      script: nginx/mine.sh activate\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("run nginx/mine.sh activate"), "{text}");
    assert!(
        !text.contains("certbot: ensure"),
        "script strategy owns certs: {text}"
    );
}

// --- multiple vhosts, ssl default, cert provider ----------------------------

fn multi_vhost_repo(name: &str, service_cfg: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(dir.join("nginx/site.conf"), TWO_CERT_VHOST).unwrap();
    std::fs::write(
        dir.join("nginx/api.conf"),
        "server {\n    listen 443 ssl;\n    server_name api.example.md;\n          ssl_certificate /etc/letsencrypt/live/api.example.md/fullchain.pem;\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("nginx/internal.conf"),
        "server {\n    listen 8080;\n    server_name internal.example.md;\n}\n",
    )
    .unwrap();
    let cfg = format!(
        r#"
version: 1
app: example
defaults: {{target: production}}
targets:
  production: {{host: example.md, user: root, dir: /var/universal/example}}
services:
  nginx:
    deployer: nginx-vhost
    config:
{service_cfg}
"#
    );
    std::fs::write(dir.join(".deliver.yml"), cfg).unwrap();
    dir
}

#[test]
fn multiple_vhosts_each_get_certs_and_an_install() {
    let dir = multi_vhost_repo(
        "nginx-multi",
        "      certbot:\n        email: ops@example.md\n      vhosts:\n        - conf: nginx/site.conf\n        - conf: nginx/api.conf\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);

    // Three distinct certs across the two vhosts.
    for cert in ["example.md", "www.example.md", "api.example.md"] {
        assert!(
            text.contains(&format!("certbot: ensure {cert} covers [")),
            "missing cert {cert}: {text}"
        );
    }
    // Both vhosts installed.
    assert!(text.contains("install vhost site.conf"), "{text}");
    assert!(text.contains("install vhost api.conf"), "{text}");
    // Certs are provisioned before any vhost is installed.
    let first_install = text.find("install vhost").unwrap();
    let last_cert = text.rfind("certbot: ensure").unwrap();
    assert!(
        last_cert < first_install,
        "certs must precede installs: {text}"
    );
}

#[test]
fn ssl_defaults_to_true_and_uses_certbot() {
    // No `ssl:` and no `provider:` in config — certs should still be provisioned.
    let dir = multi_vhost_repo(
        "nginx-ssl-default",
        "      certbot:\n        email: ops@example.md\n      vhosts:\n        - conf: nginx/api.conf\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("certbot: ensure api.example.md covers"),
        "{text}"
    );
    assert!(text.contains("certbot certonly --webroot"), "{text}");
}

#[test]
fn ssl_false_skips_certs_per_vhost() {
    let dir = multi_vhost_repo(
        "nginx-ssl-off",
        "      certbot:\n        email: ops@example.md\n      vhosts:\n        - conf: nginx/api.conf\n          ssl: false\n        - conf: nginx/site.conf\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        !text.contains("api.example.md/fullchain"),
        "api opted out of ssl: {text}"
    );
    assert!(
        text.contains("certbot: ensure example.md covers ["),
        "site.conf still gets certs: {text}"
    );
    assert!(
        text.contains("install vhost api.conf"),
        "still installed: {text}"
    );
}

#[test]
fn ssl_false_at_top_level_disables_all_certs() {
    let dir = multi_vhost_repo(
        "nginx-ssl-off-all",
        "      ssl: false\n      vhosts:\n        - conf: nginx/site.conf\n        - conf: nginx/api.conf\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(!text.contains("certbot: ensure"), "{text}");
    assert!(text.contains("install vhost site.conf") && text.contains("install vhost api.conf"));
}

#[test]
fn provider_none_skips_provisioning_but_still_installs() {
    let dir = multi_vhost_repo(
        "nginx-provider-none",
        "      provider: none\n      vhosts:\n        - conf: nginx/api.conf\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(!text.contains("certbot"), "{text}");
    assert!(text.contains("install vhost api.conf"), "{text}");
}

#[test]
fn unknown_provider_is_rejected() {
    let dir = multi_vhost_repo(
        "nginx-provider-bad",
        "      provider: acme-sh\n      vhosts:\n        - conf: nginx/api.conf\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown cert provider"));
}

#[test]
fn shared_cert_across_vhosts_is_provisioned_once() {
    let dir = tmpdir("nginx-shared-cert");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    for (file, host) in [("a.conf", "a.example.md"), ("b.conf", "b.example.md")] {
        std::fs::write(
            dir.join("nginx").join(file),
            format!(
                "server {{\n    listen 443 ssl;\n    server_name {host};\n                  ssl_certificate /etc/letsencrypt/live/shared.example.md/fullchain.pem;\n}}\n"
            ),
        )
        .unwrap();
    }
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: example
defaults: {target: production}
targets:
  production: {host: example.md, user: root, dir: /var/universal/example}
services:
  nginx:
    deployer: nginx-vhost
    config:
      certbot:
        email: ops@example.md
      vhosts:
        - conf: nginx/a.conf
        - conf: nginx/b.conf
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert_eq!(
        text.matches("certbot: ensure shared.example.md").count(),
        1,
        "{text}"
    );
    // Both hosts land on the one cert.
    assert!(
        text.contains("-d a.example.md") && text.contains("-d b.example.md"),
        "{text}"
    );
}

#[test]
fn conf_and_vhosts_together_is_an_error() {
    let dir = multi_vhost_repo(
        "nginx-both",
        "      conf: nginx/site.conf\n      vhosts:\n        - conf: nginx/api.conf\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not both"));
}

// --- atomic releases, rollback, preflight, commands -------------------------

fn hugo_site_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    let web = dir.join("apps/web");
    std::fs::create_dir_all(web.join("content")).unwrap();
    std::fs::write(web.join("hugo.toml"), "baseURL = 'https://x/'\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: demo.example.md, user: root, dir: /var/universal/demo}
services:
  web:
    deployer: hugo
    config: {source: apps/web, remote_subdir: web, owner: www-data:www-data}
"#,
    )
    .unwrap();
    dir
}

#[test]
fn deploy_uses_release_dirs_and_never_wipes_the_live_path() {
    let dir = hugo_site_repo("rel-atomic");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    // Release dirs are named after the deploy version (UTC stamp + sha).
    assert!(text.contains("stage release 20"), "{text}");
    assert!(text.contains("/releases/20"), "{text}");
    // The atomic swap, not an in-place overwrite.
    assert!(text.contains("activate release"), "{text}");
    assert!(
        text.contains("mv -Tf"),
        "expected an atomic symlink rename: {text}"
    );
    // The old destructive pattern must be gone.
    assert!(
        !text.contains("-mindepth 1 -maxdepth 1 -exec rm -rf"),
        "live path is still being emptied: {text}"
    );
}

#[test]
fn release_is_sanity_checked_before_activation() {
    let dir = hugo_site_repo("rel-guard");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    let check = text
        .find("is not empty")
        .expect("expected an empty-release guard");
    let activate = text
        .find("activate release")
        .expect("expected an activate step");
    assert!(
        check < activate,
        "the guard must run before activation: {text}"
    );
}

#[test]
fn activation_carries_a_rollback_and_releases_are_pruned() {
    let dir = hugo_site_repo("rel-rollback");
    let out = run_in(&dir, &["plan", "--json"]);
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan[0]["steps"].as_array().unwrap();

    let activate = steps
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .starts_with("activate release")
        })
        .expect("no activate step");
    let undo = activate["rollback"]
        .as_str()
        .expect("activate step has no rollback");
    assert!(
        undo.contains(".deliver-previous"),
        "rollback should use the recorded previous: {undo}"
    );
    assert!(
        undo.contains("mv -Tf"),
        "rollback should swap atomically too: {undo}"
    );

    assert!(
        steps.iter().any(|s| s["label"]
            .as_str()
            .unwrap_or("")
            .starts_with("prune old releases")),
        "expected a prune step"
    );
}

#[test]
fn rollback_command_reports_when_nothing_is_reversible() {
    // A commands-only service mutates nothing reversible.
    let dir = tmpdir("rollback-none");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: demo.example.md, user: root, dir: /var/universal/demo}
services:
  fix:
    deployer: commands
    config:
      steps:
        - ssh: echo hi
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["rollback"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("nothing in this config is rollback-able")
    );
}

#[test]
fn dry_run_announces_available_undo() {
    let dir = hugo_site_repo("rel-dryrun");
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("undo available if a later step fails"),
        "{text}"
    );
}

#[test]
fn commands_deployer_compiles_declared_steps() {
    let dir = tmpdir("cmds");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: demo.example.md, user: root, dir: /srv/demo}
services:
  perms:
    deployer: commands
    config:
      steps:
        - ssh: sudo install -d -m 755 /srv/demo/downloads
        - command: echo local
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("sudo install -d -m 755 /srv/demo/downloads"),
        "{text}"
    );
    assert!(text.contains("echo local"), "{text}");
}

#[test]
fn commands_deployer_expands_release_placeholders() {
    let dir = tmpdir("cmd-placeholders");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: demo.example.md, user: root, dir: /srv/demo}
services:
  release:
    deployer: commands
    config:
      steps:
        - command: echo {version} {release} {sha} {deploy} {work}
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "v1.2.3");

    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("echo 1.2.3 v1.2.3"), "{text}");
    for placeholder in ["{version}", "{release}", "{sha}", "{deploy}", "{work}"] {
        assert!(
            !text.contains(placeholder),
            "unexpanded {placeholder}: {text}"
        );
    }
}

#[test]
fn commands_deployer_requires_steps() {
    let dir = tmpdir("cmds-empty");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: demo.example.md, user: root, dir: /srv/demo}
services:
  perms:
    deployer: commands
    config: {}
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("`steps:` is required"));
}

#[test]
fn preflight_reports_missing_input_files() {
    let dir = tmpdir("preflight-missing");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: demo.example.md, user: root, dir: /srv/demo}
services:
  nginx:
    deployer: nginx-vhost
    config:
      ssl: false
      conf: nginx/missing.conf
"#,
    )
    .unwrap();
    // With ssl: false the conf is never parsed, so preflight is what catches it.
    let out = run_in(&dir, &["preflight"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("missing file referenced by config"), "{err}");
    assert!(err.contains("nginx/missing.conf"), "{err}");
}

#[test]
fn preflight_checks_the_tools_the_target_itself_must_run() {
    // A fresh or post-upgrade host used to sail through preflight and die at
    // `docker compose up` or `nginx -t`, after the build and the ship. Against
    // a local target the "remote" is this machine, so whether each tool is
    // installed depends on the host running the test — what must hold is that
    // every declared tool is checked, one way or the other.
    let dir = tmpdir("preflight-remote-tools");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/demo.conf"),
        "server { listen 80; server_name demo.example.com; }\n",
    )
    .unwrap();
    std::fs::write(dir.join("docker-compose.yml"), "services: {}\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: local}
targets:
  local: {method: local, dir: .}
services:
  app:
    deployer: docker-compose
  nginx:
    deployer: nginx-vhost
    needs: [app]
    config: {ssl: false, conf: nginx/demo.conf}
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["preflight"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let checked = |tool: &str| {
        text.lines().any(|line| {
            (line.contains("tool(s) present on the local target:")
                && line
                    .split_once(": ")
                    .is_some_and(|(_, list)| list.split(", ").any(|t| t.trim() == tool)))
                || line.trim_end().ends_with(&format!(
                    "required tool not installed on the local target: {tool}"
                ))
        })
    };
    for tool in ["docker", "docker compose", "nginx", "systemctl"] {
        assert!(
            checked(tool),
            "{tool} was not checked on the target:\n{text}"
        );
    }
}

/// A config whose `nginx` service cannot compile (a `render:` placeholder wants
/// a secret no provider has) while its `web` service compiles fine, plus an
/// input file that is missing. One run should name all of it.
fn wont_compile_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server { server_name __SITE_DOMAIN__; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production:
    host: box.example.md
    user: root
    dir: /srv/demo
    ssh: {key: /definitely/not/here.pem}
secrets:
  SITE_DOMAIN: {env: DELIVER_TEST_ABSENT_DOMAIN}
services:
  web:
    deployer: hugo
    config: {source: apps/web, remote_subdir: web}
  nginx:
    deployer: nginx-vhost
    needs: [web]
    config:
      ssl: false
      conf: nginx/site.conf
      render:
        __SITE_DOMAIN__: "{secret:SITE_DOMAIN}"
"#,
    )
    .unwrap();
    dir
}

#[test]
fn preflight_reports_a_plan_that_will_not_compile_as_one_more_problem() {
    // The docs promise preflight "reports every problem it can find in one
    // pass". A compile error used to escape as a top-level error instead, so
    // the tools / input-file / ssh checks never ran at all and an operator who
    // was *also* missing something found that out one run at a time.
    let dir = wont_compile_repo("preflight-wont-compile");
    let out = run_in(&dir, &["preflight"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");

    // The compile failure is reported...
    assert!(text.contains("plan will not compile"), "{text}");
    assert!(text.contains("service 'nginx'"), "{text}");
    // ...and it no longer cuts the report short: the phase runs,
    assert!(text.contains("Preflight"), "{text}");
    // the service that *did* compile still contributes its tool check,
    assert!(text.contains("tool(s) present"), "{text}");
    // the missing input is named in the same pass,
    assert!(
        text.contains("missing file referenced by config: apps/web"),
        "{text}"
    );
    // and so is the host nobody can reach.
    assert!(text.contains("cannot ssh non-interactively"), "{text}");
}

#[test]
fn a_service_that_will_not_compile_still_gets_its_host_probed() {
    // The failing service is the *only* one, so there is no plan at all to
    // derive a (target, host) pair from — preflight falls back to the config.
    let dir = wont_compile_repo("preflight-wont-compile-solo");
    let out = run_in(&dir, &["preflight", "--service", "nginx"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("plan will not compile"), "{text}");
    assert!(text.contains("cannot ssh non-interactively"), "{text}");
}

#[test]
fn a_plan_that_will_not_compile_is_still_fatal_everywhere_else() {
    // Preflight is the exception, not a new tolerance: `plan`, `deploy` and
    // `rollback` must still refuse a config with a broken service, with the
    // same message and the same first-failure ordering as before.
    let dir = wont_compile_repo("wont-compile-fatal");
    for args in [
        vec!["plan"],
        vec!["deploy", "--dry-run", "-y"],
        vec!["rollback"],
    ] {
        let out = run_in(&dir, &args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(2), "{args:?}: {text}");
        assert!(
            text.contains("service 'nginx': nginx-vhost:"),
            "{args:?}: {text}"
        );
        // Not the preflight wording — this is a hard error, not a finding.
        assert!(!text.contains("plan will not compile"), "{args:?}: {text}");
    }
}

#[test]
fn deploy_runs_preflight_before_touching_anything() {
    let dir = hugo_site_repo("preflight-order");
    // Force a preflight failure: a before-hook naming a binary that can't exist.
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "    deployer: hugo",
        "    deployer: hugo\n    before: [{command: definitely-not-a-real-binary-xyz --go}]",
    );
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["deploy", "--dry-run"]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("preflight failed"), "{err}");
    assert!(err.contains("definitely-not-a-real-binary-xyz"), "{err}");
}

// --- staged output ----------------------------------------------------------

#[test]
fn announces_version_and_phases_in_order() {
    let dir = hugo_site_repo("ui-phases");
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Phase narration goes to stderr; step content to stdout.
    let err = String::from_utf8_lossy(&out.stderr);

    assert!(
        err.starts_with(&format!("Delivery Boy CLI v{}", env!("CARGO_PKG_VERSION"))),
        "should open with the version banner: {err}"
    );
    let order = [
        "Loading configuration",
        "Compiling plan",
        "Preflight",
        "Dry run",
        "Done",
    ];
    let mut last = 0;
    for phase in order {
        let at = err
            .find(phase)
            .unwrap_or_else(|| panic!("missing phase {phase:?}: {err}"));
        assert!(at >= last, "phase {phase:?} out of order: {err}");
        last = at;
    }
    // Loading reports what it picked up.
    assert!(err.contains("config: "), "{err}");
    assert!(err.contains("app: demo"), "{err}");
}

#[test]
fn json_output_stays_clean_on_stdout() {
    let dir = hugo_site_repo("ui-json");
    let out = run_in(&dir, &["plan", "--json"]);
    // Banner/phases must not corrupt machine-readable output.
    serde_json::from_slice::<serde_json::Value>(&out.stdout).expect("stdout must be pure JSON");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Delivery Boy CLI v"));
}

// --- target login method ----------------------------------------------------

fn login_repo(name: &str, target_yaml: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(dir.join("payload.txt"), "hi\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: production}}
targets:
  production:
{target_yaml}
services:
  ship:
    deployer: files
    config: {{src: payload.txt}}
"#
        ),
    )
    .unwrap();
    dir
}

#[test]
fn ssh_key_is_used_for_the_scp_transport() {
    let dir = login_repo(
        "login-key",
        "    host: box.example.md\n    user: deploy\n    port: 2222\n    dir: /srv/demo\n    ssh:\n      key: /keys/id_ed25519\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("scp -C -p -o Port=2222 -i /keys/id_ed25519"),
        "{text}"
    );
    assert!(text.contains("deploy@box.example.md:/srv/demo/"), "{text}");
}

#[test]
fn ssh_options_jump_and_strict_host_checking_are_passed() {
    let dir = login_repo(
        "login-opts",
        "    host: box.example.md\n    user: root\n    dir: /srv/demo\n    ssh:\n      key: /keys/k\n      agent: false\n      strict_host_key_checking: accept-new\n      jump: bastion.example.md\n      options: [\"-o\", \"ServerAliveInterval=30\"]\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("IdentitiesOnly=yes"),
        "agent: false should pin the identity: {text}"
    );
    assert!(text.contains("StrictHostKeyChecking=accept-new"), "{text}");
    assert!(text.contains("-J bastion.example.md"), "{text}");
    assert!(text.contains("ServerAliveInterval=30"), "{text}");
}

#[test]
fn agent_only_target_needs_no_key() {
    let dir = login_repo(
        "login-agent",
        "    host: box.example.md\n    user: root\n    dir: /srv/demo\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("scp -C -p -o Port=22 "), "{text}");
    assert!(
        !text.contains(" -i "),
        "no identity file should be passed: {text}"
    );
}

#[test]
fn local_method_skips_ssh_entirely() {
    let dir = login_repo(
        "login-local",
        "    host: localhost\n    user: root\n    dir: /srv/demo\n    method: local\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // No ssh transport, no user@host: prefix — it's this machine.
    assert!(!text.contains("scp"), "{text}");
    assert!(!text.contains("root@localhost:"), "{text}");
    assert!(text.contains("cp -p payload.txt /srv/demo/"), "{text}");

    // Preflight has no remote to reach.
    let pf = String::from_utf8_lossy(&run_in(&dir, &["preflight"]).stderr).to_string();
    assert!(pf.contains("target is local (no ssh needed)"), "{pf}");
}

#[test]
fn unknown_method_is_rejected() {
    let dir = login_repo(
        "login-bad",
        "    host: box.example.md\n    user: root\n    dir: /srv/demo\n    method: telnet\n",
    );
    let out = run_in(&dir, &["validate"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("method must be 'ssh' or 'local'"));
}

#[test]
fn tilde_in_key_path_is_expanded() {
    let dir = login_repo(
        "login-tilde",
        "    host: box.example.md\n    user: root\n    dir: /srv/demo\n    ssh:\n      key: ~/.ssh/demo.pem\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap();
    let key = std::path::Path::new(&home).join(".ssh/demo.pem");
    assert!(text.contains(&format!("-i {}", key.display())), "{text}");
}

// --- deploy version vs app release -----------------------------------------

#[test]
fn reports_deploy_version_and_release_separately() {
    let dir = hugo_site_repo("ver-outputs");
    let err = String::from_utf8_lossy(&run_in(&dir, &["deploy", "--dry-run"]).stderr).to_string();

    assert!(err.contains("▸ Versioning"), "{err}");
    assert!(err.contains("deploy version: "), "{err}");
    assert!(err.contains("release "), "{err}");
    // Both are reported again as outputs when it finishes.
    let done = err.split("▸ Done").nth(1).expect("no Done phase");
    assert!(done.contains("deploy version:"), "{done}");
    assert!(done.contains("release:"), "{done}");
}

#[test]
fn deploy_version_is_a_sortable_utc_stamp_plus_sha() {
    let dir = hugo_site_repo("ver-format");
    let out = run_in(&dir, &["plan", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // e.g. 20260730T064040Z-<sha> used as the release directory name.
    // Take it from the stage step, which names the release directly.
    let at = text.find("stage release ").expect("no stage step");
    let tail = &text[at + "stage release ".len()..];
    let id: String = tail
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '"')
        .collect();
    assert_eq!(
        id.len(),
        16 + 1 + id.split('-').nth(1).unwrap_or("").len(),
        "unexpected id: {id}"
    );
    assert!(
        id.contains('T') && id.contains("Z-"),
        "not a UTC stamp: {id}"
    );
    assert!(id.starts_with("20"), "{id}");
}

#[test]
fn release_from_commit_count_is_supported() {
    // What Sparkle needs: a monotonic integer, independent of any CI counter.
    let dir = hugo_site_repo("ver-count");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "app: demo",
        "app: demo
release:
  version_from: commit-count",
    );
    std::fs::write(&cfg, body).unwrap();

    let err = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stderr).to_string();
    assert!(err.contains("(commit-count)"), "{err}");
}

#[test]
fn deploy_history_is_recorded_on_the_target() {
    let dir = hugo_site_repo("ver-history");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("record deploy"), "{text}");
    assert!(text.contains(".deliver/history.tsv"), "{text}");
}

// --- macos_app --------------------------------------------------------------

/// Make `dir` a git repo with `tag` on HEAD — a release number comes from a tag.
fn git_init_tagged(dir: &std::path::Path, tag: &str) {
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "t@example.com"],
        vec!["config", "user.name", "T"],
        vec!["add", "-A"],
        vec!["commit", "-qm", "init"],
        vec!["tag", tag],
    ] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(&args)
            .output()
            .unwrap();
    }
}

fn macos_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    std::fs::write(dir.join("notes/1.0.0.html"), "<p>notes</p>").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /var/universal/demo}
services:
  macos:
    deployer: macos-app
    config:
      lane: release
      dmg: build/Demo-{version}.dmg
      appcast:
        url: https://demo.example.md/download/mac/appcast.xml
        download_url_prefix: https://demo.example.md/download/mac/
        notes: notes/{version}.html
        ed_key_keychain: demo-sparkle-private
      publish:
        remote_subdir: downloads/mac
        aliases:
          - Demo.dmg
          - latest/Demo.dmg
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "1.0.0");
    dir
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_compiles_the_release_lifecycle() {
    let dir = macos_repo("macos-plan");
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);

    // Guards run before anything is built.
    let build_at = text.find("fastlane release").expect("no fastlane step");
    for guard in [
        "is well-formed and the tree is clean",
        "is newer than the published appcast",
    ] {
        let at = text
            .find(guard)
            .unwrap_or_else(|| panic!("missing guard {guard}: {text}"));
        assert!(
            at < build_at,
            "guard {guard:?} must precede the build: {text}"
        );
    }
    // Version + build are passed to the lane, not invented by it.
    assert!(text.contains("VERSION=1.0.0 BUILD="), "{text}");
    // Clean-tree guard disables core.fsmonitor so ephemeral worktrees don't
    // spin up or wait on fsmonitor daemons inherited from the main repo config.
    assert!(
        text.contains("git -c core.fsmonitor=false status --porcelain"),
        "{text}"
    );
    // Appcast is seeded from the live feed so old items survive.
    assert!(
        text.contains("curl -fsS https://demo.example.md/download/mac/appcast.xml -o"),
        "{text}"
    );
    assert!(text.contains("--ed-key-file -"), "{text}");
    assert!(
        text.contains("SourcePackages/artifacts/sparkle/Sparkle/bin/generate_appcast"),
        "{text}"
    );
    assert!(text.contains("command -v generate_appcast"), "{text}");
    assert!(!text.contains("$HOME/dev/sparkle"), "{text}");
    // Aliases are explicit and can use nested output paths.
    assert!(
        text.contains("Demo-1.0.0.dmg") && text.contains("Demo.dmg"),
        "{text}"
    );
    assert!(text.contains("latest/Demo.dmg"), "{text}");
    assert!(
        text.contains(
            "publish Demo-1.0.0.dmg + Demo.dmg + latest/Demo.dmg + Demo-1.0.0.html + appcast.xml"
        ),
        "{text}"
    );
    assert!(
        text.contains("verify Sparkle release notes are downloadable"),
        "{text}"
    );
    assert!(
        text.contains("verify alias Demo.dmg is downloadable"),
        "{text}"
    );
    assert!(
        text.contains("verify alias Demo.dmg matches Demo-1.0.0.dmg"),
        "{text}"
    );
    assert!(
        text.contains("verify alias latest/Demo.dmg is downloadable"),
        "{text}"
    );
    assert!(
        text.contains("published alias Demo.dmg does not match Demo-1.0.0.dmg"),
        "{text}"
    );
    // Publish + verify.
    assert!(text.contains("verify appcast advertises 1.0.0"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_does_not_invent_publish_aliases() {
    let dir = macos_repo("macos-no-alias");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "      publish:\n        remote_subdir: downloads/mac\n        aliases:\n          - Demo.dmg\n          - latest/Demo.dmg\n",
        "",
    );
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("publish Demo-1.0.0.dmg + Demo-1.0.0.html + appcast.xml"),
        "{text}"
    );
    assert!(!text.contains("verify alias"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_rejects_publish_aliases_outside_the_publish_dir() {
    let dir = macos_repo("macos-bad-alias");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("          - Demo.dmg\n", "          - ../Demo.dmg\n");
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("must be a relative path"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_guards_sparkle_build_number_against_live_appcast() {
    let dir = macos_repo("macos-guard");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("sparkle:version"),
        "must read published versions: {text}"
    );
    assert!(
        text.contains("clients would never see the update"),
        "{text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_requires_an_ed_key_source() {
    let dir = macos_repo("macos-nokey");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("        ed_key_keychain: demo-sparkle-private\n", "");
    std::fs::write(&cfg, body).unwrap();
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("EdDSA private key"));
}

/// Run one planned shell command the way a `method: local` step does.
#[cfg(target_os = "macos")]
fn sh(command: &str) -> bool {
    std::process::Command::new("sh")
        .args(["-c", command])
        .status()
        .unwrap()
        .success()
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_snapshots_the_live_appcast_and_its_undo_restores_it() {
    let dir = macos_repo("macos-undo");
    let site = dir.join("site");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "production: {host: box.example.md, user: root, dir: /var/universal/demo}",
        &format!("production: {{method: local, dir: {}}}", site.display()),
    );
    std::fs::write(&cfg, body).unwrap();
    let out = run_in(&dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan[0]["steps"].as_array().unwrap();
    let at = |prefix: &str| {
        steps
            .iter()
            .position(|s| s["label"].as_str().unwrap_or("").starts_with(prefix))
            .unwrap_or_else(|| panic!("no step {prefix}"))
    };
    // Taken before the publish overwrites the feed, so an unwind gets it back.
    assert!(at("snapshot live appcast") < at("publish "));
    let snapshot = &steps[at("snapshot live appcast")];
    let take = snapshot["kind"]["Ssh"]["command"].as_str().unwrap();
    let undo = snapshot["rollback"].as_str().expect("snapshot has no undo");

    let feed = site.join("downloads/mac/appcast.xml");
    std::fs::create_dir_all(feed.parent().unwrap()).unwrap();
    std::fs::write(&feed, "<rss>1.0.0 build 7</rss>").unwrap();
    assert!(sh(take));
    std::fs::write(&feed, "<rss>bad build 8</rss>").unwrap();
    assert!(sh(undo));
    assert_eq!(
        std::fs::read_to_string(&feed).unwrap(),
        "<rss>1.0.0 build 7</rss>"
    );
    // The snapshot sits outside the public download directory.
    assert!(!site.join("downloads/mac/appcast.prev.xml").exists());

    // A first release had no feed before it: the undo removes the new one.
    std::fs::remove_file(&feed).unwrap();
    assert!(sh(take));
    std::fs::write(&feed, "<rss>first build</rss>").unwrap();
    assert!(sh(undo));
    assert!(!feed.exists());

    // `deliver rollback` now has something to do for a macOS-only config.
    let out = run_in(&dir, &["rollback", "--dry-run"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("nothing in this config is rollback-able"),
        "{text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_publishes_to_s3_with_redacted_secrets_and_appcast_last() {
    let dir = tmpdir("macos-s3");
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    std::fs::write(dir.join("notes/1.0.0.html"), "<p>notes</p>").unwrap();
    std::fs::write(
        dir.join(".env.deploy"),
        "R2_ACCESS_KEY_ID=r2-access-key-test\nR2_SECRET_ACCESS_KEY=r2-super-secret-value\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /var/universal/demo}
secrets:
  providers:
    - file: .env.deploy
  define:
    R2_ACCESS_KEY_ID: {}
    R2_SECRET_ACCESS_KEY: {}
services:
  macos:
    deployer: macos-app
    config:
      lane: release
      dmg: build/Demo-{version}.dmg
      appcast:
        url: https://downloads.example.md/mac/appcast.xml
        download_url_prefix: https://downloads.example.md/mac/
        notes: notes/{version}.html
        ed_key_keychain: demo-sparkle-private
      publish:
        s3:
          bucket: demo-bucket
          prefix: downloads/mac
          endpoint: https://example.r2.cloudflarestorage.com
          access_key_id: "{secret:R2_ACCESS_KEY_ID}"
          secret_access_key: "{secret:R2_SECRET_ACCESS_KEY}"
          archive_prefix: symbols/mac
        aliases:
          - Demo.dmg
        archive:
          - build/Demo-{version}.dSYM.tar.gz
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "1.0.0");

    let out = run_in(&dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout);
    // Secret values must never leak into serialized plan output.
    assert!(!raw.contains("r2-access-key-test"), "{raw}");
    assert!(!raw.contains("r2-super-secret-value"), "{raw}");

    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan[0]["steps"].as_array().unwrap();
    let find_step = |needle: &str| {
        steps
            .iter()
            .find(|s| s["label"].as_str().unwrap_or("").contains(needle))
            .unwrap_or_else(|| panic!("missing step containing {needle:?}: {raw}"))
    };

    // aws CLI guard runs before the build.
    let guard_at = steps
        .iter()
        .position(|s| s["label"].as_str().unwrap_or("").contains("aws CLI"))
        .expect("missing aws CLI guard");
    let build_at = steps
        .iter()
        .position(|s| s["label"].as_str().unwrap_or("").contains("fastlane"))
        .expect("missing build");
    assert!(guard_at < build_at);

    // No SSH publish steps were emitted.
    assert!(
        !steps
            .iter()
            .any(|s| s["label"].as_str().unwrap_or("").starts_with("fix perms")),
        "{raw}"
    );

    let snapshot_at = steps
        .iter()
        .position(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .starts_with("snapshot live appcast")
        })
        .expect("missing S3 appcast snapshot");
    let artifacts_at = steps
        .iter()
        .position(|s| {
            let label = s["label"].as_str().unwrap_or("");
            label.starts_with("publish ") && label.contains("Demo-1.0.0.dmg")
        })
        .expect("missing S3 artifact publish");
    let appcast_at = steps
        .iter()
        .position(|s| {
            s["label"].as_str().unwrap_or("")
                == "publish appcast.xml → s3://demo-bucket/downloads/mac"
        })
        .expect("missing S3 appcast publish");
    assert!(
        snapshot_at < artifacts_at && artifacts_at < appcast_at,
        "{raw}"
    );

    let snapshot = &steps[snapshot_at];
    assert_eq!(snapshot["secret"], serde_json::json!(true));
    let snap_cmd = snapshot["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        snap_cmd.contains("s3://demo-bucket/downloads/mac/appcast.xml"),
        "{snap_cmd}"
    );
    assert!(
        snap_cmd.contains("s3://demo-bucket/.deliver/macos-appcast/downloads/mac/appcast.prev.xml"),
        "{snap_cmd}"
    );
    assert!(snap_cmd.contains("NoSuchKey"), "{snap_cmd}");
    let snap_undo = snapshot["rollback"].as_str().expect("snapshot has no undo");
    assert!(
        snap_undo.contains("application/xml; charset=utf-8"),
        "{snap_undo}"
    );
    assert!(
        snap_undo.contains("public, max-age=60, must-revalidate"),
        "{snap_undo}"
    );

    let pub_step = &steps[artifacts_at];
    assert_eq!(pub_step["secret"], serde_json::json!(true));
    assert_eq!(pub_step["upload_lock"], serde_json::json!(true));
    let cmd = pub_step["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        cmd.contains("--endpoint-url 'https://example.r2.cloudflarestorage.com'"),
        "{cmd}"
    );
    assert!(cmd.contains("--region 'auto'"), "{cmd}");
    assert!(
        cmd.contains("--content-disposition 'attachment; filename=\"Demo-1.0.0.dmg\"'"),
        "{cmd}"
    );
    assert!(
        cmd.contains("s3://demo-bucket/downloads/mac/Demo-1.0.0.dmg"),
        "{cmd}"
    );
    assert!(
        cmd.contains("s3://demo-bucket/downloads/mac/Demo.dmg"),
        "{cmd}"
    );
    assert!(
        !cmd.contains("s3://demo-bucket/downloads/mac/appcast.xml"),
        "artifacts must upload before the feed: {cmd}"
    );

    let appcast_step = &steps[appcast_at];
    let appcast_cmd = appcast_step["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        appcast_cmd.contains("s3://demo-bucket/downloads/mac/appcast.xml"),
        "{appcast_cmd}"
    );
    let undo = appcast_step["rollback"]
        .as_str()
        .expect("appcast publish has no undo");
    assert!(undo.contains("aws s3 rm"), "{undo}");
    assert!(undo.contains("application/xml; charset=utf-8"), "{undo}");

    let out = run_in(&dir, &["rollback", "--dry-run"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !text.contains("nothing in this config is rollback-able"),
        "{text}"
    );

    // Private archive uploads to symbols/mac and verifies with head-object.
    let arch_step = find_step("s3://demo-bucket/symbols/mac");
    assert_eq!(arch_step["secret"], serde_json::json!(true));
    let verify_arch = find_step("verify private archive Demo-1.0.0.dSYM.tar.gz");
    let head_cmd = verify_arch["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        head_cmd.contains("aws s3api head-object --bucket 'demo-bucket' --key 'symbols/mac/Demo-1.0.0.dSYM.tar.gz'"),
        "{head_cmd}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_s3_archive_prefix_secret_marks_archive_steps_secret() {
    let dir = tmpdir("macos-s3-archive-secret");
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    std::fs::write(dir.join("notes/1.0.0.html"), "<p>notes</p>").unwrap();
    std::fs::write(
        dir.join(".env.deploy"),
        "ARCHIVE_PREFIX=private-symbols-never-print\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /var/universal/demo}
secrets:
  providers:
    - file: .env.deploy
  define:
    ARCHIVE_PREFIX: {}
services:
  macos:
    deployer: macos-app
    config:
      lane: release
      dmg: build/Demo-{version}.dmg
      appcast:
        url: https://downloads.example.md/mac/appcast.xml
        download_url_prefix: https://downloads.example.md/mac/
        notes: notes/{version}.html
        ed_key_keychain: demo-sparkle-private
      publish:
        s3:
          bucket: demo-bucket
          prefix: downloads/mac
          archive_prefix: "{secret:ARCHIVE_PREFIX}"
        archive:
          - build/Demo-{version}.dSYM.tar.gz
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "1.0.0");

    let out = run_in(&dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout);
    assert!(!raw.contains("private-symbols-never-print"), "{raw}");
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan[0]["steps"].as_array().unwrap();
    let archive = steps
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .contains("Demo-1.0.0.dSYM.tar.gz")
                && s["label"].as_str().unwrap_or("").starts_with("archive ")
        })
        .unwrap_or_else(|| panic!("missing archive step: {raw}"));
    assert_eq!(archive["secret"], serde_json::json!(true), "{raw}");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_app_rejects_s3_publish_without_bucket() {
    let dir = macos_repo("macos-s3-nobucket");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "        remote_subdir: downloads/mac\n",
        "        s3:\n          prefix: downloads/mac\n",
    );
    std::fs::write(&cfg, body).unwrap();
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("s3.bucket is required"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn files_and_hugo_deployers_publish_to_shared_s3_store() {
    let dir = tmpdir("files-hugo-s3");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("bundle.dmg"), "dmg").unwrap();
    std::fs::write(
        dir.join(".env.deploy"),
        "R2_KEY=key-123\nR2_SECRET=secret-xyz-never-print\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /var/universal/demo}
secrets:
  providers:
    - file: .env.deploy
  define:
    R2_KEY: {}
    R2_SECRET: {}
services:
  web:
    deployer: hugo
    config:
      source: site
      s3:
        bucket: demo-assets
        prefix: web
        endpoint: https://example.r2.cloudflarestorage.com
        access_key_id: "{secret:R2_KEY}"
        secret_access_key: "{secret:R2_SECRET}"
        delete: true
  panel:
    deployer: files
    config:
      build: npm run build
      build_dir: apps/panel
      src: apps/panel/dist
      s3:
        bucket: demo-assets
        prefix: panel
        endpoint: https://example.r2.cloudflarestorage.com
        access_key_id: "{secret:R2_KEY}"
        secret_access_key: "{secret:R2_SECRET}"
        cache_control: "public, max-age=300"
  installer:
    deployer: files
    config:
      src: bundle.dmg
      s3:
        bucket: demo-assets
        prefix: downloads/linux
        endpoint: https://example.r2.cloudflarestorage.com
        access_key_id: "{secret:R2_KEY}"
        secret_access_key: "{secret:R2_SECRET}"
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "1.0.0");

    let val = run_in(&dir, &["validate"]);
    assert!(
        val.status.success(),
        "{}",
        String::from_utf8_lossy(&val.stderr)
    );

    let out = run_in(&dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8_lossy(&out.stdout);
    assert!(!raw.contains("key-123"), "{raw}");
    assert!(!raw.contains("secret-xyz-never-print"), "{raw}");

    let plans: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let by_service = |name: &str| {
        plans
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["service"] == name)
            .unwrap()["steps"]
            .as_array()
            .unwrap()
            .clone()
    };

    // Hugo syncs site/public directly to s3://demo-assets/web with --delete, no tarball or SSH.
    let web_steps = by_service("web");
    assert!(!web_steps.iter().any(|s| s["kind"]["Ssh"].is_object()));
    let web_sync = web_steps
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .contains("s3://demo-assets/web")
        })
        .unwrap();
    let web_cmd = web_sync["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        web_cmd.contains("aws s3 sync 'site/public' 's3://demo-assets/web'"),
        "{web_cmd}"
    );
    assert!(web_cmd.contains("--delete"), "{web_cmd}");
    assert_eq!(web_sync["secret"], serde_json::json!(true));

    // Files (SPA build dir) runs build then syncs dist directly to s3://demo-assets/panel.
    let panel_steps = by_service("panel");
    assert!(!panel_steps.iter().any(|s| s["kind"]["Ssh"].is_object()));
    let panel_sync = panel_steps
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .contains("s3://demo-assets/panel")
        })
        .unwrap();
    let panel_cmd = panel_sync["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        panel_cmd.contains("aws s3 sync 'apps/panel/dist' 's3://demo-assets/panel'"),
        "{panel_cmd}"
    );
    assert!(
        panel_cmd.contains("--cache-control 'public, max-age=300'"),
        "{panel_cmd}"
    );

    // Files (single file) uploads with Content-Disposition: attachment.
    let inst_steps = by_service("installer");
    let inst_up = inst_steps
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .contains("s3://demo-assets/downloads/linux")
        })
        .unwrap();
    let inst_cmd = inst_up["kind"]["Command"]["command"].as_str().unwrap();
    assert!(
        inst_cmd.contains("aws s3 cp 'bundle.dmg' 's3://demo-assets/downloads/linux/bundle.dmg'"),
        "{inst_cmd}"
    );
    assert!(
        inst_cmd.contains("--content-disposition 'attachment; filename=\"bundle.dmg\"'"),
        "{inst_cmd}"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn macos_app_fails_fast_off_macos() {
    let dir = macos_repo("macos-wrong-os");
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("requires macOS"));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn validate_warns_not_fails_on_macos_app_off_macos() {
    let dir = macos_repo("macos-validate-wrong-os");
    let out = run_in(&dir, &["validate"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("! service 'macos':") && err.contains("requires macOS"),
        "{err}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("OK —"));
}

#[test]
fn named_service_overrides_enabled_false() {
    let dir = tmpdir("enabled-override");
    std::fs::write(dir.join("payload.txt"), "x").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /srv/demo}
services:
  ship:
    deployer: files
    enabled: false
    config: {src: payload.txt}
"#,
    )
    .unwrap();
    // Off by default…
    assert!(!String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).contains("scp"));
    // …but naming it explicitly is how you run it.
    assert!(
        String::from_utf8_lossy(&run_in(&dir, &["plan", "--service", "ship"]).stdout)
            .contains("scp")
    );
}

// --- macos_app: xcodebuild strategy -----------------------------------------

#[cfg(target_os = "macos")]
fn xcodebuild_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("notes")).unwrap();
    std::fs::write(dir.join("notes/1.0.0.html"), "<p>n</p>").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /var/universal/demo}
services:
  macos:
    deployer: macos-app
    config:
      strategy: xcodebuild
      xcodebuild:
        project: apps/macos/Demo.xcodeproj
        scheme: Demo
        team: TEAMID123
        identity: Developer ID Application
        export_options: .github/macos/ExportOptions.plist
        sign_embedded: [Contents/Resources/helper]
        notary_profile: demo-notary
        build_settings:
          EXTRA_SETTING: hello
      dmg: build/Demo-{version}.dmg
      appcast:
        url: https://demo.example.md/download/mac/appcast.xml
        notes: notes/{version}.html
        ed_key_keychain: demo-sparkle-private
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "1.0.0");
    dir
}

#[cfg(target_os = "macos")]
#[test]
fn xcodebuild_strategy_compiles_apple_toolchain_without_fastlane() {
    let dir = xcodebuild_repo("xcb-plan");
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);

    assert!(
        !text.contains("fastlane"),
        "no fastlane dependency (raw Apple toolchain): {text}"
    );
    for expected in [
        "xcodebuild archive",
        "-exportArchive",
        "codesign",
        "hdiutil create",
        "xcrun notarytool submit",
        "xcrun stapler staple",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    // Versions come from the deploy identity, not from the build.
    assert!(text.contains("MARKETING_VERSION='1.0.0'"), "{text}");
    assert!(text.contains("CURRENT_PROJECT_VERSION="), "{text}");
    assert!(text.contains("EXTRA_SETTING=\"hello\""), "{text}");
    assert!(text.contains("--keychain-profile demo-notary"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn xcodebuild_strategy_compiles_release_helpers_and_extra_artifacts() {
    let dir = xcodebuild_repo("xcb-release-helpers");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace(
            "        export_options: .github/macos/ExportOptions.plist\n",
            "        export_options: .github/macos/ExportOptions.plist\n        prebuild: scripts/prep.sh {version} {work}\n        symbols: '{work}/Demo-{version}.dSYM.tar.gz'\n        smoke_test_seconds: 5\n        resign_app: false\n",
        )
        .replace(
            "        url: https://demo.example.md/download/mac/appcast.xml\n",
            "        url: https://demo.example.md/download/mac/appcast.xml\n        download_url_prefix: https://demo.example.md/download/mac/\n",
        )
        .replace(
            "        ed_key_keychain: demo-sparkle-private\n",
            "        ed_key_keychain: demo-sparkle-private\n      publish:\n        extra: ['{work}/helper-{version}.dmg']\n        archive: ['{work}/Demo-{version}.dSYM.tar.gz']\n        archive_remote_subdir: .deliver/symbols\n",
        );
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    for expected in [
        "scripts/prep.sh 1.0.0",
        "archive dSYM",
        "Demo-1.0.0.dSYM.tar.gz",
        "smoke test Demo.app startup (5s)",
        "verify exported signature for Demo.app",
        "helper-1.0.0.dmg",
        "verify extra artifact helper-1.0.0.dmg is downloadable",
        "archive Demo-1.0.0.dSYM.tar.gz",
        ".deliver/symbols/Demo-1.0.0.dSYM.tar.gz",
        "verify private archive Demo-1.0.0.dSYM.tar.gz",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(
        !text.contains("sign + verify Demo.app"),
        "resign_app=false must preserve export signing: {text}"
    );
    assert!(
        !text.contains("verify extra artifact Demo-1.0.0.dSYM"),
        "private archives must not get public URL checks: {text}"
    );
    assert!(!text.contains("{version}"), "{text}");
    assert!(!text.contains("{work}"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn embedded_binaries_are_signed_before_the_outer_bundle() {
    // Notarization rejects the DMG if this order is wrong.
    let dir = xcodebuild_repo("xcb-order");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    let inner = text
        .find("sign embedded Contents/Resources/helper")
        .expect("no inner sign");
    let outer = text.find("sign + verify Demo.app").expect("no outer sign");
    let dmg = text.find("package Demo.dmg").expect("no dmg step");
    assert!(
        inner < outer,
        "embedded binary must be signed first: {text}"
    );
    assert!(
        outer < dmg,
        "bundle must be signed before packaging: {text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn xcodebuild_strategy_is_inferred_from_its_block() {
    let dir = xcodebuild_repo("xcb-infer");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("      strategy: xcodebuild\n", "");
    std::fs::write(&cfg, body).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("xcodebuild archive"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn unknown_strategy_is_rejected() {
    let dir = xcodebuild_repo("xcb-bad");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("strategy: xcodebuild", "strategy: carrier-pigeon");
    std::fs::write(&cfg, body).unwrap();
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown strategy"));
}

// --- cleanup, multi-host targets, pre/post ----------------------------------

#[test]
fn artifacts_are_cleaned_up_locally_and_on_the_target() {
    let dir = hugo_site_repo("cleanup-steps");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Intermediates live in the system temp dir, never in the repo.
    let tmp = std::env::temp_dir()
        .join("deliver")
        .to_string_lossy()
        .to_string();
    assert!(
        text.contains(&tmp),
        "artifacts should be under {tmp}: {text}"
    );
    assert!(
        !text.contains(" sample-web.tar.gz "),
        "no bare repo-root artifact: {text}"
    );
    // Both copies of the shipped archive are removed.
    assert!(text.contains("remove shipped"), "{text}");
    assert!(text.contains("remove local "), "{text}");
}

#[test]
fn cleanup_runs_after_the_real_steps_and_is_skipped_on_failure() {
    let dir = hugo_site_repo("cleanup-order");
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let last_real = text
        .rfind("activate release")
        .or_else(|| text.rfind("prune old"))
        .unwrap();
    let cleanup = text.find("cleanup: remove").expect("no cleanup phase");
    assert!(cleanup > last_real, "cleanup must come last: {text}");
}

#[test]
fn clean_command_removes_the_work_dir() {
    let dir = hugo_site_repo("clean-cmd");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("app: demo", "app: clean-test");
    std::fs::write(&cfg, body).unwrap();
    // `deliver clean` sweeps the app's scratch dir under the system temp dir.
    // Keep this test's app distinct because the suite runs in parallel.
    let scratch = std::env::temp_dir().join("deliver").join("clean-test");
    std::fs::create_dir_all(scratch.join("run-1")).unwrap();
    std::fs::write(scratch.join("run-1/leftover.tar.gz"), "x").unwrap();

    let out = run_in(&dir, &["clean"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!scratch.exists(), "scratch dir should be gone");
}

#[test]
fn a_target_can_have_several_hosts() {
    let dir = tmpdir("multi-host");
    std::fs::write(dir.join("payload.txt"), "x").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production:
    hosts: [web1.example.md, web2.example.md]
    dir: /srv/demo
    ssh: {user: deploy, port: 2222, key: /keys/id}
services:
  ship:
    deployer: files
    config: {src: payload.txt}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Planned once per host, each with its own destination.
    assert!(text.contains("deploy@web1.example.md:/srv/demo/"), "{text}");
    assert!(text.contains("deploy@web2.example.md:/srv/demo/"), "{text}");
    assert_eq!(text.matches("scp -C -p").count(), 2, "{text}");
    // ssh settings come from the ssh block.
    assert!(text.contains("-o Port=2222 -i /keys/id"), "{text}");
}

#[test]
fn host_and_hosts_together_is_an_error() {
    let dir = tmpdir("host-conflict");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: a.example.md, hosts: [b.example.md], dir: /srv/demo}
services:
  ship: {deployer: commands, config: {steps: [{ssh: "true"}]}}
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["validate"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not both"));
}

#[test]
fn legacy_top_level_user_and_port_still_work() {
    let dir = tmpdir("legacy-target");
    std::fs::write(dir.join("payload.txt"), "x").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, port: 2200, dir: /srv/demo}
services:
  ship:
    deployer: files
    config: {src: payload.txt}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("root@box.example.md:"), "{text}");
    assert!(text.contains("-o Port=2200"), "{text}");
}

#[test]
fn nginx_verify_and_reload_are_implicit() {
    let dir = nginx_repo(
        "nginx-implicit-verify",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      certbot:\n        email: ops@example.md\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // No verify block in the config, yet nginx is validated and reloaded.
    assert!(text.contains("verify: nginx -t, then reload"), "{text}");
    assert!(text.contains("systemctl reload nginx"), "{text}");
}

#[test]
fn certbot_setup_is_idempotent_and_expands_when_domains_change() {
    let dir = nginx_repo(
        "certbot-idempotent",
        TWO_CERT_VHOST,
        "      conf: nginx/site.conf\n      certbot:\n        email: ops@example.md\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Setup: install if missing, webroot, renewal hook, timer — all re-runnable.
    assert!(
        text.contains("certbot: ensure installed, webroot, renewal hook and timer"),
        "{text}"
    );
    assert!(text.contains("renewal-hooks/deploy"), "{text}");
    assert!(text.contains("certbot.timer"), "{text}");
    // Issue/expand decided by comparing the cert's SANs to the wanted domains.
    assert!(text.contains("already covers"), "{text}");
    assert!(text.contains("--expand"), "{text}");
    assert!(text.contains("--keep-until-expiring"), "{text}");
}

#[test]
fn pre_and_post_hooks_run_around_the_deployer() {
    let dir = tmpdir("pre-post");
    std::fs::write(dir.join("payload.txt"), "x").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  ship:
    deployer: files
    pre:
      - command: echo before-it
    post:
      - command: echo after-it
    config: {src: payload.txt}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    let pre = text.find("echo before-it").expect("no pre step");
    let ship = text.find("scp -C -p").expect("no deployer step");
    let post = text.find("echo after-it").expect("no post step");
    assert!(pre < ship && ship < post, "{text}");
}

#[test]
fn legacy_before_after_keys_still_work() {
    let dir = tmpdir("before-after");
    std::fs::write(dir.join("payload.txt"), "x").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  ship:
    deployer: files
    before: [{command: echo legacy-pre}]
    after: [{command: echo legacy-post}]
    config: {src: payload.txt}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("echo legacy-pre") && text.contains("echo legacy-post"),
        "{text}"
    );
}

// --- release tagging --------------------------------------------------------

fn git_repo_with_tagging(name: &str, tag_yaml: &str) -> std::path::PathBuf {
    let dir = hugo_site_repo(name);
    // A real repo, so tagging has something to point at.
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "t@example.com"],
        vec!["config", "user.name", "T"],
        vec!["add", "-A"],
        vec!["commit", "-qm", "init"],
    ] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
    }
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("app: demo", &format!("app: demo\n{tag_yaml}"));
    std::fs::write(&cfg, body).unwrap();
    dir
}

fn tag_exists(dir: &std::path::Path, name: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", name])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn tagging_is_off_unless_enabled() {
    let dir = git_repo_with_tagging("tag-off", "versioning:\n  from: commit-count");
    run_in(&dir, &["deploy", "--dry-run"]);
    assert!(
        !tag_exists(&dir, "v1"),
        "nothing should be tagged when disabled"
    );
}

#[test]
fn dry_run_never_tags() {
    let dir = git_repo_with_tagging(
        "tag-dryrun",
        "versioning:\n  from: commit-count\n  tag: {enabled: true}",
    );
    run_in(&dir, &["deploy", "--dry-run"]);
    assert!(!tag_exists(&dir, "v1"), "a dry run must not tag");
}

#[test]
fn tag_name_is_templated() {
    // Verified through config parsing + the plan path; the tag itself is only
    // written after a real (non-dry-run) deploy.
    let dir = git_repo_with_tagging(
        "tag-template",
        "versioning:\n  from: commit-count\n  tag: {enabled: true, name: 'release-{version}'}",
    );
    let out = run_in(&dir, &["validate"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn after_tag_steps_are_planned_but_not_run_by_a_dry_run() {
    let dir = local_deploy_repo("after-tag-dry-run");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "  tag: {enabled: true}",
        "  tag: {enabled: true}\n  after_tag:\n    - command: touch after-tag-marker",
    );
    std::fs::write(&cfg, body).unwrap();
    // A release is built from its commit, config included.
    commit_all(&dir, "add finalizer");

    let out = run_in(&dir, &["deploy", "--dry-run", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("after tag"), "{text}");
    assert!(text.contains("touch after-tag-marker"), "{text}");
    assert!(!dir.join("after-tag-marker").exists());
    assert!(!tag_exists(&dir, "v2.0.0"));
}

#[test]
fn after_tag_steps_run_only_after_the_tag_exists() {
    let dir = local_deploy_repo("after-tag-order");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "  tag: {enabled: true}",
        &format!(
            "  tag: {{enabled: true}}\n  after_tag:\n    - command: git rev-parse -q --verify refs/tags/v2.0.0 >/dev/null && touch {}",
            sh_path(&dir.join("after-tag-marker"))
        ),
    );
    std::fs::write(&cfg, body).unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-qm", "add finalizer"]] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
    }

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(tag_exists(&dir, "v2.0.0"));
    assert!(dir.join("after-tag-marker").exists(), "{text}");
}

#[test]
fn after_tag_requires_tagging() {
    let dir = hugo_site_repo("after-tag-needs-tag");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "app: demo",
        "app: demo\nversioning:\n  after_tag: [{command: true}]",
    );
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["validate"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("after_tag requires"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn after_tag_failure_leaves_the_tag_for_a_safe_retry() {
    let dir = local_deploy_repo("after-tag-failure");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "  tag: {enabled: true}",
        "  tag: {enabled: true}\n  after_tag:\n    - command: exit 1",
    );
    std::fs::write(&cfg, body).unwrap();
    for args in [
        vec!["add", "-A"],
        vec!["commit", "-qm", "add failing finalizer"],
    ] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
    }

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(tag_exists(&dir, "v2.0.0"));
    assert!(text.contains("safe retry"), "{text}");
}

#[test]
fn after_tag_json_outcome_includes_release_and_after_tag_steps() {
    for (name, after_cmd, want_ok) in [
        ("after-tag-json-pass", "echo after-tag-ok", true),
        ("after-tag-json-fail", "exit 1", false),
    ] {
        let dir = local_deploy_repo(name);
        git_init_tagged(&dir, "tmp");
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["tag", "-d", "tmp"])
            .output()
            .unwrap();
        let cfg = dir.join(".deliver.yml");
        let body = std::fs::read_to_string(&cfg).unwrap().replace(
            "  tag: {enabled: true}",
            &format!("  tag: {{enabled: true}}\n  after_tag:\n    - command: {after_cmd}"),
        );
        std::fs::write(&cfg, body).unwrap();
        for args in [vec!["add", "-A"], vec!["commit", "-qm", "add finalizer"]] {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(&args)
                .output()
                .unwrap();
        }

        let out = run_in(&dir, &["deploy", "--version", "2.0.0", "--json"]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.success(),
            want_ok,
            "stdout:\n{stdout}\nstderr:\n{stderr}"
        );

        let events: Vec<serde_json::Value> = stdout
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).expect("NDJSON line"))
            .collect();
        let finished: Vec<&serde_json::Value> = events
            .iter()
            .filter(|e| e["event"] == "step.finished")
            .collect();
        let outcome = events
            .iter()
            .find(|e| e["event"] == "deploy.outcome")
            .expect("deploy.outcome event");
        let steps = outcome["steps"].as_array().expect("outcome.steps array");

        assert_eq!(outcome["ok"], want_ok);
        assert!(
            steps.len() >= 2,
            "expected release + after-tag steps: {steps:?}"
        );
        assert_eq!(
            steps.len(),
            finished.len(),
            "outcome.steps must match all step.finished events"
        );
        assert!(
            steps.iter().any(|s| s["service"] == "after tag"),
            "missing after-tag step: {steps:?}"
        );
        assert!(
            steps.iter().any(|s| s["service"] != "after tag"),
            "missing release step: {steps:?}"
        );
        for (step, event) in steps.iter().zip(finished.iter()) {
            assert_eq!(step["ok"], event["ok"]);
            assert_eq!(step["duration_ms"], event["duration_ms"]);
            assert_eq!(step["elapsed"], event["elapsed"]);
            assert!(step["elapsed"].as_str().unwrap_or("").ends_with('s'));
        }
    }
}

#[test]
fn partial_deploy_does_not_include_after_tag_steps() {
    let dir = local_deploy_repo("after-tag-partial");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "  tag: {enabled: true}",
        "  tag: {enabled: true}\n  after_tag:\n    - command: echo publish-whole-release",
    );
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["plan", "--service", "ship", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("publish-whole-release"), "{text}");
}

#[test]
fn versioning_block_is_canonical_and_release_is_still_accepted() {
    for (key, name) in [("versioning", "vers-canonical"), ("release", "vers-legacy")] {
        let dir = hugo_site_repo(name);
        let cfg = dir.join(".deliver.yml");
        let body = std::fs::read_to_string(&cfg).unwrap().replace(
            "app: demo",
            &format!("app: demo\n{key}:\n  from: commit-count"),
        );
        std::fs::write(&cfg, body).unwrap();

        let err = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stderr).to_string();
        assert!(err.contains("(commit-count)"), "{key}: {err}");
    }
}

#[test]
fn versioning_from_is_an_alias_for_version_from() {
    let dir = hugo_site_repo("vers-from-alias");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("app: demo", "app: demo\nversioning:\n  from: commit-count");
    std::fs::write(&cfg, body).unwrap();

    let err = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stderr).to_string();
    assert!(err.contains("(commit-count)"), "{err}");
}

// --- release comes from a git tag -------------------------------------------

#[test]
fn deploy_uses_the_tag_on_head_without_prompting_when_yes() {
    let dir = hugo_site_repo("rel-tag-yes");
    git_init_tagged(&dir, "v3.1.4");
    let err = String::from_utf8_lossy(&run_in(&dir, &["deploy", "--dry-run", "--yes"]).stderr)
        .to_string();
    assert!(err.contains("release v3.1.4 (tag)"), "{err}");
}

#[test]
fn deploy_confirms_the_found_tag_and_cancels_on_no() {
    use std::io::Write;
    let dir = local_deploy_repo("rel-tag-confirm");
    git_init_tagged(&dir, "v3.1.4");

    let mut child = deliver()
        .current_dir(&dir)
        .args(["deploy"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"n\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("Deploy release v3.1.4"),
        "should confirm: {text}"
    );
    assert!(text.contains("canceled"), "{text}");
    assert!(out.status.success(), "declining is not an error");
}

/// A repo that deploys to this machine, so a real (non-dry-run) deploy needs no
/// network and no server.
fn local_deploy_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(dir.join("payload.txt"), "hi\n").unwrap();
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
versioning:
  tag: {{enabled: true}}
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {}}}
services:
  ship:
    deployer: files
    config: {{src: payload.txt}}
"#,
            dest.display()
        ),
    )
    .unwrap();
    dir
}

/// A deploy that reports success put the file where the target says. On
/// Windows the target `dir` is a `C:\…` path, and spliced into `sh` its
/// backslashes were read as escapes: `mkdir -p` and `cp` succeeded against a
/// mangled relative path inside the repo, and the deploy exited 0 with the
/// target untouched. Not gated to unix — Windows is the case it is for.
#[test]
fn a_local_files_deploy_puts_the_file_in_the_target_dir() {
    let dir = local_deploy_repo("local-lands");
    git_init_tagged(&dir, "v1.0.0");

    let out = run_in(&dir, &["deploy", "-y", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(dir.join("dest").join("payload.txt")).ok(),
        Some("hi\n".to_string()),
        "the deploy succeeded but the file is not in the target dir:\n{text}"
    );
}

#[test]
fn untagged_head_offers_to_create_a_tag() {
    use std::io::Write;
    let dir = local_deploy_repo("rel-create-tag");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let mut child = deliver()
        .current_dir(&dir)
        .args(["deploy"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"0.4.1\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("HEAD has no tag"),
        "should offer a version: {text}"
    );
    assert!(text.contains("tag:            v0.4.1 (created)"), "{text}");
    assert!(tag_exists(&dir, "v0.4.1"), "tag should exist on HEAD");
}

#[test]
fn untagged_head_with_no_input_explains_instead_of_hanging() {
    let dir = local_deploy_repo("rel-no-input");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["deploy"]); // stdin is /dev/null
    assert!(out.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("no release to deploy"), "{text}");
    assert!(
        text.contains("--version"),
        "should say how to proceed: {text}"
    );
}

/// With `--yes` nobody was asked, so nobody declined: an untagged HEAD is a
/// failed release guard. Exiting 0 let a CI job go green having shipped nothing.
#[test]
fn deploy_yes_on_an_untagged_head_fails_instead_of_passing() {
    let dir = local_deploy_repo("rel-yes-untagged");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["deploy", "-y"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("no release to deploy"), "{text}");
    assert!(text.contains("--version"), "{text}");
    assert!(
        !dir.join("dest/.deliver").exists(),
        "nothing may ship: {text}"
    );
}

/// A local `files` repo with one verify check, for `deliver verify`.
fn verify_repo(name: &str) -> std::path::PathBuf {
    let dir = local_deploy_repo(name);
    let config = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        config.replace(
            "    config: {src: payload.txt}\n",
            "    config: {src: payload.txt}\n    verify: [{remote_command: \"true\"}]\n",
        ),
    )
    .unwrap();
    dir
}

fn tags_on_head(dir: &std::path::Path) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["tag", "--points-at", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `verify` ships nothing, so it needs no release of its own. On an untagged
/// commit — a feature branch, a pull of untagged work — it refused with "tag
/// the commit" and ran none of the checks; it now checks what is live, and
/// the release it reports is the one the target's live symlink points at.
#[cfg(unix)]
#[test]
fn verify_on_an_untagged_head_checks_the_live_release() {
    let dir = tmpdir("verify-untagged");
    // Live is the *older* release, so the answer cannot come from HEAD or from
    // the newest history row.
    let root = deployed_fixture(&dir, Some("20260101-0900-aaa1111"));
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: readback
versioning:
  tag: {{enabled: true}}
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
    verify: [{{remote_command: "test -L {}/web"}}]
"#,
            root.display(),
            root.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["verify"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(!text.contains("no release to deploy"), "{text}");
    assert!(text.contains("Verifying"), "{text}");
    assert!(
        text.contains("live release:   v0.1.0 (read from the target)"),
        "{text}"
    );
    assert!(text.contains("verify complete"), "{text}");
    assert!(text.contains("release:        v0.1.0"), "{text}");
    // `tag.enabled` is on and the release is v0.1.0 — but verify shipped
    // nothing, so it must not tag HEAD with it.
    assert_eq!(tags_on_head(&dir), "", "{text}");
}

/// `verify` ran the post-success tag step like a deploy, so on a tagged HEAD
/// whose tag was never pushed, checking the live release pushed the tag — a
/// tag is supposed to mean "this shipped", and verify ships nothing.
#[test]
fn verify_never_creates_or_pushes_a_tag() {
    let dir = verify_repo("verify-no-push");
    let remote = tmpdir("verify-no-push-remote");
    let config = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        config.replace(
            "tag: {enabled: true}",
            "tag: {enabled: true, push: true, remote: origin}",
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    for args in [
        vec!["init", "-q", "--bare", remote.to_str().unwrap()],
        vec![
            "-C",
            dir.to_str().unwrap(),
            "remote",
            "add",
            "origin",
            remote.to_str().unwrap(),
        ],
    ] {
        std::process::Command::new("git")
            .args(&args)
            .output()
            .unwrap();
    }

    let out = run_in(&dir, &["verify"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(!text.contains("tag:"), "{text}");
    let pushed = std::process::Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["tag", "--list"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&pushed.stdout).trim(), "", "{text}");
}

/// With nothing recorded on the target (this `files` service keeps no release
/// layout) the checks still run; the release they see is HEAD's own, which is
/// `untagged` here.
#[test]
fn verify_with_nothing_recorded_runs_its_checks_as_untagged() {
    let dir = verify_repo("verify-unrecorded");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["verify"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("Verifying"), "{text}");
    assert!(
        text.contains("none recorded on the target — checking as untagged"),
        "{text}"
    );
    assert_eq!(tags_on_head(&dir), "", "{text}");
}

/// `contains:` and `remote_file:` hand their text and path to the shell as
/// they are written. Spliced into single quotes by hand, an apostrophe ended
/// the quoting: a good release whose page says "it's live" failed its check
/// and was unwound, and text starting with `-` was read as a grep flag.
#[cfg(unix)]
#[test]
fn verify_checks_take_quotes_and_dashes_in_their_text_literally() {
    let dir = verify_repo("verify-quoting");
    std::fs::write(
        dir.join("dest/it's here.txt"),
        "status: it's live\n--ready\n",
    )
    .unwrap();
    let config = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        config.replace(
            "verify: [{remote_command: \"true\"}]",
            "verify:\n      - remote_file: \"it's here.txt\"\n      - contains: {remote_file: \"it's here.txt\", text: \"it's live\"}\n      - contains: {remote_file: \"it's here.txt\", text: \"--ready\"}",
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");

    let out = run_in(&dir, &["verify"]);
    let text = output_text(&out);
    assert_eq!(out.status.code(), Some(0), "{text}");

    // And a text that is not there still fails.
    let config = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        config.replace("text: \"it's live\"", "text: \"it's down\""),
    )
    .unwrap();
    let out = run_in(&dir, &["verify"]);
    assert_eq!(out.status.code(), Some(1), "{}", output_text(&out));
}

/// A failing check still fails `verify` on an untagged commit — running the
/// checks is the point, not reporting success.
#[test]
fn verify_on_an_untagged_head_still_fails_a_failing_check() {
    let dir = verify_repo("verify-untagged-fails");
    let config = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        config.replace("remote_command: \"true\"", "remote_command: \"false\""),
    )
    .unwrap();
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["verify"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("Verifying"), "{text}");
}

#[test]
fn version_flag_creates_the_tag_without_prompting() {
    let dir = local_deploy_repo("rel-version-flag");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(tag_exists(&dir, "v2.0.0"), "expected v2.0.0 to be created");
}

#[test]
fn failed_deploy_does_not_create_a_release_tag() {
    let dir = local_deploy_repo("rel-failed-no-tag");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("deployer: files", "deployer: commands")
        .replace(
            "config: {src: payload.txt}",
            "config: {steps: [{command: 'exit 1'}]}",
        );
    std::fs::write(&cfg, body).unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-qm", "make deploy fail"]] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
    }

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        !tag_exists(&dir, "v2.0.0"),
        "failed deploy must not leave a release tag"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn untagged_mac_release_is_a_runtime_guard_not_a_plan_failure() {
    // Enabling macos-app by default must not break `plan` on an untagged commit.
    let dir = macos_repo("macos-untagged");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "1.0.0"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "plan must still work: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("guard: HEAD must be tagged"), "{text}");
    assert!(
        !text.contains("xcodebuild archive"),
        "nothing to build without a release: {text}"
    );
}

// --- version bump menu ------------------------------------------------------

fn deploy_with_input(dir: &std::path::Path, input: &str) -> String {
    use std::io::Write;
    let mut child = deliver()
        .current_dir(dir)
        .args(["deploy"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A local-deploy repo whose history already has `previous` tagged, with an
/// untagged commit on top.
fn repo_with_previous_release(name: &str, previous: &str) -> std::path::PathBuf {
    let dir = local_deploy_repo(name);
    git_init_tagged(&dir, previous);
    std::fs::write(dir.join("payload.txt"), "changed\n").unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-qm", "next"]] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
    }
    dir
}

#[test]
fn offers_patch_minor_major_off_the_previous_release() {
    let dir = repo_with_previous_release("bump-menu", "v1.4.9");
    let text = deploy_with_input(&dir, "\n"); // blank cancels, but the menu shows

    assert!(text.contains("Previous release: v1.4.9"), "{text}");
    assert!(text.contains("patch") && text.contains("v1.4.10"), "{text}");
    assert!(text.contains("minor") && text.contains("v1.5.0"), "{text}");
    assert!(text.contains("major") && text.contains("v2.0.0"), "{text}");
    assert!(text.contains("custom"), "{text}");
}

#[test]
fn choosing_minor_tags_the_bumped_version() {
    let dir = repo_with_previous_release("bump-minor", "v1.4.9");
    deploy_with_input(&dir, "2\n");
    assert!(tag_exists(&dir, "v1.5.0"), "expected v1.5.0 to be created");
}

#[test]
fn choosing_patch_is_the_first_option() {
    let dir = repo_with_previous_release("bump-patch", "v0.4.0");
    deploy_with_input(&dir, "1\n");
    assert!(tag_exists(&dir, "v0.4.1"), "expected v0.4.1");
}

#[test]
fn a_typed_version_is_accepted_directly() {
    let dir = repo_with_previous_release("bump-typed", "v1.0.0");
    deploy_with_input(&dir, "3.2.1\n");
    assert!(tag_exists(&dir, "v3.2.1"), "typing a version should work");
}

#[test]
fn tag_prefix_convention_is_preserved() {
    // Repo tags without a leading v — new tags should match.
    let dir = repo_with_previous_release("bump-noprefix", "2.0.0");
    deploy_with_input(&dir, "1\n");
    assert!(tag_exists(&dir, "2.0.1"), "expected unprefixed 2.0.1");
    assert!(!tag_exists(&dir, "v2.0.1"), "should not invent a v prefix");
}

#[test]
fn first_release_is_offered_when_there_are_no_tags() {
    let dir = local_deploy_repo("bump-first");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let text = deploy_with_input(&dir, "1\n");
    assert!(text.contains("no previous releases"), "{text}");
    assert!(tag_exists(&dir, "v0.1.0"), "{text}");
}

// --- secrets ----------------------------------------------------------------

fn secrets_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(dir.join("payload.txt"), "x").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production:
    host: box.example.md
    dir: /srv/demo
    ssh: {key: /definitely/not/here.pem}
services:
  macos:
    deployer: macos-app
    config:
      strategy: xcodebuild
      xcodebuild:
        project: a.xcodeproj
        scheme: Demo
        export_options: e.plist
        notary_profile: demo-notary
        build_settings:
          PUBLIC_KEY: $(security find-generic-password -w -s demo-sparkle-public -a release)
      dmg: "{work}/Demo-{version}.dmg"
      appcast:
        url: https://demo.example.md/appcast.xml
        ed_key_keychain: demo-sparkle-private
"#,
    )
    .unwrap();
    dir
}

#[test]
fn secrets_are_derived_from_the_config() {
    let dir = secrets_repo("secrets-derive");
    let out = run_in(&dir, &["secrets"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Every secret-bearing reference in the config is found, including the one
    // buried in a build setting's shell fragment.
    assert!(text.contains("demo-sparkle-private"), "{text}");
    assert!(text.contains("demo-sparkle-public"), "{text}");
    assert!(text.contains("demo-notary"), "{text}");
    assert!(text.contains("/definitely/not/here.pem"), "{text}");
    // Each says where it's used and how to fix it.
    assert!(
        text.contains("used by services.macos.appcast.ed_key_keychain"),
        "{text}"
    );
    assert!(
        text.contains("deliver secrets set demo-sparkle-private"),
        "{text}"
    );
    assert!(
        text.contains("xcrun notarytool store-credentials demo-notary"),
        "{text}"
    );
    // Missing secrets are an error, not a warning.
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn secrets_never_print_values() {
    let dir = secrets_repo("secrets-quiet");
    let out = run_in(&dir, &["secrets"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // The check must not shell out with -w (which would read the secret).
    assert!(!text.contains("-w "), "{text}");
}

#[test]
fn preflight_fails_when_a_secret_is_missing() {
    // The point: fail in a second, not ten minutes into a notarized build.
    let dir = secrets_repo("secrets-preflight");
    let out = run_in(&dir, &["preflight"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains("demo-sparkle-private") || text.contains("not found"),
        "{text}"
    );
}

#[test]
fn a_config_with_no_secrets_says_so() {
    let dir = local_deploy_repo("secrets-none");
    let out = run_in(&dir, &["secrets"]);
    assert!(out.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("needs no secrets"), "{text}");
}

#[test]
fn secrets_are_checked_before_anything_is_tagged() {
    // A missing secret must stop the run *before* the version prompt, because
    // resolving a release can create a git tag — and tagging a commit for a
    // deploy that cannot succeed leaves a false record in history.
    let dir = secrets_repo("secrets-first");
    git_init_tagged(&dir, "tmp");
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-d", "tmp"])
        .output()
        .unwrap();

    let out = run_in(&dir, &["deploy"]);
    assert_eq!(out.status.code(), Some(2));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let secrets_at = text.find("▸ Secrets").expect("no secrets phase");
    assert!(
        text.contains("nothing was tagged, built, or changed"),
        "{text}"
    );
    // Versioning must not have run at all.
    if let Some(v) = text.find("▸ Versioning") {
        assert!(secrets_at < v, "secrets must come first: {text}");
    }
    // And no tag was created.
    let tags = std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["tag", "-l"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&tags.stdout).trim().is_empty(),
        "no tag should exist"
    );
}

// --- docker-compose ---------------------------------------------------------

fn compose_repo(name: &str, extra: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo:latest}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("docker-compose.prod.yml"),
        "services: {app: {restart: always}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".env.deploy"),
        "DB_PASSWORD=from-file\nAPI_KEY=file-key\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: production}}
targets:
  production: {{host: box.example.md, dir: /var/universal/demo}}
secrets:
  providers:
    - env
    - file: .env.deploy
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml, docker-compose.prod.yml]
      project: demo
{extra}
"#
        ),
    )
    .unwrap();
    dir
}

const COMPOSE_ENV: &str = r#"      env_file:
        path: .env
        literals: {ENVIRONMENT: production}
        from_secrets: [DB_PASSWORD, API_KEY]
"#;

fn have_compose() -> bool {
    Command::new("docker")
        .args(["compose", "version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn a_compose_file_that_does_not_validate_stops_the_deploy_at_preflight() {
    // It used to get as far as `start services`, after the live config was
    // overwritten — and that step's undo re-ran the same broken file.
    // Use ssh-layers here so this test only depends on docker/ssh/tar (which
    // are present on Windows CI runners where rsync is not installed).
    let dir = compose_repo(
        "compose-invalid",
        &format!("{COMPOSE_ENV}      image: {{transport: ssh-layers}}\n"),
    );
    std::fs::write(
        dir.join("docker-compose.prod.yml"),
        "services: {app: {restrat: always}}\n",
    )
    .unwrap();
    let out = run_in(&dir, &["deploy", "--dry-run", "-y", "--version", "1.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !have_compose() {
        // CI's macOS runners have no Docker: say so, and do not block.
        assert!(
            text.contains("Compose project not validated: `docker compose` is not installed"),
            "{text}"
        );
        return;
    }
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains("app: docker compose config rejects the project"),
        "{text}"
    );
    assert!(text.contains("docker-compose.prod.yml"), "{text}");
    assert!(text.contains("restrat"), "{text}");
    assert!(!text.contains("▸ Shipping"), "{text}");

    // The service reads `env_file: .env`, which a clean checkout lacks: the
    // check renders it, so a good project validates.
    std::fs::write(
        dir.join("docker-compose.prod.yml"),
        "services: {app: {restart: always, env_file: .env}}\n",
    )
    .unwrap();
    let out = run_in(&dir, &["deploy", "--dry-run", "-y", "--version", "1.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("app: Compose project validates"), "{text}");
    assert!(
        !text.contains("file-key"),
        "no secret value is printed: {text}"
    );
}

#[test]
fn compose_ships_the_image_as_a_tarball_by_default() {
    let dir = compose_repo("compose-tarball", "");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("docker build --platform linux/amd64"),
        "{text}"
    );
    assert!(text.contains("docker save"), "{text}");
    assert!(text.contains("docker load -i"), "{text}");
    assert!(
        !text.contains("docker push"),
        "tarball is the default: {text}"
    );
    // The shipped archive is removed from the target afterwards.
    assert!(text.contains("remove the shipped image tarball"), "{text}");
}

#[test]
fn compose_can_use_a_registry_instead() {
    let dir = compose_repo(
        "compose-registry",
        "      image: {tag: 'demo:latest', transport: registry, registry: ghcr.io/acme}\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("docker push ghcr.io/acme/demo:latest"),
        "{text}"
    );
    assert!(
        text.contains("docker pull ghcr.io/acme/demo:latest"),
        "{text}"
    );
    assert!(!text.contains("docker save"), "{text}");
}

#[test]
fn compose_can_use_ssh_layers_transport_without_tarball_or_registry() {
    let dir = compose_repo(
        "compose-ssh-layers",
        "      image: {tag: 'demo:latest', transport: ssh-layers, extra_tags: ['{sha}']}\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("ship image layers →"), "{text}");
    assert!(text.contains("[ssh-layers]"), "{text}");
    assert!(text.contains("ssh-layers pull (demo:latest,"), "{text}");
    assert!(!text.contains("docker save"), "{text}");
    assert!(!text.contains("docker load -i"), "{text}");
    assert!(!text.contains("docker push"), "{text}");
    // Rollback tag is still marked before the new image overwrites `:latest`.
    let mark = text
        .find("mark the current image as rollback")
        .expect("missing rollback mark");
    let ship = text.find("ship image layers →").expect("missing ship step");
    assert!(mark < ship, "{text}");
}

#[test]
fn compose_tarball_ship_uses_resumable_uncompressed_rsync_with_part_rename() {
    let dir = compose_repo("compose-tarball-resumable-rsync", "");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Image tarball is saved deterministically (`gzip -n`) so re-runs resume cleanly.
    assert!(text.contains("| gzip -n >"), "{text}");
    // Image tarball ships via resumable rsync to a `.part` temp file, then renames to the final path.
    let tar_line = text
        .lines()
        .find(|line| line.contains("demo-image.tar.gz") && line.contains("rsync "))
        .expect("missing rsync line for image tarball");
    assert!(
        tar_line.contains("rsync --partial --inplace -p "),
        "{tar_line}"
    );
    assert!(tar_line.contains("demo-image.tar.gz.part → "), "{tar_line}");
    assert!(!tar_line.contains(" -C"), "{tar_line}");
    assert!(!tar_line.contains(" -z"), "{tar_line}");
    assert!(!tar_line.contains("--compress"), "{tar_line}");
    // Uncompressed compose files still use `scp -C -p`.
    let yml_line = text
        .lines()
        .find(|line| line.contains("docker-compose.yml") && line.contains("scp "))
        .expect("missing scp line for docker-compose.yml");
    assert!(yml_line.contains("scp -C -p "), "{yml_line}");
}

#[test]
fn compose_files_are_shipped_unmodified_and_used_in_order() {
    let dir = compose_repo("compose-files", "");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("ship docker-compose.yml"), "{text}");
    assert!(text.contains("ship docker-compose.prod.yml"), "{text}");
    // Both files, in order, on every compose invocation.
    assert!(
        text.contains("-f docker-compose.yml -f docker-compose.prod.yml -p demo"),
        "{text}"
    );
}

#[test]
fn env_is_rendered_from_the_provider_chain_without_leaking_values() {
    let dir = compose_repo("compose-env", COMPOSE_ENV);
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).to_string();

    // The step exists and reports a line count, never contents.
    assert!(text.contains("render .env"), "{text}");
    assert!(text.contains("contents hidden"), "{text}");
    // Values resolved from the dotenv provider must not appear anywhere.
    assert!(
        !text.contains("from-file"),
        "secret leaked into the plan: {text}"
    );
    assert!(
        !text.contains("file-key"),
        "secret leaked into the plan: {text}"
    );
    // Shipped with restrictive permissions.
    assert!(text.contains("chmod 600"), "{text}");
}

#[test]
fn env_values_never_reach_json_output_either() {
    let dir = compose_repo("compose-env-json", COMPOSE_ENV);
    let out = run_in(&dir, &["plan", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    serde_json::from_str::<serde_json::Value>(&text).expect("valid JSON");
    assert!(
        !text.contains("from-file"),
        "secret leaked into JSON: {text}"
    );
}

#[test]
fn a_missing_secret_names_it_and_the_chain_searched() {
    let dir = compose_repo(
        "compose-missing",
        "      env_file:\n        path: .env\n        from_secrets: [DB_PASSWORD, NOT_ANYWHERE]\n",
    );
    let out = run_in(&dir, &["plan"]);
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("NOT_ANYWHERE"), "{err}");
    assert!(
        err.contains("env → file .env.deploy"),
        "should name the chain: {err}"
    );
    assert!(
        !err.contains("from-file"),
        "must not echo values it did find: {err}"
    );
}

#[test]
fn backups_run_before_services_are_replaced() {
    let dir = compose_repo(
        "compose-backup",
        "      backup:\n        database: {service: db, user: demo, name: demo}\n        volumes: [demo_media]\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    let db = text.find("back up database").expect("no db backup");
    let vol = text
        .find("back up volume demo_media")
        .expect("no volume backup");
    let up = text.find("start services").expect("no up step");
    assert!(
        db < up && vol < up,
        "backups must precede replacement: {text}"
    );
    assert!(text.contains("pg_dump"), "{text}");
    assert!(
        text.contains("compose.yml -f docker-compose.prod.yml -p demo ps -q db"),
        "{text}"
    );
    assert!(
        !text.contains("docker ps -q --filter name="),
        "backup must not guess Compose container names: {text}"
    );
}

#[test]
fn a_failed_start_can_roll_back_to_the_previous_image() {
    let dir = compose_repo("compose-rollback", "");
    let out = run_in(&dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan[0]["steps"].as_array().unwrap();
    let step_index = |label| {
        steps
            .iter()
            .position(|step| step["label"] == label)
            .unwrap_or_else(|| panic!("no {label} step"))
    };
    let mark = step_index("mark the current image as rollback");
    let load = step_index("load image on the target");
    let start = step_index("start services");
    assert!(
        mark < load && load < start,
        "outgoing image must be tagged before the new image replaces it"
    );
    let rollback = steps[start]["rollback"]
        .as_str()
        .expect("start step has no rollback");
    assert!(rollback.contains("demo:rollback"), "{rollback}");
}

/// A three-image project shaped like a real api/web/exporter split.
fn three_image_repo(name: &str, primary_extra: &str) -> std::path::PathBuf {
    compose_repo(
        name,
        &format!(
            "      images:\n        - {{tag: 'demo-api:latest'{primary_extra}}}\n        - {{tag: 'demo-web:latest'}}\n        - {{tag: 'demo-exporter:latest'}}\n"
        ),
    )
}

fn plan_steps(dir: &std::path::Path) -> Vec<serde_json::Value> {
    let out = run_in(dir, &["plan", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    plan[0]["steps"].as_array().unwrap().clone()
}

fn ssh_command(step: &serde_json::Value) -> &str {
    step["kind"]["Ssh"]["command"].as_str().unwrap_or("")
}

#[test]
fn every_image_of_a_multi_image_project_is_marked_and_restored_together() {
    let steps = plan_steps(&three_image_repo("compose-multi-rollback", ""));
    let label = "mark the current images as rollback (demo-api, demo-web, demo-exporter)";
    let mark = steps
        .iter()
        .position(|s| s["label"] == label)
        .unwrap_or_else(|| panic!("no `{label}` step"));
    let load = steps
        .iter()
        .position(|s| s["label"] == "load image on the target")
        .expect("no load step");
    assert!(
        mark < load,
        "images must be marked before the load replaces them"
    );
    let marked = ssh_command(&steps[mark]);
    for name in ["demo-api", "demo-web", "demo-exporter"] {
        assert!(
            marked.contains(&format!("docker tag {name}:latest {name}:rollback")),
            "{name} is not marked: {marked}"
        );
    }

    let start = steps
        .iter()
        .find(|s| s["label"] == "start services")
        .expect("no start step");
    let undo = start["rollback"].as_str().expect("start has no undo");
    for name in ["demo-api", "demo-web", "demo-exporter"] {
        assert!(
            undo.contains(&format!("docker tag {name}:rollback {name}:latest")),
            "{name} is not restored: {undo}"
        );
    }
    // A missing `:rollback` refuses by name rather than bringing up a mix.
    assert!(
        undo.contains("for i in demo-api demo-web demo-exporter"),
        "{undo}"
    );
    assert!(
        undo.contains("no rollback image recorded for:$MISSING"),
        "{undo}"
    );
    assert!(
        undo.find("MISSING=").unwrap() < undo.find("docker tag demo-api:rollback").unwrap(),
        "every image must be checked before any is re-tagged: {undo}"
    );
    assert!(
        undo.contains("rolled back to the previous images (demo-api, demo-web, demo-exporter)"),
        "{undo}"
    );
}

#[test]
fn a_registry_transport_pulls_every_image_it_pushed() {
    let steps = plan_steps(&three_image_repo(
        "compose-multi-registry",
        ", transport: registry, registry: ghcr.io/acme",
    ));
    let pull = steps
        .iter()
        .find(|s| s["label"] == "pull 3 image(s) on the target")
        .expect("no pull step for every image");
    let cmd = ssh_command(pull);
    assert_eq!(cmd.matches("docker pull").count(), 3, "{cmd}");
    for name in ["demo-api", "demo-web", "demo-exporter"] {
        assert!(
            cmd.contains(&format!(
                "docker pull ghcr.io/acme/{name}:latest && sudo docker tag ghcr.io/acme/{name}:latest {name}:latest"
            )),
            "{name} is never pulled: {cmd}"
        );
    }
}

#[test]
fn a_single_image_keeps_its_single_rollback() {
    let steps = plan_steps(&compose_repo(
        "compose-single-rollback",
        "      image: {tag: 'demo:latest', transport: registry, registry: ghcr.io/acme}\n",
    ));
    let labels: Vec<&str> = steps.iter().filter_map(|s| s["label"].as_str()).collect();
    assert!(
        labels.contains(&"mark the current image as rollback"),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"pull ghcr.io/acme/demo:latest on the target"),
        "{labels:?}"
    );
    let start = steps
        .iter()
        .find(|s| s["label"] == "start services")
        .unwrap();
    let undo = start["rollback"].as_str().unwrap();
    assert!(
        undo.contains("rolled back to the previous image'"),
        "{undo}"
    );
    assert!(!undo.contains("MISSING"), "{undo}");
}

#[test]
fn a_local_target_marks_the_rollback_image_before_building_over_it() {
    // `method: local` builds on the target's own daemon: the build itself
    // moves `:latest`, so a mark placed before the load would tag the new image.
    let dir = tmpdir("compose-local-mark");
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo:latest}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: box}
targets:
  box: {host: localhost, method: local, sudo: false, dir: /srv/demo}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      project: demo
      images:
        - {tag: 'demo-api:latest'}
        - {tag: 'demo-web:latest'}
"#,
    )
    .unwrap();
    let steps = plan_steps(&dir);
    let labels: Vec<&str> = steps.iter().filter_map(|s| s["label"].as_str()).collect();
    let mark = labels
        .iter()
        .position(|l| l.starts_with("mark the current images as rollback"))
        .unwrap_or_else(|| panic!("no mark step: {labels:?}"));
    let build = labels
        .iter()
        .position(|l| l.starts_with("build "))
        .unwrap_or_else(|| panic!("no build step: {labels:?}"));
    assert!(mark < build, "mark must precede the build: {labels:?}");
    assert_eq!(
        labels.iter().filter(|l| l.starts_with("mark ")).count(),
        1,
        "marked twice: {labels:?}"
    );
}

// --- secrets.define ---------------------------------------------------------

fn declared_repo(name: &str, define: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo}}\n",
    )
    .unwrap();
    std::fs::write(dir.join(".env.deploy"), "DB_PASSWORD=from-file\nOTHER=o\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: production}}
targets:
  production: {{host: box.example.md, dir: /srv/demo}}
secrets:
  providers: [env, {{file: .env.deploy}}]
  define:
{define}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      env_file: {{path: .env}}
"#
        ),
    )
    .unwrap();
    dir
}

#[test]
fn declared_secrets_are_used_without_repeating_them_per_service() {
    let dir = declared_repo("declare-list", "    - DB_PASSWORD\n    - OTHER\n");
    let out = run_in(&dir, &["plan"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // Both declared names land in the rendered env, with no `from_secrets` list.
    assert!(text.contains("render .env (2 lines)"), "{text}");
    assert!(!text.contains("from-file"), "no value leakage: {text}");
}

#[test]
fn secrets_command_reports_where_each_declared_secret_came_from() {
    let dir = declared_repo("declare-report", "    - DB_PASSWORD\n    - MISSING_ONE\n");
    let out = run_in(&dir, &["secrets"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("DB_PASSWORD — found in file .env.deploy"),
        "{text}"
    );
    assert!(
        text.contains("MISSING_ONE — not found in any provider"),
        "{text}"
    );
    assert!(
        !text.contains("from-file"),
        "reports the provider, never the value: {text}"
    );
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn a_secret_can_override_the_chain_with_its_own_source() {
    let dir = declared_repo("declare-override", "    DB_PASSWORD: {file: .env.other}\n");
    std::fs::write(dir.join(".env.other"), "DB_PASSWORD=from-other\n").unwrap();
    let out = run_in(&dir, &["secrets"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Its own source wins over the default chain, which also has DB_PASSWORD.
    assert!(
        text.contains("DB_PASSWORD — found in file .env.other"),
        "{text}"
    );
}

#[test]
fn optional_secrets_may_be_absent() {
    let dir = declared_repo(
        "declare-optional",
        "    DB_PASSWORD: {}\n    NICE_TO_HAVE: {required: false}\n",
    );
    let out = run_in(&dir, &["secrets"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("NICE_TO_HAVE — not set (optional)"), "{text}");
    assert!(
        out.status.success(),
        "an absent optional secret is not a failure: {text}"
    );
    // And it simply doesn't appear in the rendered env.
    let plan = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(plan.contains("render .env (1 lines)"), "{plan}");
}

#[test]
fn declared_secrets_gate_the_startup_phase() {
    let dir = declared_repo("declare-gate", "    - DB_PASSWORD\n    - MISSING_ONE\n");
    let out = run_in(&dir, &["deploy"]);
    assert_eq!(out.status.code(), Some(2));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("1/2 declared secret(s) resolved"), "{text}");
    assert!(
        text.contains("nothing was tagged, built, or changed"),
        "{text}"
    );
}

#[test]
fn infra_and_release_commands_run_in_the_right_order() {
    // Migrations need a live database, and must land before new app containers
    // start serving with the new code.
    let dir = compose_repo(
        "compose-release",
        "      infra:\n        services: [db, redis]\n        wait: {service: db, command: pg_isready}\n\
         \n      release:\n        service: app\n        commands: ['python manage.py migrate --noinput']\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    let infra = text
        .find("start infrastructure (db, redis)")
        .expect("no infra step");
    let wait = text.find("wait for db").expect("no wait step");
    let migrate = text
        .find("release: python manage.py migrate")
        .expect("no migrate step");
    let up = text.find("start services").expect("no up step");
    assert!(infra < wait, "{text}");
    assert!(wait < migrate, "wait for the db before migrating: {text}");
    assert!(migrate < up, "migrate before serving new code: {text}");
    assert!(
        text.contains("run --rm app python manage.py migrate"),
        "{text}"
    );
}

// --- serving from the target directory itself -------------------------------

#[test]
fn a_site_can_be_served_from_the_target_directory_itself() {
    // When nginx's root can't be repointed, the served path becomes the symlink.
    let dir = tmpdir("release-root-served");
    std::fs::create_dir_all(dir.join("content")).unwrap();
    std::fs::write(dir.join("hugo.toml"), "baseURL = 'https://x/'\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: site
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /var/www/site}
services:
  web:
    deployer: hugo
    config:
      source: .
      remote_subdir: "."
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    // Releases go in a sibling, never under the web root — otherwise every old
    // release would be downloadable, and the incoming tarball would land inside
    // the live site.
    assert!(text.contains("/var/www/site.releases"), "{text}");
    assert!(!text.contains("/var/www/site/releases"), "{text}");
    // The served path itself is what gets swapped.
    assert!(
        text.contains("mv -Tf /var/www/site.new /var/www/site"),
        "{text}"
    );
    // A pre-existing directory is migrated, not deleted.
    assert!(text.contains("premigrate-"), "{text}");
    assert!(
        text.contains("PREV=/var/www/site.releases/premigrate-"),
        "the migrated directory must become the rollback target: {text}"
    );
    assert!(
        text.contains("mv /var/www/site \"$PREV\""),
        "the migration and rollback marker must name the same path: {text}"
    );
    assert!(text.contains("tar -xzf"), "extract on the server: {text}");
}

#[test]
fn a_nested_served_path_keeps_releases_under_the_target_dir() {
    let dir = tmpdir("release-nested");
    std::fs::create_dir_all(dir.join("content")).unwrap();
    std::fs::write(dir.join("hugo.toml"), "baseURL = 'https://x/'\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: site
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /var/www/site}
services:
  web:
    deployer: hugo
    config:
      source: .
      remote_subdir: apps/website/public
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("/var/www/site/releases/"), "{text}");
    assert!(text.contains("/var/www/site/apps/website/public"), "{text}");
}

#[test]
fn several_images_build_separately_and_ship_in_one_archive() {
    let dir = tmpdir("compose-multi-image");
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {api: {image: demo-api}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      project: demo
      images:
        - {tag: 'demo-api:latest', context: ., dockerfile: services/api/Dockerfile}
        - {tag: 'demo-web:latest', context: ., dockerfile: services/web/Dockerfile}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    assert!(text.contains("build demo-api:latest"), "{text}");
    assert!(text.contains("build demo-web:latest"), "{text}");
    assert!(
        text.contains("-f services/web/Dockerfile"),
        "per-image dockerfile: {text}"
    );
    // One archive, one transfer, one load — not three of each.
    assert_eq!(text.matches("docker save").count(), 1, "{text}");
    assert!(
        text.contains("docker save demo-api:latest demo-web:latest"),
        "{text}"
    );
    assert_eq!(text.matches("docker load -i").count(), 1, "{text}");
}

#[test]
fn single_image_build_uses_its_dockerfile() {
    let dir = compose_repo(
        "compose-single-dockerfile",
        "      image:\n        tag: demo:latest\n        context: .\n        dockerfile: apps/server/Dockerfile\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("docker build --platform linux/amd64 -f apps/server/Dockerfile"),
        "single-image dockerfile: {text}"
    );
}

#[test]
fn scp_keeps_dash_p_for_mode_and_spells_the_port_differently() {
    let dir = login_repo(
        "scp-port",
        "    host: box.example.md\n    user: deploy\n    port: 2222\n    dir: /srv/demo\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // ssh's `-p <port>` is scp's `-o Port=`; scp's own `-p` preserves mode, which
    // is what keeps a 0600 .env at 0600 in flight. Passing ssh's form through
    // unchanged would silently turn the port into a permission flag.
    assert!(text.contains("scp -C -p -o Port=2222"), "{text}");
    assert!(
        !text.contains("-p 2222"),
        "port must not survive as scp's -p: {text}"
    );
}

#[test]
fn an_nginx_conf_directory_ships_recursively() {
    let dir = nginx_repo(
        "nginx-scp-dir",
        "server {\n    listen 80;\n    server_name demo.example.md;\n}\n",
        "      conf: nginx/site.conf\n      ssl: false\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("scp -C -p -r "),
        "a directory needs -r: {text}"
    );
}

// --- nginx_vhost: render + snippets ------------------------------------------

fn render_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server {\n    listen 80;\n    server_name demo.example.md;\n    \
         add_header Content-Security-Policy \"connect-src 'self' __SENTRY_ORIGIN__;\";\n    \
         include /etc/nginx/snippets/demo-access.conf;\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: example
defaults: {target: production}
targets:
  production: {host: example.md, user: root, dir: /var/universal/example}
secrets:
  providers: [env]
  define: {SENTRY_DSN: {}, ADMIN_TOKEN: {}}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/site.conf
      ssl: false
      render:
        __SENTRY_ORIGIN__: "{origin:SENTRY_DSN}"
      snippets:
        - path: /etc/nginx/snippets/demo-access.conf
          mode: "0600"
          content: 'proxy_set_header X-Admin "{secret:ADMIN_TOKEN}";'
"#,
    )
    .unwrap();
    dir
}

#[test]
fn a_csp_origin_is_rendered_without_the_dsn_key() {
    let dir = render_repo("nginx-render");
    let mut cmd = deliver();
    cmd.current_dir(&dir)
        .arg("plan")
        .env(
            "SENTRY_DSN",
            "https://abc123publickey@o42.ingest.sentry.io/7",
        )
        .env("ADMIN_TOKEN", "s3cr3t-token-value-that-is-long-enough");
    let out = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(
        text.contains("render nginx/site.conf (1 placeholder(s))"),
        "{text}"
    );
    assert!(text.contains("render snippet demo-access.conf"), "{text}");
    // The snippet installs before the vhost — a conf that includes a missing
    // snippet fails nginx -t, which would roll the vhost back for the wrong reason.
    let snippet = text.find("install snippet").expect("no snippet install");
    let vhost = text.find("install vhost").expect("no vhost install");
    assert!(snippet < vhost, "snippet must install first: {text}");

    // Neither the DSN's public key nor the token may appear anywhere in output.
    assert!(!text.contains("abc123publickey"), "DSN key leaked: {text}");
    assert!(!text.contains("s3cr3t-token"), "token leaked: {text}");
}

#[test]
fn a_renamed_placeholder_fails_before_anything_installs() {
    let dir = render_repo("nginx-render-typo");
    let cfg = dir.join(".deliver.yml");
    let text = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("__SENTRY_ORIGIN__", "__WRONG__");
    std::fs::write(&cfg, text).unwrap();
    let mut cmd = deliver();
    cmd.current_dir(&dir)
        .arg("plan")
        .env("SENTRY_DSN", "https://k@o42.ingest.sentry.io/7")
        .env("ADMIN_TOKEN", "t");
    let out = cmd.output().unwrap();
    assert!(
        !out.status.success(),
        "a missing placeholder must fail the plan"
    );
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(err.contains("contains no placeholder '__WRONG__'"), "{err}");
}

#[test]
fn an_origin_refuses_a_non_https_secret() {
    let dir = render_repo("nginx-render-http");
    let mut cmd = deliver();
    cmd.current_dir(&dir)
        .arg("plan")
        .env("SENTRY_DSN", "http://k@insecure.example.md/7")
        .env("ADMIN_TOKEN", "t");
    let out = cmd.output().unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("must be https"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_built_bundle_is_packaged_and_released_atomically() {
    let dir = tmpdir("files-build");
    std::fs::create_dir_all(dir.join("apps/panel/dist")).unwrap();
    std::fs::write(dir.join("apps/panel/dist/index.html"), "<html>").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  panel:
    deployer: files
    config:
      build: npm ci && npm run build
      build_dir: apps/panel
      src: apps/panel/dist
      remote_subdir: panel
      env: {VITE_API_URL: "https://api.example.md", VITE_RELEASE: "{version}"}
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "v1.2.3");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    assert!(text.contains("build (apps/panel)"), "{text}");
    assert!(
        text.contains("VITE_API_URL='https://api.example.md'"),
        "{text}"
    );
    // Present is not the same as applied. `VAR=v cmd` binds to one command,
    // so with `npm ci && npm run build` the variable reached `npm ci` and
    // never the build — and a Vite app with a missing VITE_* does not fail,
    // it silently ships its localhost fallback. Assert the form that
    // survives the chain, not merely that the value appears somewhere.
    assert!(
        text.contains("export VITE_API_URL='https://api.example.md';"),
        "build env must be exported so it reaches every command in the chain: {text}"
    );
    assert!(text.contains("VITE_RELEASE='1.2.3'"), "{text}");
    // A directory src implies packaging and an atomic release — a bare scp of a
    // directory would leave the site half-written while it copied.
    assert!(text.contains("package apps/panel/dist"), "{text}");
    assert!(
        text.contains("demo-panel.tar.gz"),
        "named per subdir: {text}"
    );
    assert!(text.contains("atomic symlink swap"), "{text}");
}

/// A front-end as `deliver init` scaffolds it, on a clean checkout: `build:`
/// creates `src`, so `src` is not on disk when the plan is compiled.
fn unbuilt_front_end(name: &str, target: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("apps/panel")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: production}}
targets:
  production: {target}
services:
  panel:
    deployer: files
    config:
      build: mkdir -p dist && echo hi > dist/index.html
      build_dir: apps/panel
      src: apps/panel/dist
      remote_subdir: panel
"#
        ),
    )
    .unwrap();
    dir
}

#[test]
fn a_build_output_that_does_not_exist_yet_is_still_released_atomically() {
    let dir = unbuilt_front_end("files-unbuilt", "{host: box.example.md, dir: /srv/demo}");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Not a plain `scp` of a path the build has not made yet.
    assert!(text.contains("package apps/panel/dist"), "{text}");
    assert!(text.contains("atomic symlink swap"), "{text}");
    let build = text.find("build (apps/panel)").unwrap();
    assert!(
        build < text.find("package apps/panel/dist").unwrap(),
        "{text}"
    );
}

#[test]
fn an_archive_built_by_the_deploy_is_still_shipped_as_a_file() {
    let dir = unbuilt_front_end(
        "files-unbuilt-archive",
        "{host: box.example.md, dir: /srv/demo}",
    );
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("src: apps/panel/dist", "src: apps/panel/site.tar.gz");
    std::fs::write(&cfg, body).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(!text.contains("package apps/panel"), "{text}");
}

#[test]
fn preflight_does_not_demand_a_build_output_before_the_build() {
    let dir = unbuilt_front_end("preflight-unbuilt", "{method: local, dir: /srv/demo}");
    let out = run_in(&dir, &["preflight"]);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!err.contains("apps/panel/dist"), "{err}");
    assert!(out.status.success(), "{err}");
}

#[test]
fn included_paths_ship_next_to_the_compose_files() {
    let dir = tmpdir("compose-include");
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo}}\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join(".infra/nats")).unwrap();
    std::fs::write(dir.join(".infra/nats/nats.conf"), "port: 4222\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      include: [.infra]
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("ship .infra/"), "{text}");
    assert!(
        text.contains("scp -C -p -r "),
        "a directory needs -r: {text}"
    );
    // Config the stack bind-mounts has to land before anything starts.
    let ship = text.find("ship .infra/").unwrap();
    let up = text.find("start services").unwrap();
    assert!(ship < up, "{text}");
}

#[test]
fn a_missing_include_fails_the_plan() {
    let dir = tmpdir("compose-include-missing");
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      include: [.infra]
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["plan"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("include '.infra' does not exist"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_cert_is_renewed_when_it_expires_even_if_the_names_still_match() {
    let dir = nginx_repo(
        "nginx-expiry",
        "server {\n    listen 443 ssl;\n    server_name demo.example.md;\n    \
         ssl_certificate /etc/letsencrypt/live/demo.example.md/fullchain.pem;\n}\n",
        "      conf: nginx/site.conf\n      certbot:\n        webroot: /var/universal/letsencrypt\n        email: ops@example.md\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    // Matching SANs are not sufficient: an expired cert covers exactly the right
    // names, and skipping on names alone is how one silently stays expired.
    assert!(text.contains("-checkend 2592000"), "30-day window: {text}");
    assert!(text.contains("expires within 30d"), "{text}");
    // A cert that renews from a webroot nginx does not serve fails forever while
    // looking healthy in config, so the renewal path is checked too.
    assert!(
        text.contains("webroot_path = /var/universal/letsencrypt"),
        "{text}"
    );
    assert!(text.contains("wrong webroot"), "{text}");
}

#[test]
fn the_default_acme_webroot_is_the_current_convention() {
    let dir = nginx_repo(
        "nginx-default-webroot",
        "server {\n    listen 443 ssl;\n    server_name demo.example.md;\n    \
         ssl_certificate /etc/letsencrypt/live/demo.example.md/fullchain.pem;\n}\n",
        "      conf: nginx/site.conf\n      certbot:\n        email: ops@example.md\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("/var/universal/letsencrypt"), "{text}");
    assert!(
        !text.contains("/var/www/letsencrypt"),
        "the old path must not be the default: {text}"
    );
}

#[test]
fn a_release_workdir_precedes_the_service_name() {
    let dir = tmpdir("compose-release-workdir");
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      release:
        service: app
        workdir: /app/packages/backend
        commands: ["npx tsx src/db/migrate.ts"]
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // `-w` after the service name is passed to the entrypoint, which fails with
    // an opaque "node: bad option: -w" halfway through a deploy.
    assert!(
        text.contains("run --rm -w /app/packages/backend app npx tsx"),
        "{text}"
    );
}

#[test]
fn a_root_served_site_records_history_outside_the_swapped_symlink() {
    let dir = tmpdir("files-root-state");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "<h1>hi</h1>").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /var/www/demo}
services:
  web:
    deployer: files
    config: {src: site, remote_subdir: "."}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    // /var/www/demo is the symlink, so anything written under it lands inside
    // whichever release is current and is orphaned by the next swap — the
    // history would restart at #1 on every deploy.
    assert!(
        text.contains("/var/www/demo.releases/.deliver/history.tsv"),
        "{text}"
    );
    assert!(
        !text.contains("/var/www/demo/.deliver"),
        "state must not sit inside the symlink: {text}"
    );
}

#[test]
fn a_nested_served_path_keeps_history_at_the_target_root() {
    let dir = tmpdir("files-nested-state");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "<h1>hi</h1>").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /var/universal/demo}
services:
  web:
    deployer: files
    config: {src: site, remote_subdir: public}
"#,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    // Here the target dir is a real directory that outlives every swap.
    assert!(
        text.contains("/var/universal/demo/.deliver/history.tsv"),
        "{text}"
    );
    assert!(
        !text.contains("wc -l <"),
        "a missing first-run history file must not cause a shell redirection error: {text}"
    );
}

/// The shell behaviour the `export` above exists for.
///
/// Executable rather than asserted in prose, because the failure it
/// prevents is invisible: the variable is right there in the command, the
/// build exits 0, and the bundle ships pointing at localhost.
#[test]
fn an_env_prefix_does_not_survive_a_command_chain_but_an_export_does() {
    fn sh(script: &str) -> String {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .output()
            .expect("sh");
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    // How Delivery Boy used to render it.
    assert_eq!(
        sh("OUT='yes' true && printf '%s' \"$OUT\""),
        "",
        "a VAR=value prefix reaches only the first command — this is the bug"
    );

    // How it renders now.
    assert_eq!(
        sh("export OUT='yes'; true && printf '%s' \"$OUT\""),
        "yes",
        "an export reaches every command in the chain"
    );
}

#[test]
fn a_quoted_env_value_is_still_escaped_after_the_export_change() {
    // The escaping matters more with `export`: a value that broke out of
    // its quotes would now run as a statement rather than as one command's
    // environment.
    let dir = tmpdir("files-build-quoting");
    std::fs::create_dir_all(dir.join("apps/panel/dist")).unwrap();
    std::fs::write(dir.join("apps/panel/dist/index.html"), "<html>").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, dir: /srv/demo}
services:
  panel:
    deployer: files
    config:
      build: npm run build
      build_dir: apps/panel
      src: apps/panel/dist
      remote_subdir: panel
      env: {AWKWARD: "it's \"quoted\""}
"#,
    )
    .unwrap();
    git_init_tagged(&dir, "v1.2.3");
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();

    assert!(text.contains("export AWKWARD='it'\\''s"), "{text}");
}

// --- secret redaction ------------------------------------------------------
// A resolved secret must not reach stdout or stderr by *any* route. The
// individual sites that handle values (the rendered `.env`, the rendered vhost)
// already keep their contents out of plan output; these tests lock the
// whole-run guarantee, including the routes no single site owns.

/// A config whose declared secret value also appears where the plan *does*
/// print: a `files` build env literal. Without the scrubber the value goes
/// straight to the terminal.
const REDACTION_SAMPLE: &str = r#"
version: 1
app: redacted
defaults: {target: production}
secrets:
  providers:
    - file: .env.deploy
  define: [BUILD_TOKEN]
targets:
  production: {host: redacted.example, user: root, dir: /var/universal/redacted}
services:
  web:
    deployer: files
    config:
      src: dist
      unpack: true
      build: "npm run build"
      env: {VITE_ANALYTICS_KEY: "zzz-shared-build-token-42"}
"#;

const REDACTION_SECRET: &str = "zzz-shared-build-token-42";

fn redaction_fixture(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("dist")).unwrap();
    std::fs::write(dir.join("dist/index.html"), "<html></html>").unwrap();
    std::fs::write(
        dir.join(".env.deploy"),
        format!("BUILD_TOKEN={REDACTION_SECRET}\n"),
    )
    .unwrap();
    write_config(&dir, REDACTION_SAMPLE);
    dir
}

#[test]
fn plan_redacts_a_resolved_secret_value() {
    let dir = redaction_fixture("redact-plan");
    let out = deliver()
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .arg("plan")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    // The build step is planned — so the value really did reach the output path.
    assert!(stdout.contains("VITE_ANALYTICS_KEY"), "{stdout}");
    // …and it is elided, named so the line stays debuggable.
    assert!(
        !stdout.contains(REDACTION_SECRET) && !stderr.contains(REDACTION_SECRET),
        "secret value reached the terminal\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("[redacted:BUILD_TOKEN]"), "{stdout}");
}

#[test]
fn plan_json_redacts_a_resolved_secret_value() {
    let dir = redaction_fixture("redact-json");
    let out = deliver()
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .arg("plan")
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);

    // Still valid JSON after scrubbing, and still the plan it was.
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("plan --json is JSON");
    assert!(parsed.as_array().is_some_and(|a| !a.is_empty()), "{stdout}");
    assert!(
        !stdout.contains(REDACTION_SECRET),
        "secret value reached --json output:\n{stdout}"
    );
    assert!(stdout.contains("[redacted:BUILD_TOKEN]"), "{stdout}");
}

#[test]
fn dry_run_redacts_a_resolved_secret_value() {
    let dir = redaction_fixture("redact-dry-run");
    let out = deliver()
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .arg("deploy")
        .arg("--dry-run")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Prove the run really walked the executor rather than bailing early —
    // otherwise the assertion below passes for the wrong reason.
    assert!(stderr.contains("dry run complete"), "{stderr}");
    assert!(
        !stdout.contains(REDACTION_SECRET) && !stderr.contains(REDACTION_SECRET),
        "secret value reached a dry run\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// The rendered-vhost path keeps contents out of the plan on its own; this
/// pins that behaviour so a future change to the step kinds can't quietly
/// start printing them.
#[test]
fn rendered_vhost_contents_never_reach_plan_output() {
    let dir = tmpdir("redact-vhost");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server {\n  listen 80;\n  server_name redacted.example;\n  proxy_set_header X-Token __API_TOKEN__;\n}\n",
    )
    .unwrap();
    std::fs::write(dir.join(".env.deploy"), "API_TOKEN=zzz-vhost-token-99\n").unwrap();
    write_config(
        &dir,
        r#"
version: 1
app: redacted
defaults: {target: production}
secrets:
  providers:
    - file: .env.deploy
  define: [API_TOKEN]
targets:
  production: {host: redacted.example, user: root, dir: /var/universal/redacted}
services:
  nginx:
    deployer: nginx-vhost
    config:
      strategy: managed
      conf: nginx/site.conf
      render:
        __API_TOKEN__: "{secret:API_TOKEN}"
"#,
    );
    for args in [vec!["plan"], vec!["plan", "--json"]] {
        let out = deliver()
            .arg("--config")
            .arg(dir.join("cfg.yml"))
            .args(&args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stdout.contains("zzz-vhost-token-99") && !stderr.contains("zzz-vhost-token-99"),
            "{args:?} printed the rendered secret\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

// --- live config diff -------------------------------------------------------
// The pre-deploy diff reads the target read-only, so these run a `--dry-run`
// deploy against a `method: local` target: the "remote" is this machine, which
// makes the whole path — compile, read, render — exercisable anywhere.

#[test]
fn a_vhost_that_is_not_on_the_target_yet_is_announced_as_a_new_file() {
    let dir = tmpdir("livediff-new-vhost");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/livediff-absent.conf"),
        "server {\n  listen 80;\n  server_name livediff.example;\n}\n",
    )
    .unwrap();
    write_config(
        &dir,
        r#"
version: 1
app: livediff
defaults: {target: box}
targets:
  box: {host: localhost, method: local, sudo: false, dir: /var/universal/livediff}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/livediff-absent.conf
      provider: none
"#,
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .args(["deploy", "--dry-run"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("Live config on the target"), "{text}");
    // /etc/nginx/sites-available/livediff-absent does not exist on a test box.
    assert!(
        text.contains("/etc/nginx/sites-available/livediff-absent"),
        "{text}"
    );
    assert!(text.contains("new file"), "{text}");
}

#[test]
fn the_live_config_diff_never_prints_a_rendered_secret() {
    let dir = tmpdir("livediff-redacted");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/livediff-secret.conf"),
        "server {\n  listen 80;\n  proxy_set_header X-Token __API_TOKEN__;\n}\n",
    )
    .unwrap();
    std::fs::write(dir.join(".env.deploy"), "API_TOKEN=zzz-livediff-token-88\n").unwrap();
    write_config(
        &dir,
        r#"
version: 1
app: livediff2
defaults: {target: box}
secrets:
  providers:
    - file: .env.deploy
  define: [API_TOKEN]
targets:
  box: {host: localhost, method: local, sudo: false, dir: /var/universal/livediff2}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/livediff-secret.conf
      provider: none
      render:
        __API_TOKEN__: "{secret:API_TOKEN}"
"#,
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .args(["deploy", "--dry-run"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("Live config on the target"), "{text}");
    assert!(
        !text.contains("zzz-livediff-token-88"),
        "the diff printed the rendered secret:\n{text}"
    );
}

#[test]
fn the_live_file_a_step_will_overwrite_stays_out_of_plan_json() {
    let dir = tmpdir("livediff-json");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/livediff-json.conf"),
        "server {\n  listen 80;\n  server_name json.example;\n}\n",
    )
    .unwrap();
    write_config(
        &dir,
        r#"
version: 1
app: livediffjson
defaults: {target: production}
targets:
  production: {host: json.example, user: root, dir: /var/universal/livediffjson}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/livediff-json.conf
      provider: none
"#,
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .args(["plan", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert!(parsed.is_array(), "{stdout}");
    // The step carries the file's contents for the diff; --json must not.
    assert!(!stdout.contains("live_config"), "{stdout}");
    assert!(!stdout.contains("server_name json.example"), "{stdout}");
}

/// A live file that exists and differs. Needs a target directory the test owns,
/// which is the compose deployer's `{target.dir}/{file}` rather than nginx's
/// fixed `/etc/nginx` path — and a compose plan always compiles a `docker
/// build`, so preflight needs to *find* a docker on PATH. It is never run: the
/// deploy is a dry run.
#[cfg(unix)]
#[test]
fn a_changed_compose_file_is_diffed_against_the_one_running_on_the_target() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tmpdir("livediff-compose");
    let live = dir.join("live");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("docker");
    std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo:latest\n    ports:\n      - \"8080:80\"\n",
    )
    .unwrap();
    std::fs::write(
        live.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo:latest\n    ports:\n      - \"9090:80\"\n",
    )
    .unwrap();
    write_config(
        &dir,
        &format!(
            r#"
version: 1
app: livediffcompose
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  stack:
    deployer: docker-compose
    config: {{files: [docker-compose.yml]}}
"#,
            live.display()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = deliver()
        .current_dir(&dir)
        .env("PATH", path)
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .args(["deploy", "--dry-run"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("Live config on the target"), "{text}");
    // The port that is live goes, the port being shipped arrives.
    assert!(text.contains("- ") && text.contains("9090:80"), "{text}");
    assert!(text.contains("8080:80"), "{text}");
    // Unchanged lines around the hunk are context, not additions.
    assert!(text.contains("image: demo:latest"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_compose_file_that_already_matches_says_so_instead_of_diffing() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tmpdir("livediff-compose-same");
    let live = dir.join("live");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let stub = bin.join("docker");
    std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let body = "services:\n  web:\n    image: demo:latest\n";
    std::fs::write(dir.join("docker-compose.yml"), body).unwrap();
    std::fs::write(live.join("docker-compose.yml"), body).unwrap();
    write_config(
        &dir,
        &format!(
            r#"
version: 1
app: livediffsame
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  stack:
    deployer: docker-compose
    config: {{files: [docker-compose.yml]}}
"#,
            live.display()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = deliver()
        .current_dir(&dir)
        .env("PATH", path)
        .arg("--config")
        .arg(dir.join("cfg.yml"))
        .args(["deploy", "--dry-run"])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("no changes to live config"), "{text}");
}

// --- release read-back (`deliver status` / `deliver history`) ----------------
// The read is read-only, so these run against a `method: local` target: the
// "remote" is this machine, and a fixture directory laid out the way a deploy
// leaves one exercises the whole path — compile, probe, parse, render.

/// Build the on-target layout a `files` deploy produces: two releases, a live
/// symlink at the newer one, and the history rows the record step appends.
#[cfg(unix)]
fn deployed_fixture(dir: &std::path::Path, live_release: Option<&str>) -> std::path::PathBuf {
    let root = dir.join("live");
    std::fs::create_dir_all(root.join("releases/20260101-0900-aaa1111")).unwrap();
    std::fs::create_dir_all(root.join("releases/20260202-1000-bbb2222")).unwrap();
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    std::fs::write(
        root.join(".deliver/history.tsv"),
        "1\t20260101-0900-aaa1111\tv0.1.0\taaa1111deadbeef00\t2026-01-01T09:00:00Z\n\
         2\t20260202-1000-bbb2222\tv0.2.0\tbbb2222deadbeef00\t2026-02-02T10:00:00Z\n",
    )
    .unwrap();
    if let Some(release) = live_release {
        std::os::unix::fs::symlink(root.join("releases").join(release), root.join("web")).unwrap();
    }
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    root
}

#[cfg(unix)]
fn files_config(dir: &std::path::Path, root: &std::path::Path) -> std::path::PathBuf {
    write_config(
        dir,
        &format!(
            r#"
version: 1
app: readback
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
"#,
            root.display()
        ),
    )
}

#[cfg(unix)]
#[test]
fn status_reads_back_the_release_the_live_symlink_points_at() {
    let dir = tmpdir("readback-status");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    // The symlink is the authority on what is live, and history names it.
    assert!(text.contains("v0.2.0 · 20260202-1000-bbb2222"), "{text}");
    assert!(text.contains("2026-02-02T10:00:00Z"), "{text}");
    assert!(text.contains("2 release(s)"), "{text}");
    assert!(text.contains("2 deploy(s) recorded"), "{text}");
    // The older release is retained, not live.
    assert!(!text.contains("v0.1.0 · "), "{text}");
}

#[cfg(unix)]
#[test]
fn history_lists_recorded_deploys_newest_first_and_marks_the_live_one() {
    let dir = tmpdir("readback-history");
    let root = deployed_fixture(&dir, Some("20260101-0900-aaa1111"));
    let cfg = files_config(&dir, &root);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("history")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let newer = stdout.find("20260202-1000-bbb2222").unwrap();
    let older = stdout.find("20260101-0900-aaa1111").unwrap();
    assert!(newer < older, "newest deploy should come first:\n{stdout}");
    // The symlink points at the *older* release here, so that is the live row.
    let live_line = stdout
        .lines()
        .find(|l| l.contains("← live"))
        .unwrap_or_default();
    assert!(live_line.contains("20260101-0900-aaa1111"), "{stdout}");
    // Full shas are shortened for the column, not printed whole.
    assert!(!stdout.contains("aaa1111deadbeef00"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn history_limit_shows_the_newest_rows_and_says_how_many_it_hid() {
    let dir = tmpdir("readback-limit");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .args(["history", "--limit", "1"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("20260202-1000-bbb2222"), "{stdout}");
    assert!(!stdout.contains("20260101-0900-aaa1111"), "{stdout}");
    assert!(stdout.contains("1 older deploy(s)"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn status_on_a_target_that_has_never_been_deployed_to_says_so() {
    let dir = tmpdir("readback-never");
    let root = dir.join("empty");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    let cfg = files_config(&dir, &root);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Nothing deployed is a complete, successful answer — not a failure.
    assert!(out.status.success(), "{text}");
    assert!(text.contains("nothing deployed yet"), "{text}");
    assert!(text.contains("0 deploy(s) recorded"), "{text}");
}

#[test]
fn status_exits_nonzero_when_the_target_cannot_be_read() {
    let dir = tmpdir("readback-unreachable");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    // Port 1 refuses immediately, so this is a fast, offline failure.
    let cfg = write_config(
        &dir,
        r#"
version: 1
app: readback
defaults: {target: box}
targets:
  box: {host: 127.0.0.1, user: nobody, port: 1, dir: /var/universal/readback}
services:
  web:
    deployer: files
    config: {src: site, remote_subdir: web}
"#,
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("could not read the target"), "{text}");
    // An unreadable target must never be rendered as "nothing is deployed".
    assert!(!text.contains("nothing deployed yet"), "{text}");
}

#[cfg(unix)]
#[test]
fn status_json_is_machine_readable() {
    let dir = tmpdir("readback-json");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .args(["status", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let web = &parsed[0];
    assert_eq!(web["service"], "web");
    assert_eq!(web["reachable"], true);
    assert_eq!(web["live"]["kind"], "release");
    assert_eq!(web["history"][0]["release"], "v0.2.0");
    assert_eq!(web["history"][0]["deploy_id"], "20260202-1000-bbb2222");
    assert_eq!(web["releases"].as_array().unwrap().len(), 2);
}

#[test]
fn a_config_that_records_nothing_on_the_target_says_so_instead_of_reading_it() {
    let dir = tmpdir("readback-nothing");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/readback.conf"),
        "server {\n  listen 80;\n  server_name readback.example;\n}\n",
    )
    .unwrap();
    let cfg = write_config(
        &dir,
        r#"
version: 1
app: readbacknone
defaults: {target: production}
targets:
  production: {host: readback.example, user: root, dir: /var/universal/readbacknone}
services:
  nginx:
    deployer: nginx-vhost
    config: {strategy: script, conf: nginx/readback.conf, script: nginx/custom.sh, provider: none}
"#,
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("Nothing to read back"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_compose_service_reads_back_from_its_history_because_it_has_no_symlink() {
    let dir = tmpdir("readback-compose");
    let root = dir.join("live");
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    std::fs::write(
        root.join(".deliver/history.tsv"),
        "7\t20260404-1100-ddd4444\tv1.0.0\tddd4444deadbeef00\t2026-04-04T11:00:00Z\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo:latest\n",
    )
    .unwrap();
    let cfg = write_config(
        &dir,
        &format!(
            r#"
version: 1
app: readbackcompose
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  stack:
    deployer: docker-compose
    config: {{files: [docker-compose.yml]}}
"#,
            root.display()
        ),
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("v1.0.0 · 20260404-1100-ddd4444"), "{text}");
    assert!(text.contains("no live symlink"), "{text}");
    // Compose keeps no release directories, so it must claim no retained count.
    assert!(!text.contains("retained"), "{text}");
}

#[cfg(unix)]
#[test]
fn the_read_back_never_prints_a_resolved_secret() {
    let dir = tmpdir("readback-redacted");
    let root = dir.join("live");
    std::fs::create_dir_all(root.join("releases/20260505-1200-eee5555")).unwrap();
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    // A release name carrying a value that is also a declared secret: whatever
    // route a secret takes into this output, it stops at the console boundary.
    std::fs::write(
        root.join(".deliver/history.tsv"),
        "1\t20260505-1200-eee5555\tzzz-readback-token-77\teee5555deadbeef00\t2026-05-05T12:00:00Z\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        root.join("releases/20260505-1200-eee5555"),
        root.join("web"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    std::fs::write(dir.join(".env.deploy"), "API_TOKEN=zzz-readback-token-77\n").unwrap();
    let cfg = write_config(
        &dir,
        &format!(
            r#"
version: 1
app: readbacksecret
defaults: {{target: box}}
secrets:
  providers:
    - file: .env.deploy
  define: [API_TOKEN]
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
"#,
            root.display()
        ),
    );
    for command in [vec!["status"], vec!["history"], vec!["status", "--json"]] {
        let out = deliver()
            .current_dir(&dir)
            .arg("--config")
            .arg(&cfg)
            .args(&command)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{text}");
        assert!(
            !text.contains("zzz-readback-token-77"),
            "`deliver {}` printed a resolved secret:\n{text}",
            command.join(" ")
        );
        assert!(text.contains("[redacted:API_TOKEN]"), "{text}");
    }
}

#[cfg(unix)]
#[test]
fn a_live_path_that_is_a_plain_directory_is_not_reported_as_a_release() {
    let dir = tmpdir("readback-unmanaged");
    let root = dir.join("live");
    // What a box looks like before its first release-layout deploy: the served
    // path is a real directory, not a symlink into releases/.
    std::fs::create_dir_all(root.join("web")).unwrap();
    std::fs::write(root.join("web/index.html"), "old\n").unwrap();
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    let cfg = files_config(&dir, &root);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("not a release symlink"), "{text}");
}

// --- the commit range at the deploy confirmation ------------------------------
// The range is read off the same record `deliver status` reads, so these use a
// `method: local` target too: a repo with real commits, and a target whose
// history says an older one of them is live.

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repo tagged `v0.3.0` two commits past the commit its target has live as
/// `v0.1.0`. Returns (repo, live sha).
#[cfg(unix)]
fn shipped_range_repo(name: &str) -> (std::path::PathBuf, String) {
    let dir = tmpdir(name);
    // Outside the repo, so the target's files never make the tree dirty.
    let root = tmpdir(&format!("{name}-target"));
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: shipping
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
"#,
            root.display()
        ),
    )
    .unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "t@example.com"],
        vec!["config", "user.name", "T"],
        vec!["add", "-A"],
        vec!["commit", "-qm", "first cut"],
    ] {
        git_in(&dir, &args);
    }
    let live = git_in(&dir, &["rev-parse", "HEAD"]);
    for (file, subject) in [
        ("about.html", "add an about page"),
        ("index.html", "fix a typo"),
    ] {
        std::fs::write(dir.join("site").join(file), subject).unwrap();
        git_in(&dir, &["add", "-A"]);
        git_in(&dir, &["commit", "-qm", subject]);
    }
    git_in(&dir, &["tag", "v0.3.0"]);

    let release = format!("20260101T090000Z-{}", &live[..7]);
    std::fs::create_dir_all(root.join("releases").join(&release)).unwrap();
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    std::fs::write(
        root.join(".deliver/history.tsv"),
        format!("1\t{release}\tv0.1.0\t{live}\t2026-01-01T09:00:00Z\n"),
    )
    .unwrap();
    std::os::unix::fs::symlink(root.join("releases").join(&release), root.join("web")).unwrap();
    (dir, live)
}

#[cfg(unix)]
#[test]
fn deploy_confirmation_names_the_commits_since_what_is_live() {
    use std::io::Write;
    let (dir, live) = shipped_range_repo("ship-confirm");
    let mut child = deliver()
        .current_dir(&dir)
        .args(["deploy"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"n\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "declining is not an error: {text}");
    let since = format!("shipping 2 commit(s) since live v0.1.0 ({})", &live[..7]);
    assert!(text.contains(&format!("web: {since}")), "{text}");
    assert!(text.contains("add an about page"), "{text}");
    assert!(text.contains("fix a typo"), "{text}");
    // The live commit itself is not part of what ships.
    assert!(!text.contains("first cut"), "{text}");
    // The question carries the answer, so it can be read on its own.
    assert!(
        text.contains("Deploy release v0.3.0 (") && text.contains(&format!("), {since}?")),
        "{text}"
    );
    assert!(text.contains("canceled"), "{text}");
    // Declining touched nothing on the target.
    let releases = std::fs::read_dir(
        std::fs::read_link(
            dir.parent()
                .unwrap()
                .join("deliver-test-ship-confirm-target/web"),
        )
        .unwrap()
        .parent()
        .unwrap(),
    )
    .unwrap()
    .count();
    assert_eq!(releases, 1, "{text}");
}

#[cfg(unix)]
#[test]
fn a_dry_run_shows_the_range_for_a_local_target() {
    let (dir, _) = shipped_range_repo("ship-dry-run");
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{err}");
    assert!(err.contains("▸ Shipping"), "{err}");
    assert!(
        err.contains("shipping 2 commit(s) since live v0.1.0"),
        "{err}"
    );
    // In phase order: after preflight, before anything runs.
    let shipping = err.find("▸ Shipping").unwrap();
    assert!(err.find("▸ Preflight").unwrap() < shipping, "{err}");
    assert!(shipping < err.find("▸ Dry run").unwrap(), "{err}");
}

#[cfg(unix)]
#[test]
fn a_redeploy_of_the_live_commit_says_nothing_new_ships() {
    let (dir, live) = shipped_range_repo("ship-same");
    git_in(&dir, &["checkout", "-q", &live]);
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{err}");
    assert!(err.contains("is this commit — nothing new ships"), "{err}");
}

#[cfg(unix)]
#[test]
fn a_first_deploy_says_so_instead_of_listing_history() {
    let (dir, _) = shipped_range_repo("ship-first");
    let target = dir.parent().unwrap().join("deliver-test-ship-first-target");
    std::fs::remove_dir_all(&target).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{err}");
    assert!(err.contains("this is its first deploy"), "{err}");
}

#[test]
fn a_dry_run_does_not_reach_a_remote_target_for_the_range() {
    let dir = hugo_site_repo("ship-remote-dry");
    let out = run_in(&dir, &["deploy", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(out.status.success(), "{err}");
    assert!(err.contains("not reading remote targets"), "{err}");
    assert!(!err.contains("could not read the target"), "{err}");
}

// --- `deliver init` scaffolding for compose and macOS ------------------------
// Before this, both shapes were detected but emitted no deployer, so
// `scaffold()` dropped them: a Compose-only repo — the commonest shape in the
// fleet this tool was built for — dead-ended at "No known deploy strategy
// detected".

fn compose_only_repo(name: &str, compose: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(dir.join("docker-compose.yml"), compose).unwrap();
    std::fs::write(dir.join("Dockerfile"), "FROM scratch\n").unwrap();
    dir
}

fn init_output(dir: &std::path::Path, extra: &[&str]) -> String {
    let mut cmd = deliver();
    cmd.args(["init", "--path"]).arg(dir).args(extra);
    let out = cmd.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    text
}

const COMPOSE_WITH_DB: &str = r#"
services:
  app:
    build: .
    env_file: .env
    depends_on: [db]
  db:
    image: postgres:16
    environment:
      POSTGRES_USER: demouser
      POSTGRES_DB: demodb
volumes:
  demo_pgdata:
  demo_media:
"#;

#[test]
fn init_scaffolds_the_compose_deployer_instead_of_dead_ending() {
    let dir = compose_only_repo("init-compose", COMPOSE_WITH_DB);
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(
        !text.contains("No known deploy strategy detected"),
        "{text}"
    );
    assert!(text.contains("deployer: docker-compose"), "{text}");
    // A list must be a YAML sequence, not a string with a comma in it.
    assert!(text.contains("files: [docker-compose.yml]"), "{text}");
    assert!(text.contains("platform: linux/amd64"), "{text}");
}

#[test]
fn the_compose_backup_block_comes_from_the_compose_file_not_a_guess() {
    let dir = compose_only_repo("init-compose-backup", COMPOSE_WITH_DB);
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(text.contains("service: db"), "{text}");
    // user/name are written only because the compose file states them.
    assert!(text.contains("user: demouser"), "{text}");
    assert!(text.contains("name: demodb"), "{text}");
    assert!(
        text.contains("volumes: [demo_pgdata, demo_media]"),
        "{text}"
    );
}

#[test]
fn a_compose_project_with_no_database_scaffolds_no_backup_block() {
    let dir = compose_only_repo("init-compose-nodb", "services:\n  app:\n    build: .\n");
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(text.contains("deployer: docker-compose"), "{text}");
    // Nothing to back up, so nothing claimed.
    assert!(!text.contains("backup:"), "{text}");
}

#[test]
fn the_scaffolded_compose_config_is_a_config_the_cli_can_actually_run() {
    let dir = compose_only_repo("init-compose-roundtrip", COMPOSE_WITH_DB);
    // Write it, then feed it straight back in: the scaffold is only worth
    // anything if `validate` and `plan` accept it unedited.
    init_output(&dir, &["--host", "demo.example.com", "--write"]);
    let cfg = dir.join(".deliver.yml");
    assert!(cfg.exists());

    let validated = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        validated.status.success(),
        "{}",
        String::from_utf8_lossy(&validated.stderr)
    );

    let planned = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("plan")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&planned.stdout).to_string();
    assert!(
        planned.status.success(),
        "{}",
        String::from_utf8_lossy(&planned.stderr)
    );
    assert!(
        text.contains("docker build --platform linux/amd64"),
        "{text}"
    );
    assert!(
        text.contains("docker compose -f docker-compose.yml"),
        "{text}"
    );
    assert!(text.contains("pg_dump -U demouser"), "{text}");
    assert!(text.contains("back up volume demo_pgdata"), "{text}");
}

#[test]
fn init_says_what_the_compose_scaffold_could_not_work_out() {
    let dir = tmpdir("init-compose-notes");
    // No Dockerfile and no `build:` — nothing here is built, so the scaffold
    // says so instead of writing an `image:` block that would make the deployer
    // run a `docker build` this project never asked for.
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  app:\n    image: demo:latest\n    env_file: [.env, .env.prod]\n",
    )
    .unwrap();
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(text.contains("no Dockerfile and no `build:`"), "{text}");
    // The note mentions `image:` as advice; what must not be there is the
    // scaffolded block itself.
    assert!(!text.contains("      image:"), "{text}");
    assert!(text.contains(".env, .env.prod"), "{text}");
    assert!(text.contains("env_file:"), "{text}");
    // The note is advice, not a scaffolded block that would ship an empty .env.
    assert!(!text.contains("      env_file:"), "{text}");
}

/// A Compose repo whose services only pull published images: no Dockerfile, no
/// `build:`, and nothing tagged with the name this deploy would produce.
fn pull_only_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  db:\n    image: postgres:16\n  cache:\n    image: redis:7\n  \
         app:\n    image: ghcr.io/example/app:1.4.2\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: production}
targets:
  production: {host: box.example.md, user: root, dir: /srv/demo}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
"#,
    )
    .unwrap();
    dir
}

#[test]
fn a_pull_only_compose_project_is_deployed_without_building_an_image() {
    // The deployer builds locally and ships the result, so it used to push a
    // `docker build --platform linux/amd64 -t demo:latest .` unconditionally —
    // which fails when there is no Dockerfile and ships a meaningless image
    // when one happens to be lying around.
    let dir = pull_only_repo("compose-pull-only");
    let out = run_in(&dir, &["plan"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{text}");

    for absent in [
        "docker build",
        "save demo:latest",
        "ship image",
        "load image on the target",
        "mark the current image as rollback",
    ] {
        assert!(
            !text.contains(absent),
            "expected no {absent:?} step:\n{text}"
        );
    }
    // What is left is the whole deploy for a project like this.
    for expected in ["ship docker-compose.yml", "start services", "record deploy"] {
        assert!(text.contains(expected), "missing {expected:?}:\n{text}");
    }
}

#[test]
fn a_compose_service_that_builds_still_gets_its_image_built() {
    let dir = pull_only_repo("compose-builds");
    let body = std::fs::read_to_string(dir.join("docker-compose.yml"))
        .unwrap()
        .replace("    image: ghcr.io/example/app:1.4.2", "    build: .");
    std::fs::write(dir.join("docker-compose.yml"), body).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("docker build"), "{text}");
    assert!(text.contains("load image on the target"), "{text}");
}

#[test]
fn a_compose_file_waiting_for_this_deploys_image_still_builds_it() {
    // The shape the deployer was written for: the build happens *here*, not in
    // Compose, so the Compose file has no `build:` — it just names the tag this
    // deploy produces. Skipping the build on that evidence would break it.
    let dir = pull_only_repo("compose-waits-for-image");
    let body = std::fs::read_to_string(dir.join("docker-compose.yml"))
        .unwrap()
        .replace("image: ghcr.io/example/app:1.4.2", "image: demo:latest");
    std::fs::write(dir.join("docker-compose.yml"), body).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("docker build"), "{text}");
    assert!(text.contains("load image on the target"), "{text}");
}

#[test]
fn an_unreadable_compose_file_still_builds() {
    // We only skip the build when every file parsed and none of them wanted
    // one. Not knowing is not evidence of a pull-only project.
    let dir = pull_only_repo("compose-unparseable");
    std::fs::write(dir.join("docker-compose.yml"), "services: [this: is: not").unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("docker build"), "{text}");
}

#[test]
fn compose_build_can_be_forced_or_refused_explicitly() {
    // `build: false` on a project that does build.
    let dir = pull_only_repo("compose-build-off");
    let body = std::fs::read_to_string(dir.join("docker-compose.yml"))
        .unwrap()
        .replace("    image: ghcr.io/example/app:1.4.2", "    build: .");
    std::fs::write(dir.join("docker-compose.yml"), body).unwrap();
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml"))
        .unwrap()
        .replace(
            "      files: [docker-compose.yml]",
            "      files: [docker-compose.yml]\n      build: false",
        );
    std::fs::write(dir.join(".deliver.yml"), cfg).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(!text.contains("docker build"), "{text}");

    // `build: true` on a project that does not.
    let dir = pull_only_repo("compose-build-on");
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml"))
        .unwrap()
        .replace(
            "      files: [docker-compose.yml]",
            "      files: [docker-compose.yml]\n      build: true",
        );
    std::fs::write(dir.join(".deliver.yml"), cfg).unwrap();
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(text.contains("docker build"), "{text}");
}

#[test]
fn init_scaffolds_a_macos_app_stub_from_an_xcode_project() {
    let dir = tmpdir("init-macos");
    std::fs::create_dir_all(dir.join("apps/macos/Demo.xcodeproj")).unwrap();
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(
        !text.contains("No known deploy strategy detected"),
        "{text}"
    );
    assert!(text.contains("deployer: macos-app"), "{text}");
    assert!(text.contains("strategy: xcodebuild"), "{text}");
    assert!(
        text.contains("project: apps/macos/Demo.xcodeproj"),
        "{text}"
    );
    assert!(text.contains("scheme: Demo"), "{text}");
    // The appcast URL is the host init was given, not a hardcoded placeholder.
    assert!(
        text.contains("url: https://demo.example.com/download/mac/appcast.xml"),
        "{text}"
    );
    assert!(text.contains("-sparkle-private"), "{text}");
    assert!(text.contains("Sparkle EdDSA private key"), "{text}");
}

#[test]
fn init_prefers_a_fastlane_lane_over_raw_xcodebuild_when_one_exists() {
    let dir = tmpdir("init-macos-fastlane");
    std::fs::create_dir_all(dir.join("apps/macos/Demo.xcodeproj")).unwrap();
    std::fs::create_dir_all(dir.join("fastlane")).unwrap();
    std::fs::write(dir.join("fastlane/Fastfile"), "lane :release do\nend\n").unwrap();
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(text.contains("strategy: fastlane"), "{text}");
    assert!(text.contains("lane: release"), "{text}");
    assert!(!text.contains("strategy: xcodebuild"), "{text}");
}

#[test]
fn the_scaffolded_macos_stub_is_a_config_the_cli_can_actually_load() {
    let dir = tmpdir("init-macos-roundtrip");
    std::fs::create_dir_all(dir.join("apps/macos/Demo.xcodeproj")).unwrap();
    init_output(&dir, &["--host", "demo.example.com", "--write"]);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(dir.join(".deliver.yml"))
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// --- targeted rollback (`deliver rollback --to <deploy-id>`) -----------------
// `--to` reads the target and then mutates it, so like the read-back tests
// these run against a `method: local` target whose "remote" is a fixture
// directory laid out the way a `files` deploy leaves one.

#[cfg(unix)]
fn live_release_of(root: &std::path::Path) -> String {
    std::fs::read_link(root.join("web"))
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

#[cfg(unix)]
fn rollback_to(dir: &std::path::Path, cfg: &std::path::Path, id: &str) -> std::process::Output {
    deliver()
        .current_dir(dir)
        .arg("--config")
        .arg(cfg)
        .args(["rollback", "--to", id])
        .output()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn rollback_to_repoints_the_live_symlink_at_a_retained_release() {
    let dir = tmpdir("rollback-to-retained");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let out = rollback_to(&dir, &cfg, "20260101-0900-aaa1111");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    // The one thing that matters: what the web server will now follow.
    assert_eq!(live_release_of(&root), "20260101-0900-aaa1111", "{text}");
    // Both ends are named before it acts, by release as well as by id.
    assert!(
        text.contains("v0.2.0 · 20260202-1000-bbb2222 → v0.1.0 · 20260101-0900-aaa1111"),
        "{text}"
    );
    // And the previous-release marker now names what *was* live, so a plain
    // `deliver rollback` after this one steps back to it rather than to a
    // release two swaps stale.
    let marker = std::fs::read_to_string(root.join("releases/.deliver-previous")).unwrap();
    assert!(marker.trim().ends_with("20260202-1000-bbb2222"), "{marker}");
}

#[cfg(unix)]
#[test]
fn a_plain_rollback_after_a_targeted_one_steps_back_to_where_it_came_from() {
    let dir = tmpdir("rollback-to-then-back");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    assert!(rollback_to(&dir, &cfg, "20260101-0900-aaa1111")
        .status
        .success());
    assert_eq!(live_release_of(&root), "20260101-0900-aaa1111");
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("rollback")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{text}");
}

#[cfg(unix)]
#[test]
fn rollback_to_an_unretained_id_refuses_and_lists_what_is_retained() {
    let dir = tmpdir("rollback-to-unretained");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let out = rollback_to(&dir, &cfg, "20251212-0000-zzz9999");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("20260101-0900-aaa1111"), "{text}");
    assert!(text.contains("20260202-1000-bbb2222"), "{text}");
    assert!(text.contains("nothing was changed on the target"), "{text}");
    // Refused before it acted: the symlink is exactly where it was.
    assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{text}");
}

#[cfg(unix)]
#[test]
fn rollback_to_the_release_that_is_already_live_is_a_successful_no_op() {
    let dir = tmpdir("rollback-to-already-live");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let out = rollback_to(&dir, &cfg, "20260202-1000-bbb2222");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("already live"), "{text}");
    assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{text}");
    // A no-op must not rewrite the previous-release marker either.
    assert!(!root.join("releases/.deliver-previous").exists(), "{text}");
}

#[cfg(unix)]
#[test]
fn rollback_to_rejects_an_id_that_is_not_a_single_directory_name() {
    let dir = tmpdir("rollback-to-traversal");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    for bogus in ["../../etc", "20260101-0900-aaa1111/..", "$(whoami)"] {
        let out = rollback_to(&dir, &cfg, bogus);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(2), "{bogus}: {text}");
        assert!(text.contains("is not a deploy id"), "{bogus}: {text}");
        assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{bogus}");
    }
}

// --- plain `deliver rollback`: preview, confirm, record, verify ------------

/// The deployed fixture after one deploy on top of another: the activate step
/// left `.deliver-previous` naming the release it replaced. `verify` is the
/// service's check, or none.
#[cfg(unix)]
fn stepped_fixture(
    dir: &std::path::Path,
    verify: Option<&str>,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let root = deployed_fixture(dir, Some("20260202-1000-bbb2222"));
    std::fs::write(
        root.join("releases/.deliver-previous"),
        format!(
            "{}\n",
            root.join("releases/20260101-0900-aaa1111").display()
        ),
    )
    .unwrap();
    let checks = verify
        .map(|cmd| format!("    verify:\n      - remote_command: \"{cmd}\"\n"))
        .unwrap_or_default();
    let cfg = write_config(
        dir,
        &format!(
            r#"
version: 1
app: readback
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
{checks}"#,
            root.display()
        ),
    );
    (root, cfg)
}

#[cfg(unix)]
fn rollback_with(
    dir: &std::path::Path,
    cfg: &std::path::Path,
    args: &[&str],
    stdin: &str,
) -> (Option<i32>, String) {
    use std::io::Write;
    let mut child = deliver()
        .current_dir(dir)
        .arg("--config")
        .arg(cfg)
        .arg("rollback")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[cfg(unix)]
#[test]
fn a_rollback_dry_run_names_both_ends_and_changes_nothing() {
    let dir = tmpdir("rollback-dry-run");
    let (root, cfg) = stepped_fixture(&dir, None);
    let history = std::fs::read_to_string(root.join(".deliver/history.tsv")).unwrap();
    let (code, text) = rollback_with(&dir, &cfg, &["--dry-run"], "");
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains(
            "web: live 20260202-1000-bbb2222 (v0.2.0) → back to 20260101-0900-aaa1111 (v0.1.0)"
        ),
        "{text}"
    );
    assert!(text.contains("nothing was changed on the target"), "{text}");
    // The old command announced a fresh "deploy version" nothing would deploy.
    assert!(!text.contains("deploy version"), "{text}");
    assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{text}");
    assert_eq!(
        std::fs::read_to_string(root.join(".deliver/history.tsv")).unwrap(),
        history
    );
}

#[cfg(unix)]
#[test]
fn a_declined_rollback_changes_nothing() {
    let dir = tmpdir("rollback-declined");
    let (root, cfg) = stepped_fixture(&dir, None);
    let (code, text) = rollback_with(&dir, &cfg, &[], "n\n");
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("Roll back 1 service(s)?"), "{text}");
    assert!(text.contains("canceled — nothing was changed"), "{text}");
    assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{text}");
}

/// A path as `sh` reads it on every platform: forward slashes, so a Windows
/// `C:\…` survives being spliced into a command.
fn sh_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// Commit whatever changed, so the next deploy has its own sha and id — and,
/// since a release is built from its commit, ships the change.
fn commit_all(dir: &std::path::Path, msg: &str) {
    for args in [vec!["add", "-A"], vec!["commit", "-qm", msg]] {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(&args)
            .output()
            .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn an_unwound_files_deploy_is_followed_by_a_rollback_row_for_the_release_it_restored() {
    let dir = tmpdir("unwind-history-files");
    let root = dir.join("live");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(dir.join("site/index.html"), "one\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "live/\nfail-verify\n").unwrap();
    let fail = dir.join("fail-verify");
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: unwind
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
    verify: [{{remote_command: "test ! -e {}"}}]
"#,
            root.display(),
            fail.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    let deploy = |version: &str| {
        let out = deliver()
            .current_dir(&dir)
            .args(["deploy", "-y", "--version", version])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (out.status.success(), output_text(&out))
    };

    let (ok, text) = deploy("1.0.0");
    assert!(ok, "{text}");
    let first = live_release_of(&root);

    std::fs::write(dir.join("site/index.html"), "two\n").unwrap();
    commit_all(&dir, "two");
    std::fs::write(&fail, "").unwrap();
    let (ok, text) = deploy("2.0.0");
    assert!(!ok, "verify was meant to fail:\n{text}");
    assert_eq!(live_release_of(&root), first, "{text}");

    let history = std::fs::read_to_string(root.join(".deliver/history.tsv")).unwrap();
    let rows: Vec<Vec<&str>> = history.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 3, "{history}\n{text}");
    assert_eq!(rows[2][0], "3", "{history}");
    assert_eq!(rows[2][1], first, "{history}");
    assert_eq!(rows[2][2], rows[0][2], "{history}");
    assert_eq!(rows[2][3], rows[0][3], "{history}");
    assert_eq!(rows[2].get(5), Some(&"rollback"), "{history}");

    let out = deliver().current_dir(&dir).arg("history").output().unwrap();
    let shown = String::from_utf8_lossy(&out.stdout);
    let live_rows: Vec<&str> = shown.lines().filter(|l| l.contains("← live")).collect();
    assert_eq!(live_rows.len(), 1, "{shown}");
    assert!(live_rows[0].contains("(rollback)"), "{shown}");
}

/// A first release whose `verify:` fails has nothing to go back to. The undo
/// used to refuse — "rollback FAILED … resolve by hand" — and leave the failed
/// release live and recorded as a normal deploy.
#[cfg(unix)]
#[test]
fn a_first_files_release_that_fails_verify_is_taken_down_and_recorded() {
    let dir = tmpdir("unwind-first-files");
    let root = dir.join("live");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(dir.join("site/index.html"), "one\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "live/\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: unwind
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
    verify: [{{remote_command: "test -e {}/missing.html"}}]
"#,
            root.display(),
            root.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    let out = deliver()
        .current_dir(&dir)
        .args(["deploy", "-y", "--version", "1.0.0"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = output_text(&out);
    assert!(!out.status.success(), "verify was meant to fail:\n{text}");
    assert!(
        text.contains("first release: removed web — nothing is served"),
        "{text}"
    );
    assert!(!text.contains("rollback FAILED"), "{text}");
    assert!(
        std::fs::symlink_metadata(root.join("web")).is_err(),
        "the failed first release is still live:\n{text}"
    );

    let history = std::fs::read_to_string(root.join(".deliver/history.tsv")).unwrap();
    let rows: Vec<Vec<&str>> = history.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 2, "{history}\n{text}");
    assert_eq!(rows[1][1], "none", "{history}");
    assert_eq!(rows[1].get(5), Some(&"rollback"), "{history}");

    let out = deliver().current_dir(&dir).arg("status").output().unwrap();
    let shown = output_text(&out);
    assert!(shown.contains("nothing deployed yet"), "{shown}");

    let out = deliver()
        .current_dir(&dir)
        .args(["rollback", "--dry-run"])
        .output()
        .unwrap();
    let shown = output_text(&out);
    assert_eq!(out.status.code(), Some(1), "{shown}");
    assert!(
        shown.contains("web: nothing to roll back to — this is the first release"),
        "{shown}"
    );
    assert!(!shown.contains("would roll back"), "{shown}");
}

/// One deploy and nothing before it: `.deliver-previous` is empty, so the
/// undo has no release to swap to. The rollback is refused up front — dry run
/// included — rather than offered and then failing, or taking the site down.
#[cfg(unix)]
#[test]
fn a_rollback_of_the_first_release_is_refused_before_anything_runs() {
    let dir = tmpdir("rollback-first-release");
    let root = dir.join("live");
    std::fs::create_dir_all(root.join("releases/20260101-0900-aaa1111")).unwrap();
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    std::fs::write(
        root.join(".deliver/history.tsv"),
        "1\t20260101-0900-aaa1111\tv0.1.0\taaa1111deadbeef00\t2026-01-01T09:00:00Z\n",
    )
    .unwrap();
    std::fs::write(root.join("releases/.deliver-previous"), "\n").unwrap();
    std::os::unix::fs::symlink(
        root.join("releases/20260101-0900-aaa1111"),
        root.join("web"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    let cfg = files_config(&dir, &root);
    for args in [&["--dry-run"][..], &["-y"][..]] {
        let (code, text) = rollback_with(&dir, &cfg, args, "");
        assert_eq!(code, Some(1), "{args:?}\n{text}");
        assert!(
            text.contains("web: nothing to roll back to — this is the first release"),
            "{text}"
        );
        assert!(text.contains("nothing was changed on the target"), "{text}");
        assert!(!text.contains("would roll back"), "{text}");
        assert_eq!(live_release_of(&root), "20260101-0900-aaa1111", "{text}");
    }
}

#[test]
fn pruning_waits_for_verify_and_spares_the_live_and_previous_releases() {
    let dir = hugo_site_repo("rel-prune-cleanup");
    let out = run_in(&dir, &["plan", "--json"]);
    let plan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan[0]["steps"].as_array().unwrap();
    let prune = steps
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap_or("")
                .starts_with("prune old releases")
        })
        .expect("no prune step");
    // A cleanup step runs after the service's `verify:` checks and is skipped
    // when the release fails — so the prune can no longer delete the release
    // an unwind is about to need, one step before the check that needs it.
    assert_eq!(prune["cleanup"], serde_json::Value::Bool(true), "{prune}");
    let command = prune["kind"]["Ssh"]["command"].as_str().unwrap_or("");
    assert!(
        command.contains(".deliver-previous"),
        "the prune must spare the release the marker names: {command}"
    );
    assert!(
        command.contains("readlink -f /var/universal/demo/web"),
        "the prune must spare the live release: {command}"
    );
}

/// `keep_releases: 1` is the sharpest case: the outgoing release is never
/// among the newest one by name, so a prune that ran before `verify:` deleted
/// the only directory the activate undo could go back to, and a failed verify
/// left the failed release live while the summary said nothing needed undoing.
#[cfg(unix)]
#[test]
fn a_failed_verify_with_keep_releases_one_still_unwinds_to_the_previous_release() {
    let dir = tmpdir("prune-keep-one");
    let root = dir.join("live");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(dir.join("site/index.html"), "one\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "live/\nfail-verify\n").unwrap();
    let fail = dir.join("fail-verify");
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: prune
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web, keep_releases: 1}}
    verify: [{{remote_command: "test ! -e {}"}}]
"#,
            root.display(),
            fail.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    let deploy = |version: &str| {
        let out = deliver()
            .current_dir(&dir)
            .args(["deploy", "-y", "--version", version])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (out.status.success(), output_text(&out))
    };
    let retained = || -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(root.join("releases"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    };

    // Deploy ids are UTC stamps to the second plus a sha, and the prune keeps
    // the newest by *name* — so two deploys inside one second would be ordered
    // by their shas. A real release never lands twice a second; this test can.
    let next_second = || std::thread::sleep(std::time::Duration::from_millis(1100));

    let (ok, text) = deploy("1.0.0");
    assert!(ok, "{text}");
    let first = live_release_of(&root);

    next_second();
    std::fs::write(dir.join("site/index.html"), "two\n").unwrap();
    commit_all(&dir, "two");
    std::fs::write(&fail, "").unwrap();
    let (ok, text) = deploy("2.0.0");
    assert!(!ok, "verify was meant to fail:\n{text}");
    // The undo had something to go back to, and said so.
    assert_eq!(live_release_of(&root), first, "{text}");
    assert!(text.contains("rolled back 1 step(s)"), "{text}");
    assert!(
        !text.contains("nothing needed rolling back"),
        "the summary must not claim nothing was undone: {text}"
    );
    // A failed release prunes nothing: both directories are still there.
    let second = retained()
        .into_iter()
        .find(|n| *n != first)
        .expect("the failed release directory is kept as evidence");

    // A good release prunes to the newest one — and still spares the release
    // the marker now names, which is what the next unwind would need.
    next_second();
    std::fs::remove_file(&fail).unwrap();
    std::fs::write(dir.join("site/index.html"), "three\n").unwrap();
    commit_all(&dir, "three");
    let (ok, text) = deploy("3.0.0");
    assert!(ok, "{text}");
    let third = live_release_of(&root);
    assert!(text.contains("kept newest 1"), "{text}");
    let mut expected = vec![first.clone(), third.clone()];
    expected.sort();
    assert_eq!(
        retained(),
        expected,
        "the failed release {second} goes, the live and previous releases stay\n{text}"
    );
    let marker = std::fs::read_to_string(root.join("releases/.deliver-previous")).unwrap();
    assert!(marker.trim().ends_with(&first), "{marker}");
}

/// An undo that runs and fails is not "nothing to undo". The summary used to
/// print the same line for both, because it only counted successes — so an
/// operator whose target was left on the failed release read that nothing had
/// needed rolling back.
#[cfg(unix)]
#[test]
fn a_failed_undo_is_reported_as_failed_not_as_nothing_to_undo() {
    let dir = tmpdir("undo-failed-summary");
    let root = dir.join("live");
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(dir.join("site/index.html"), "one\n").unwrap();
    std::fs::write(dir.join(".gitignore"), "live/\nfail-verify\n").unwrap();
    let fail = dir.join("fail-verify");
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: undo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
    verify: [{{remote_command: "test ! -e {}"}}]
"#,
            root.display(),
            fail.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    let deploy = |version: &str| {
        let out = deliver()
            .current_dir(&dir)
            .args(["deploy", "-y", "--version", version])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        (out.status.success(), output_text(&out))
    };
    let (ok, text) = deploy("1.0.0");
    assert!(ok, "{text}");
    let first = live_release_of(&root);
    // Someone removed the live release directory by hand: the symlink
    // dangles, so the undo of the next deploy has nothing to point back at.
    std::fs::remove_dir_all(root.join("releases").join(&first)).unwrap();

    std::fs::write(dir.join("site/index.html"), "two\n").unwrap();
    commit_all(&dir, "two");
    std::fs::write(&fail, "").unwrap();
    let (ok, text) = deploy("2.0.0");
    assert!(!ok, "verify was meant to fail:\n{text}");
    assert!(text.contains("cannot roll back web"), "{text}");
    assert!(
        text.contains("rollback FAILED for 1 step(s)"),
        "a failed undo must be named: {text}"
    );
    assert!(
        text.contains("`deliver status` says where each service stands"),
        "{text}"
    );
    assert!(
        !text.contains("nothing needed rolling back"),
        "the summary must not claim nothing was undone: {text}"
    );
}

#[cfg(unix)]
#[test]
fn an_unwound_compose_deploy_is_followed_by_a_rollback_row_for_the_release_it_restored() {
    let (dir, live, path) = compose_snapshot_repo("unwind-history-compose");
    let fail = dir.join("fail-verify");
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            "{cfg}    verify: [{{remote_command: \"test ! -e {}\"}}]\n",
            fail.display()
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join(".gitignore"),
        "live/\nbin/\nfail-health\nfail-verify\ndocker.log\n",
    )
    .unwrap();
    commit_all(&dir, "verify");
    // `v1.0.0` is on the fixture's first commit, so it is not free for HEAD.
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(ok, "{text}");

    change_release(&dir);
    commit_all(&dir, "two");
    std::fs::write(&fail, "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(!ok, "verify was meant to fail:\n{text}");

    let history = std::fs::read_to_string(live.join(".deliver/history.tsv")).unwrap();
    let rows: Vec<Vec<&str>> = history.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 3, "{history}\n{text}");
    assert_eq!(rows[2][1], rows[0][1], "{history}");
    assert_eq!(rows[2][2], rows[0][2], "{history}");
    assert_eq!(rows[2].get(5), Some(&"rollback"), "{history}");
    assert!(text.contains("recorded rollback #3"), "{text}");
}

#[cfg(unix)]
#[test]
fn a_compose_failure_before_the_record_step_adds_no_history_row() {
    let (dir, live, path) = compose_snapshot_repo("unwind-history-compose-early");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(ok, "{text}");
    change_release(&dir);
    commit_all(&dir, "two");
    std::fs::write(dir.join("fail-health"), "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(!ok, "the health check was meant to fail:\n{text}");
    let history = std::fs::read_to_string(live.join(".deliver/history.tsv")).unwrap();
    assert_eq!(history.lines().count(), 1, "{history}\n{text}");
}

/// The docker stub's log: one line per invocation.
#[cfg(unix)]
fn docker_calls(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("docker.log")).unwrap_or_default()
}

/// A first Compose release that fails `verify:` had no `:rollback` image and
/// no config to go back to, so the undo refused and the failed stack stayed
/// up. Now it is brought down, the config it shipped is taken off, and the
/// history says nothing is live.
#[cfg(unix)]
#[test]
fn a_first_compose_release_that_fails_verify_is_brought_down_and_recorded() {
    let (dir, live, path) = compose_snapshot_repo("unwind-first-compose");
    let fail = dir.join("fail-verify");
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            "{cfg}    verify: [{{remote_command: \"test ! -e {}\"}}]\n",
            fail.display()
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join(".gitignore"),
        "live/\nbin/\nfail-health\nfail-verify\ndocker.log\n",
    )
    .unwrap();
    commit_all(&dir, "verify");
    std::fs::write(&fail, "").unwrap();
    // `v1.0.0` is on the fixture's first commit, so it is not free for HEAD.
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(!ok, "verify was meant to fail:\n{text}");
    assert!(
        text.contains("first release: nothing was running"),
        "{text}"
    );
    assert!(text.contains("first release: brought snap down"), "{text}");
    assert!(!text.contains("rollback FAILED"), "{text}");
    let calls = docker_calls(&dir);
    assert!(
        calls.lines().any(|l| l.ends_with("down --remove-orphans")),
        "{calls}\n{text}"
    );
    assert!(!live.join("docker-compose.yml").exists(), "{text}");
    assert!(!live.join(".env").exists(), "{text}");

    let history = std::fs::read_to_string(live.join(".deliver/history.tsv")).unwrap();
    let rows: Vec<Vec<&str>> = history.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(rows.len(), 2, "{history}\n{text}");
    assert_eq!(rows[1][1], "none", "{history}");
    assert_eq!(rows[1].get(5), Some(&"rollback"), "{history}");

    let (_, shown) = deliver_with_path(&dir, &path, &["status"]);
    assert!(shown.contains("nothing deployed yet"), "{shown}");
    let (ok, shown) = deliver_with_path(&dir, &path, &["rollback", "--dry-run"]);
    assert!(!ok, "{shown}");
    assert!(
        shown.contains("stack: nothing to roll back to — this is the first release"),
        "{shown}"
    );

    // The target is as it was, so the next deploy is a first release again,
    // and once it passes it is live.
    std::fs::remove_file(&fail).unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(ok, "{text}");
    assert!(
        text.contains("first release: nothing was running"),
        "{text}"
    );
    let (_, shown) = deliver_with_path(&dir, &path, &["status"]);
    assert!(!shown.contains("nothing deployed yet"), "{shown}");
}

/// A health check fails before the record step, so there is no row to
/// unwind — but the stack still comes down.
#[cfg(unix)]
#[test]
fn a_first_compose_release_that_fails_health_is_brought_down_without_a_row() {
    let (dir, live, path) = compose_snapshot_repo("unwind-first-compose-health");
    std::fs::write(dir.join("fail-health"), "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(!ok, "the health check was meant to fail:\n{text}");
    assert!(text.contains("first release: brought snap down"), "{text}");
    assert!(
        docker_calls(&dir)
            .lines()
            .any(|l| l.ends_with("down --remove-orphans")),
        "{text}"
    );
    assert!(!live.join("docker-compose.yml").exists(), "{text}");
    assert!(!live.join(".deliver/history.tsv").exists(), "{text}");
}

/// A second release over a live one keeps the image/config undo: no marker,
/// no `down`.
#[cfg(unix)]
#[test]
fn a_compose_release_over_a_live_one_is_not_a_first_release() {
    let (dir, _live, path) = compose_snapshot_repo("unwind-second-compose");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(ok, "{text}");
    change_release(&dir);
    commit_all(&dir, "two");
    std::fs::write(dir.join("fail-health"), "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(!ok, "{text}");
    assert!(!text.contains("first release"), "{text}");
    assert!(
        text.contains("rolled back to the previous config"),
        "{text}"
    );
    assert!(
        !docker_calls(&dir).contains(" down "),
        "{}",
        docker_calls(&dir)
    );
}

#[test]
fn the_first_release_undos_are_in_the_plan() {
    let dir = compose_repo("first-release-plan", "");
    let out = run_in(&dir, &["plan", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("touch \\\"$S/.first\\\""), "{text}");
    assert!(text.contains("[ -e \\\"$S/.first\\\" ]"), "{text}");
    assert!(text.contains("down --remove-orphans"), "{text}");

    let dir = hugo_site_repo("first-release-plan-files");
    let out = run_in(&dir, &["plan", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("first release: removed web"), "{text}");
}

#[test]
fn the_compose_unwind_appends_its_rollback_row_conditionally() {
    let dir = compose_repo("unwind-history-plan", "");
    let out = run_in(&dir, &["plan", "--json"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let plan: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
    let undo = plan
        .to_string()
        .split("\"rollback\":")
        .skip(1)
        .find(|chunk| chunk.contains("rolled back to the previous"))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("no compose undo in the plan:\n{text}"));
    assert!(
        undo.contains("/var/universal/demo/.deliver/history.tsv"),
        "{undo}"
    );
    assert!(undo.contains("trollback"), "{undo}");
    assert!(
        undo.contains("$2==id &&") && undo.contains("{print 1; exit}"),
        "{undo}"
    );
    assert!(undo.contains("-v app='demo' -v svc='app'"), "{undo}");
}

#[cfg(unix)]
#[test]
fn a_rollback_is_recorded_in_history_and_verified() {
    let dir = tmpdir("rollback-recorded");
    let (root, cfg) = stepped_fixture(&dir, Some("test -L web"));
    let marker = root.join("checked");
    // The check runs against the restored release; prove it ran.
    let cfg_text = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("test -L web", &format!("touch {}", marker.display()));
    std::fs::write(&cfg, cfg_text).unwrap();

    let (code, text) = rollback_with(&dir, &cfg, &["-y"], "");
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(live_release_of(&root), "20260101-0900-aaa1111", "{text}");
    assert!(text.contains("Verifying the restored release"), "{text}");
    assert!(marker.exists(), "the verify check did not run:\n{text}");

    let history = std::fs::read_to_string(root.join(".deliver/history.tsv")).unwrap();
    let last = history.lines().last().unwrap();
    let fields: Vec<&str> = last.split('\t').collect();
    assert_eq!(fields[0], "3", "{history}");
    assert_eq!(fields[1], "20260101-0900-aaa1111", "{history}");
    assert_eq!(fields[2], "v0.1.0", "{history}");
    assert_eq!(fields[3], "aaa1111deadbeef00", "{history}");
    assert_eq!(fields[5], "rollback", "{history}");

    // `deliver history` tells the rollback from a re-deploy, and marks the
    // newest row for the live release, not the bad deploy above it.
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("history")
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&out.stdout);
    let rollback_row = shown
        .lines()
        .find(|l| l.contains("(rollback)"))
        .unwrap_or_else(|| panic!("no rollback row:\n{shown}"));
    assert!(rollback_row.contains("← live"), "{shown}");
    assert_eq!(shown.matches("← live").count(), 1, "{shown}");
}

#[cfg(unix)]
#[test]
fn a_rollback_whose_restored_release_fails_its_checks_exits_1() {
    let dir = tmpdir("rollback-unverified");
    let (root, cfg) = stepped_fixture(&dir, Some("false"));
    let (code, text) = rollback_with(&dir, &cfg, &["-y"], "");
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("the restored release did not pass"), "{text}");
    // The swap still landed; the exit code is about the proof.
    assert_eq!(live_release_of(&root), "20260101-0900-aaa1111", "{text}");
}

#[cfg(unix)]
#[test]
fn rollback_to_honours_dry_run() {
    let dir = tmpdir("rollback-to-dry-run");
    let root = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
    let cfg = files_config(&dir, &root);
    let (code, text) = rollback_with(
        &dir,
        &cfg,
        &["--to", "20260101-0900-aaa1111", "--dry-run"],
        "",
    );
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("nothing was changed on the target"), "{text}");
    assert_eq!(live_release_of(&root), "20260202-1000-bbb2222", "{text}");
}

#[cfg(unix)]
#[test]
fn rollback_to_refuses_a_deployer_that_keeps_no_release_directories() {
    // A local target, so the read succeeds and the refusal is about the
    // *layout* rather than about an unreachable host.
    let dir = tmpdir("rollback-to-compose");
    let root = dir.join("live");
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    std::fs::write(
        root.join(".deliver/history.tsv"),
        "1\t20260101-0900-aaa1111\tv0.1.0\taaa1111deadbeef00\t2026-01-01T09:00:00Z\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo:latest}}\n",
    )
    .unwrap();
    let cfg = write_config(
        &dir,
        &format!(
            r#"
version: 1
app: demo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  app:
    deployer: docker-compose
    config: {{file: docker-compose.yml}}
"#,
            root.display()
        ),
    );
    let out = rollback_to(&dir, &cfg, "20260101-0900-aaa1111");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    // Compose replaces containers in place: there is no symlink to repoint,
    // and the refusal has to say which command *does* work.
    assert!(text.contains("no release directories"), "{text}");
    assert!(text.contains("deliver rollback"), "{text}");
    assert!(text.contains("nothing was changed on the target"), "{text}");
}

// --- static/SPA detection (`deliver init` scaffolds `files` with `build`) ----
// `files.rs` has fully supported a build/build_dir/env step feeding the atomic
// release path for a long time, but `detect.rs` recognized no JavaScript
// project — so a whole common app class (deliveryboy's own `apps/web` among
// them) dead-ended at "No known deploy strategy detected".

fn spa_repo(
    name: &str,
    dir: &str,
    package_json: &str,
    lockfile: Option<&str>,
) -> std::path::PathBuf {
    let root = tmpdir(name);
    let base = if dir == "." {
        root.clone()
    } else {
        root.join(dir)
    };
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("package.json"), package_json).unwrap();
    if let Some(lock) = lockfile {
        std::fs::write(base.join(lock), "\n").unwrap();
    }
    root
}

const VITE_PKG: &str = r#"{
  "name": "web",
  "scripts": {"dev": "vite", "build": "vite build"},
  "devDependencies": {"vite": "^5.0.0"}
}"#;

#[test]
fn init_detects_a_vite_front_end_and_scaffolds_the_files_deployer() {
    let dir = spa_repo("init-spa-vite", ".", VITE_PKG, Some("package-lock.json"));
    let text = init_output(&dir, &["--host", "box.example.com", "--write"]);
    assert!(
        !text.contains("No known deploy strategy detected"),
        "{text}"
    );
    assert!(text.contains("Vite front-end"), "{text}");
    let yaml = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    assert!(yaml.contains("deployer: files"), "{yaml}");
    // A lockfile is present, so the reproducible install is the one to scaffold.
    assert!(yaml.contains("build: npm ci && npm run build"), "{yaml}");
    assert!(yaml.contains("src: dist"), "{yaml}");
    // `build_dir` defaults to the repo root — writing "." would scaffold a copy
    // of a default.
    assert!(!yaml.contains("build_dir:"), "{yaml}");
}

#[test]
fn a_front_end_in_a_subdirectory_gets_a_build_dir_and_a_prefixed_src() {
    let dir = spa_repo(
        "init-spa-subdir",
        "apps/web",
        VITE_PKG,
        Some("pnpm-lock.yaml"),
    );
    let text = init_output(&dir, &["--host", "box.example.com", "--write"]);
    assert!(text.contains("apps/web"), "{text}");
    let yaml = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    assert!(yaml.contains("build_dir: apps/web"), "{yaml}");
    assert!(yaml.contains("src: apps/web/dist"), "{yaml}");
    // The lockfile that is actually present decides the install command.
    assert!(
        yaml.contains("build: pnpm install --frozen-lockfile && pnpm run build"),
        "{yaml}"
    );
}

#[test]
fn the_scaffold_warns_that_build_time_variables_are_baked_into_the_bundle() {
    let dir = spa_repo(
        "init-spa-env-note",
        ".",
        VITE_PKG,
        Some("package-lock.json"),
    );
    let text = init_output(&dir, &["--host", "box.example.com"]);
    // The failure this scaffold exists to prevent: a missing VITE_* does not
    // fail the build, it ships the development default.
    assert!(text.contains("VITE_*"), "{text}");
    assert!(
        text.contains("silently ships the development default"),
        "{text}"
    );
}

#[test]
fn an_output_directory_that_exists_on_disk_beats_the_framework_default() {
    let dir = spa_repo(
        "init-spa-real-outdir",
        ".",
        r#"{"scripts": {"build": "webpack"}, "devDependencies": {"react-scripts": "^5"}}"#,
        Some("package-lock.json"),
    );
    // Create React App defaults to `build/`, but this repo has been built and
    // plainly writes to `dist/`. What is on disk is evidence; the default is a
    // guess.
    std::fs::create_dir_all(dir.join("dist")).unwrap();
    let yaml_text = init_output(&dir, &["--host", "box.example.com", "--write"]);
    let yaml = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    assert!(yaml.contains("src: dist"), "{yaml}\n{yaml_text}");
    // And with real evidence there is nothing to warn about.
    assert!(!yaml_text.contains("nothing is built yet"), "{yaml_text}");
}

#[test]
fn a_next_project_is_scaffolded_but_told_it_needs_a_static_export() {
    let dir = spa_repo(
        "init-spa-next",
        ".",
        r#"{"scripts": {"build": "next build"}, "dependencies": {"next": "^14", "vite": "^5"}}"#,
        None,
    );
    let text = init_output(&dir, &["--host", "box.example.com", "--write"]);
    // Next also depends on Vite in this fixture; answering "Vite" would
    // scaffold the wrong output directory.
    assert!(text.contains("Next.js front-end"), "{text}");
    assert!(text.contains("output: 'export'"), "{text}");
    let yaml = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    assert!(yaml.contains("src: out"), "{yaml}");
    // No lockfile at all, so `npm ci` would fail.
    assert!(
        yaml.contains("build: npm install && npm run build"),
        "{yaml}"
    );
}

#[test]
fn a_package_json_with_no_build_script_is_not_a_deployable_site() {
    let dir = spa_repo(
        "init-spa-no-build",
        ".",
        r#"{"scripts": {"test": "vitest"}, "devDependencies": {"vite": "^5"}}"#,
        None,
    );
    let text = init_output(&dir, &["--host", "box.example.com"]);
    // A package with nothing to build is tooling, not a site.
    assert!(text.contains("No known deploy strategy detected"), "{text}");
}

#[test]
fn a_hugo_sites_asset_pipeline_is_not_detected_as_a_second_front_end() {
    let dir = hugo_site_repo("init-spa-hugo");
    std::fs::write(
        dir.join("package.json"),
        r#"{"scripts": {"build": "tailwindcss -o static/app.css"}, "devDependencies": {"vite": "^5"}}"#,
    )
    .unwrap();
    let text = init_output(&dir, &["--host", "box.example.com", "--write"]);
    let yaml = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    assert!(yaml.contains("deployer: hugo"), "{yaml}");
    // One `web` service, not two — and no `files` deployer competing for it.
    assert!(!yaml.contains("deployer: files"), "{yaml}\n{text}");
}

#[test]
fn the_scaffolded_spa_config_is_a_config_the_cli_can_actually_load() {
    let dir = spa_repo(
        "init-spa-roundtrip",
        "apps/web",
        VITE_PKG,
        Some("yarn.lock"),
    );
    init_output(&dir, &["--host", "box.example.com", "--write"]);
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(dir.join(".deliver.yml"))
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// --- `deliver logs` ---------------------------------------------------------

#[test]
fn logs_json_preserves_lines_channels_and_failed_status() {
    let (dir, _) = logs_repo(
        "logs-json-lines",
        r#"  api:
    deployer: commands
    config: {steps: [{command: "true"}]}
    logs:
      command: |
        printf '%s\n' 'api-1 | hello "world"' ''
        printf 'last line'
        printf 'diagnostic\n' >&2
        exit 7
"#,
    );
    let out = run_in(&dir, &["logs", "--json"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let stdout: Vec<_> = rows
        .iter()
        .filter(|r| r["stream"] == "stdout")
        .map(|r| r["body"].as_str().unwrap())
        .collect();
    assert_eq!(stdout, ["api-1 | hello \"world\"", "", "last line"]);
    assert!(rows
        .iter()
        .any(|r| r["stream"] == "stderr" && r["body"] == "diagnostic"));
    for row in &rows {
        assert_eq!(row["resource"]["service.name"], "api");
        assert_eq!(row["resource"]["host.name"], "localhost");
        assert!(row["resource"].get("service.version").is_none());
        assert!(
            row["observed_time_unix_nano"]
                .as_str()
                .unwrap()
                .parse::<u128>()
                .unwrap()
                > 0
        );
    }
}

#[cfg(unix)]
#[test]
fn logs_json_uses_live_history_instead_of_the_local_version_or_latest_row() {
    let dir = tmpdir("logs-json-live-history");
    // History has a newer deploy, but the symlink still names the older one.
    let root = deployed_fixture(&dir, Some("20260101-0900-aaa1111"));
    let cfg = files_config(&dir, &root);
    let mut body = std::fs::read_to_string(&cfg).unwrap();
    body.push_str("    logs:\n      command: printf 'hello\\n'\n");
    std::fs::write(&cfg, body).unwrap();
    let read = || {
        deliver()
            .current_dir(&dir)
            .args(["--config", cfg.to_str().unwrap(), "logs", "--json"])
            .output()
            .unwrap()
    };
    let out = read();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["resource"]["service.version"], "v0.1.0");
    assert_eq!(row["resource"]["deployment.id"], "20260101-0900-aaa1111");
    assert_eq!(row["resource"]["vcs.revision"], "aaa1111deadbeef00");
    std::fs::remove_file(root.join(".deliver/history.tsv")).unwrap();
    let out = read();
    assert!(out.status.success());
    let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(row["resource"].get("service.version").is_none());
    assert!(row["resource"].get("deployment.id").is_none());
    assert!(row["resource"].get("vcs.revision").is_none());
}

#[test]
fn logs_json_tails_files_and_replaces_invalid_utf8() {
    let (dir, log) = logs_repo("logs-json-file", "  api:\n    deployer: commands\n    config: {steps: [{command: \"true\"}]}\n    logs:\n      files: [LOGPATH]\n");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("LOGPATH", log.to_str().unwrap());
    std::fs::write(cfg, body).unwrap();
    std::fs::write(log, b"discard\nlast\xff\r\n").unwrap();
    let out = run_in(&dir, &["logs", "--json", "--tail", "1"]);
    assert!(out.status.success());
    let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["body"], "last\u{fffd}\r");
}

#[test]
fn logs_json_redacts_resolved_values_before_json_escaping() {
    let (dir, log) = logs_repo("logs-json-redaction", "  api:\n    deployer: commands\n    config: {steps: [{command: \"true\"}]}\n    logs:\n      files: [LOGPATH]\n");
    let cfg = dir.join(".deliver.yml");
    let mut body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("LOGPATH", log.to_str().unwrap());
    body.push_str("secrets:\n  providers: [env]\n  define: [JSON_LOG_TOKEN]\n");
    std::fs::write(cfg, body).unwrap();
    let token = "synthetic-quoted-\"token\\value";
    std::fs::write(log, format!("value={token}\n")).unwrap();
    let out = deliver()
        .current_dir(&dir)
        .args(["logs", "--json"])
        .env("JSON_LOG_TOKEN", token)
        .output()
        .unwrap();
    assert!(out.status.success());
    let row: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(row["body"], "value=[redacted:JSON_LOG_TOKEN]");
    assert!(!String::from_utf8_lossy(&out.stderr).contains(token));
}

#[cfg(unix)]
#[test]
fn logs_json_follow_flushes_before_the_producer_exits_and_drains_both_pipes() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let (dir, _) = logs_repo(
        "logs-json-follow",
        r#"  api:
    deployer: commands
    config: {steps: [{command: "true"}]}
    logs:
      command: |
        printf 'first\n'
        i=0; while [ "$i" -lt 3000 ]; do printf 'stderr line %s padding padding padding padding\n' "$i" >&2; i=$((i+1)); done
        while [ ! -f 'RELEASE' ]; do sleep 0.05; done
        printf 'last\n'
"#,
    );
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("RELEASE", dir.join("release").to_str().unwrap());
    std::fs::write(cfg, body).unwrap();
    let mut child = deliver()
        .current_dir(&dir)
        .args(["logs", "--json", "--follow"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut count = 0;
        for line in BufReader::new(stdout).lines() {
            let row: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
            if row["body"] == "first" {
                tx.send(()).unwrap();
            }
            count += 1;
        }
        count
    });
    let first = rx.recv_timeout(std::time::Duration::from_secs(10));
    let running = child.try_wait().unwrap().is_none();
    // Release even on failure, so a failed assertion leaves no subprocess.
    std::fs::write(dir.join("release"), "").unwrap();
    let status = child.wait().unwrap();
    let count = reader.join().unwrap();
    assert!(first.is_ok(), "first line was not flushed");
    assert!(running, "producer exited before the release signal");
    assert!(status.success());
    assert_eq!(count, 3002);
}
//
// A `method: local` target runs the read through `sh` on this machine, so the
// whole path — collect the source, render the command, stream it — is exercised
// end to end without a remote host.

/// A repo with one service whose logs are a real file on disk.
fn logs_repo(name: &str, service_block: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = tmpdir(name);
    let log = dir.join("app.log");
    std::fs::write(&log, "first line\nsecond line\nthird line\n").unwrap();
    let body = format!(
        r#"
version: 1
app: demo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, dir: {dir}}}
services:
{service_block}
"#,
        dir = dir.display()
    );
    std::fs::write(dir.join(".deliver.yml"), body).unwrap();
    (dir, log)
}

#[test]
fn logs_tails_the_files_a_service_declares() {
    let (dir, log) = logs_repo(
        "logs-files",
        "  api:\n    deployer: commands\n    config: {steps: [{command: \"true\"}]}\n    logs:\n      files: [LOGPATH]\n",
    );
    // The fixture's placeholder, filled in now that the temp path is known.
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("LOGPATH", &log.display().to_string());
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["logs"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("second line"), "{stdout}");
    // The command it ran is announced, so what was read is never a mystery.
    assert!(stderr.contains("tail -n 50"), "{stderr}");
}

#[test]
fn logs_tail_flag_sets_the_line_count() {
    let (dir, log) = logs_repo(
        "logs-tail-n",
        "  api:\n    deployer: commands\n    config: {steps: [{command: \"true\"}]}\n    logs:\n      files: [LOGPATH]\n",
    );
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("LOGPATH", &log.display().to_string());
    std::fs::write(&cfg, body).unwrap();

    let out = run_in(&dir, &["logs", "--tail", "1"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("third line"), "{stdout}");
    assert!(!stdout.contains("first line"), "{stdout}");
}

fn secret_logs_repo(name: &str, source: &str) -> std::path::PathBuf {
    let (dir, log) = logs_repo(
        name,
        &format!("  api:\n    deployer: commands\n    config: {{steps: [{{command: \"true\"}}]}}\n    logs: {source}\n"),
    );
    std::fs::write(
        dir.join("test-secrets.env"),
        "LOG_TOKEN=synthetic-log-token-8741\n",
    )
    .unwrap();
    // End without a newline: the last record still needs scrubbing at EOF.
    std::fs::write(&log, "ordinary line\ntoken=synthetic-log-token-8741").unwrap();
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("LOGPATH", &log.display().to_string());
    std::fs::write(
        cfg,
        format!(
            "{body}\nsecrets:\n  providers: [{{file: test-secrets.env}}]\n  define: [LOG_TOKEN]\n"
        ),
    )
    .unwrap();
    dir
}

#[test]
fn logs_never_prints_a_resolved_secret_from_a_file() {
    let dir = secret_logs_repo("logs-secret-file", "{files: [LOGPATH]}");
    let out = run_in(&dir, &["logs"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(stdout, "ordinary line\ntoken=[redacted:LOG_TOKEN]");
    assert!(!stderr.contains("synthetic-log-token-8741"), "{stderr}");
}

#[test]
fn logs_scrubs_both_output_pipes_and_keeps_command_failure() {
    let dir = secret_logs_repo(
        "logs-secret-command",
        r#"{command: "cat app.log; cat app.log >&2; exit 7"}"#,
    );
    let out = run_in(&dir, &["logs"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert_eq!(stdout, "ordinary line\ntoken=[redacted:LOG_TOKEN]");
    assert!(
        stderr.contains("ordinary line\ntoken=[redacted:LOG_TOKEN]"),
        "{stderr}"
    );
    assert!(!stderr.contains("synthetic-log-token-8741"), "{stderr}");
}

#[test]
fn logs_follow_flushes_scrubbed_lines_before_the_command_exits() {
    use std::io::BufRead;
    use std::process::Stdio;
    use std::time::Duration;

    let dir = secret_logs_repo(
        "logs-secret-follow",
        r#"{command: "sh stream.sh {follow}"}"#,
    );
    std::fs::write(
        dir.join("stream.sh"),
        "[ \"$1\" = -f ] || exit 9\n\
         i=0; while [ \"$i\" -lt 4000 ]; do\n\
           printf 'stderr must drain while stdout is open: 012345678901234567890123456789\n' >&2\n\
           i=$((i + 1))\n\
         done\n\
         printf 'token=synthetic-log-'\n\
         sleep 0.05\n\
         printf 'token-8741\n'\n\
         while [ ! -f release ]; do sleep 0.05; done\n",
    )
    .unwrap();
    let mut child = deliver()
        .current_dir(&dir)
        .args(["logs", "--follow"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        let result = std::io::BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send((result, line));
    });
    // The producer cannot exit until the test receives the line: buffering the
    // whole command's output would time out here. Always clean up on failure.
    let received = rx.recv_timeout(Duration::from_secs(10));
    let still_running = child.try_wait().unwrap().is_none();
    std::fs::write(dir.join("release"), "done").unwrap();
    if received.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    reader.join().unwrap();
    let (result, line) = received.expect("a line must arrive before the command exits");
    result.unwrap();
    assert!(still_running);
    assert!(status.success());
    assert_eq!(line, "token=[redacted:LOG_TOKEN]\n");
}

#[test]
fn a_service_that_cannot_say_where_its_logs_are_says_so() {
    let (dir, _) = logs_repo(
        "logs-unknown",
        "  site:\n    deployer: hugo\n    config: {source: apps/web}\n",
    );
    let out = run_in(&dir, &["logs"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Usage error, not "no logs": nothing was read, and a script must be able
    // to tell an empty log from a config that never said where to look.
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("does not say where its logs are"),
        "{stderr}"
    );
    assert!(stderr.contains("`logs:` block"), "{stderr}");
}

#[test]
fn a_compose_service_is_tailed_with_the_project_the_deploy_started() {
    let dir = compose_repo("logs-compose", "");
    let out = run_in(&dir, &["logs", "--tail", "7"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The exit status depends on whether docker is on this machine; what the
    // test pins is that the command is the deploy's own compose invocation.
    assert!(
        stderr.contains("-p demo logs --no-color --tail 7"),
        "{stderr}"
    );
    assert!(stderr.contains("-f docker-compose.yml"), "{stderr}");
    assert!(stderr.contains("cd '/var/universal/demo'"), "{stderr}");
}

#[test]
fn a_logs_block_overrides_what_the_deployer_declares() {
    let dir = tmpdir("logs-override");
    let log = dir.join("access.log");
    std::fs::write(&log, "GET / 200\n").unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services: {app: {image: demo:latest}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, dir: {dir}}}
services:
  app:
    deployer: docker-compose
    config: {{files: [docker-compose.yml]}}
    logs:
      files: [{log}]
"#,
            dir = dir.display(),
            log = log.display()
        ),
    )
    .unwrap();
    let out = run_in(&dir, &["logs"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("GET / 200"), "{stdout}");
    assert!(!stderr.contains("docker compose"), "{stderr}");
}

#[test]
fn follow_refuses_to_interleave_several_services() {
    let dir = tmpdir("logs-follow-many");
    std::fs::write(dir.join("a.log"), "a\n").unwrap();
    std::fs::write(dir.join("b.log"), "b\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, dir: {dir}}}
services:
  one:
    deployer: commands
    config: {{steps: [{{command: "true"}}]}}
    logs: {{files: [{dir}/a.log]}}
  two:
    deployer: commands
    config: {{steps: [{{command: "true"}}]}}
    logs: {{files: [{dir}/b.log]}}
"#,
            dir = dir.display()
        ),
    )
    .unwrap();
    let out = run_in(&dir, &["logs", "--follow"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("one service at a time"), "{stderr}");
    assert!(stderr.contains("--service"), "{stderr}");
}

#[test]
fn a_logs_block_must_name_exactly_one_source() {
    let dir = tmpdir("logs-schema");
    let base = |block: &str| {
        format!(
            r#"
version: 1
app: demo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, dir: {dir}}}
services:
  api:
    deployer: commands
    config: {{steps: [{{command: "true"}}]}}
    logs: {block}
"#,
            dir = dir.display()
        )
    };
    for (block, needle) in [
        ("{}", "needs one of"),
        ("{unit: api, files: [/var/log/a.log]}", "use exactly one"),
    ] {
        std::fs::write(dir.join(".deliver.yml"), base(block)).unwrap();
        let out = run_in(&dir, &["validate"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{block}: {stderr}");
        assert!(stderr.contains(needle), "{block}: {stderr}");
    }
}

/// A vhost whose `server_name` and cert path both come from a `render:`
/// placeholder — the shape that had certbot provisioning the placeholder.
fn rendered_domain_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server {\n    listen 443 ssl;\n    server_name __SITE_DOMAIN__;\n    \
         ssl_certificate /etc/letsencrypt/live/__SITE_DOMAIN__/fullchain.pem;\n    \
         ssl_certificate_key /etc/letsencrypt/live/__SITE_DOMAIN__/privkey.pem;\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: example
defaults: {target: production}
targets:
  production: {host: example.md, user: root, dir: /var/universal/example}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/site.conf
      ssl: true
      render:
        __SITE_DOMAIN__: site.example.md
"#,
    )
    .unwrap();
    dir
}

#[test]
fn certs_are_provisioned_for_the_rendered_domain_not_the_placeholder() {
    let dir = rendered_domain_repo("nginx-cert-rendered");
    let out = run_in(&dir, &["plan"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Asking Let's Encrypt for `__SITE_DOMAIN__` is not a no-op: the name is
    // refused, and failed authorizations are rate-limited, so a repeated deploy
    // can lock the account out of issuing the real certificate.
    assert!(
        !text.contains("__SITE_DOMAIN__"),
        "certbot steps still carry the placeholder:\n{text}"
    );
    assert!(text.contains("-d site.example.md"), "{text}");
    assert!(text.contains("--cert-name site.example.md"), "{text}");
}

#[test]
fn a_vhost_with_no_render_block_still_reads_the_conf_from_disk() {
    let dir = tmpdir("nginx-cert-no-render");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server {\n    listen 443 ssl;\n    server_name plain.example.md;\n    \
         ssl_certificate /etc/letsencrypt/live/plain.example.md/fullchain.pem;\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: example
defaults: {target: production}
targets:
  production: {host: example.md, user: root, dir: /var/universal/example}
services:
  nginx:
    deployer: nginx-vhost
    config: {conf: nginx/site.conf, ssl: true}
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["plan"]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("-d plain.example.md"), "{text}");
    assert!(text.contains("--cert-name plain.example.md"), "{text}");
}

// ---------------------------------------------------------------------------
// `deliver fleet` — one command across the repos in `deliver.fleet.yml`.
//
// The fleet is a loop over the per-repo commands, so these build a real
// directory of real repos and run the real binary against them. Everything
// deploys to a `method: local` target, which makes even a non-dry-run fleet
// deploy exercisable with no network and no server.

/// A fleet root holding `deliver.fleet.yml`, listing `repos` by relative path.
fn fleet_root(name: &str, repos: &[&str]) -> std::path::PathBuf {
    let dir = tmpdir(name);
    let listed: String = repos
        .iter()
        .map(|r| format!("  - ./{r}\n"))
        .collect::<Vec<_>>()
        .join("");
    std::fs::write(
        dir.join("deliver.fleet.yml"),
        format!("version: 1\nrepos:\n{listed}"),
    )
    .unwrap();
    dir
}

/// A repo inside a fleet that deploys one file to a directory of its own, and
/// whose `before:` step copies a repo-local file — so a run from the wrong
/// working directory fails loudly instead of shipping the wrong repo.
fn fleet_repo(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("dest")).unwrap();
    std::fs::write(dir.join("payload.txt"), format!("{name}\n")).unwrap();
    std::fs::write(dir.join("marker.txt"), format!("i am {name}\n")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: {name}
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {}}}
services:
  ship:
    deployer: files
    before: [{{command: "cp marker.txt {}"}}]
    config: {{src: payload.txt}}
"#,
            dir.join("dest").display(),
            sh_path(&dir.join("dest").join("proof.txt"))
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    dir
}

/// Take `payload.txt` out of the release a fleet repo deploys: committed, and
/// `v1.0.0` moved onto that commit. A deploy ships its commit, so deleting
/// the file from the checkout alone would change nothing.
fn drop_payload_from_release(repo: &std::path::Path) {
    std::fs::remove_file(repo.join("payload.txt")).unwrap();
    commit_all(repo, "drop the payload");
    git_in(repo, &["tag", "-f", "v1.0.0"]);
}

/// Does the fleet summary carry this line? The name column is padded to the
/// widest repo name, so match on the words rather than on the spacing.
fn summary_says(text: &str, repo: &str, state: &str) -> bool {
    text.lines().any(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some(at) = words.iter().position(|w| *w == repo) else {
            return false;
        };
        words[at + 1..].join(" ") == state
    })
}

fn fleet_text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn fleet_deploy_runs_each_repo_in_its_own_directory() {
    let root = fleet_root("fleet-deploy", &["alpha", "beta"]);
    let alpha = fleet_repo(&root, "alpha");
    let beta = fleet_repo(&root, "beta");

    let out = run_in(&root, &["fleet", "deploy", "-y"]);
    let text = fleet_text(&out);
    assert!(out.status.success(), "{text}");

    // Each repo's relative `before:` step resolved against that repo (a clean
    // copy of its commit), and each shipped its own payload — the property the
    // whole loop rests on.
    for (dir, name) in [(&alpha, "alpha"), (&beta, "beta")] {
        let proof = std::fs::read_to_string(dir.join("dest").join("proof.txt"))
            .unwrap_or_else(|e| panic!("{name} did not run in its own directory: {e}\n{text}"));
        assert_eq!(proof, format!("i am {name}\n"), "{text}");
    }
    assert!(text.contains("Fleet summary"), "{text}");
    for name in ["alpha", "beta"] {
        assert!(summary_says(&text, name, "ok"), "{text}");
    }
}

#[test]
fn fleet_deploy_stops_at_the_first_failure() {
    let root = fleet_root("fleet-stop", &["alpha", "beta"]);
    let alpha = fleet_repo(&root, "alpha");
    fleet_repo(&root, "beta");
    // alpha ships a file that is not there: it fails before the target is
    // touched, which is exactly the shape a fleet must not deploy past.
    drop_payload_from_release(&alpha);

    let out = run_in(&root, &["fleet", "deploy", "-y"]);
    let text = fleet_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(summary_says(&text, "beta", "not attempted"), "{text}");
    assert!(text.contains("--keep-going"), "{text}");
    // Nothing ran in beta at all.
    assert!(!root.join("beta/dest/proof.txt").exists(), "{text}");
}

#[test]
fn fleet_deploy_keeps_going_when_asked() {
    let root = fleet_root("fleet-keep-going", &["alpha", "beta"]);
    let alpha = fleet_repo(&root, "alpha");
    fleet_repo(&root, "beta");
    drop_payload_from_release(&alpha);

    let out = run_in(&root, &["fleet", "deploy", "-y", "--keep-going"]);
    let text = fleet_text(&out);
    // The fleet still reports the failure, but beta got its turn.
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(summary_says(&text, "beta", "ok"), "{text}");
    assert!(root.join("beta/dest/proof.txt").exists(), "{text}");
}

#[test]
fn fleet_preflight_reports_every_repo_in_one_pass() {
    let root = fleet_root("fleet-preflight", &["alpha", "beta"]);
    fleet_repo(&root, "alpha");
    let beta = fleet_repo(&root, "beta");
    std::fs::remove_file(beta.join("payload.txt")).unwrap();

    let out = run_in(&root, &["fleet", "preflight"]);
    let text = fleet_text(&out);
    // A read never stops early: the point of asking the fleet is the whole answer.
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(summary_says(&text, "alpha", "ok"), "{text}");
    assert!(summary_says(&text, "beta", "failed (exit 2)"), "{text}");
    assert!(!text.contains("not attempted"), "{text}");
}

#[test]
fn fleet_narrows_to_the_repos_named() {
    let root = fleet_root("fleet-narrow", &["alpha", "beta"]);
    fleet_repo(&root, "alpha");
    fleet_repo(&root, "beta");

    let out = run_in(&root, &["fleet", "--repo", "beta", "deploy", "-y"]);
    let text = fleet_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(root.join("beta/dest/proof.txt").exists(), "{text}");
    assert!(!root.join("alpha/dest/proof.txt").exists(), "{text}");
    assert!(!text.contains("alpha"), "{text}");
}

#[test]
fn fleet_refuses_a_repo_selector_that_matches_nothing() {
    let root = fleet_root("fleet-typo", &["alpha"]);
    fleet_repo(&root, "alpha");

    let out = run_in(&root, &["fleet", "--repo", "alhpa", "preflight"]);
    let text = fleet_text(&out);
    // Running the fleet minus a repo the operator thinks is in it would be the
    // worst possible answer, so a typo stops the run and names what is listed.
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("no repo named alhpa"), "{text}");
    assert!(text.contains("lists: alpha"), "{text}");
    assert!(!root.join("alpha/dest/proof.txt").exists(), "{text}");
}

#[test]
fn fleet_skips_a_repo_with_no_config_and_still_answers_for_the_others() {
    let root = fleet_root("fleet-no-config", &["alpha", "bare", "gone"]);
    fleet_repo(&root, "alpha");
    std::fs::create_dir_all(root.join("bare")).unwrap();

    let out = run_in(&root, &["fleet", "preflight"]);
    let text = fleet_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(summary_says(&text, "alpha", "ok"), "{text}");
    assert!(text.contains("skipped — no .deliver.yml"), "{text}");
    assert!(text.contains("is not a directory"), "{text}");
}

#[cfg(unix)]
#[test]
fn fleet_status_reads_back_every_repo() {
    let root = fleet_root("fleet-status", &["alpha", "beta"]);
    for name in ["alpha", "beta"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let live = deployed_fixture(&dir, Some("20260202-1000-bbb2222"));
        std::fs::write(
            dir.join(".deliver.yml"),
            format!(
                r#"
version: 1
app: {name}
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  web:
    deployer: files
    config: {{src: site, remote_subdir: web}}
"#,
                live.display()
            ),
        )
        .unwrap();
    }

    let out = run_in(&root, &["fleet", "status"]);
    let text = fleet_text(&out);
    assert!(out.status.success(), "{text}");
    // Both repos answered, and the banner was printed once rather than per repo.
    assert_eq!(
        text.matches("v0.2.0 · 20260202-1000-bbb2222").count(),
        2,
        "{text}"
    );
    assert_eq!(text.matches("Delivery Boy CLI v").count(), 1, "{text}");
    assert!(
        summary_says(&text, "alpha", "ok") && summary_says(&text, "beta", "ok"),
        "{text}"
    );
}

#[test]
fn the_fleet_file_is_found_by_walking_up_from_inside_a_repo() {
    let root = fleet_root("fleet-walkup", &["alpha"]);
    let alpha = fleet_repo(&root, "alpha");

    // A repo root has a `.git` — config discovery stops there, fleet discovery
    // must not, because the fleet file lives above the repos it lists.
    let out = run_in(&alpha, &["fleet", "preflight"]);
    let text = fleet_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("deliver.fleet.yml"), "{text}");
    assert!(summary_says(&text, "alpha", "ok"), "{text}");
}

#[test]
fn fleet_explains_a_missing_fleet_file() {
    let dir = tmpdir("fleet-missing");
    let out = run_in(&dir, &["fleet", "status"]);
    let text = fleet_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("no fleet file found"), "{text}");
    assert!(
        text.contains("repos:"),
        "the error shows the file's shape: {text}"
    );
}

#[test]
fn fleet_refuses_a_single_repo_config_flag() {
    let root = fleet_root("fleet-config-flag", &["alpha"]);
    fleet_repo(&root, "alpha");

    let out = run_in(
        &root,
        &["--config", "alpha/.deliver.yml", "fleet", "status"],
    );
    let text = fleet_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("cannot be used with `fleet`"), "{text}");
}

#[test]
fn an_empty_fleet_file_is_an_error_not_an_empty_run() {
    let dir = tmpdir("fleet-empty");
    std::fs::write(dir.join("deliver.fleet.yml"), "version: 1\nrepos: []\n").unwrap();
    let out = run_in(&dir, &["fleet", "status"]);
    let text = fleet_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("`repos:` is empty"), "{text}");
}

#[test]
fn a_fleet_file_from_a_later_version_is_refused() {
    let dir = tmpdir("fleet-version");
    std::fs::write(dir.join("deliver.fleet.yml"), "version: 2\nrepos: [./x]\n").unwrap();
    let out = run_in(&dir, &["fleet", "status"]);
    let text = fleet_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("unsupported version 2"), "{text}");
}

// ---------------------------------------------------------------------------
// Scaffolded `verify:` blocks.
//
// A failed verify check fails the deploy and triggers the rollback `exec.rs`
// unwinds, so a service with none can never roll itself back. `init` used to
// scaffold one for exactly two deployers, and the one it did write hardcoded
// `url: https://EXAMPLE/` — a check that fails every release until someone
// edits it, which is worse than no check at all. These pin both halves: every
// deployer gets a default, and every default is derived from something `init`
// was actually told.

/// Schema errors for a YAML config, against what `deliver schema` prints.
fn schema_errors(yaml: &str) -> Vec<String> {
    let out = deliver().arg("schema").output().unwrap();
    assert!(out.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let validator = jsonschema::draft7::new(&schema).unwrap();
    let yaml: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let instance = serde_json::to_value(yaml).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&instance)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    errors
}

#[test]
fn schema_prints_the_json_schema_without_a_config() {
    let dir = tmpdir("schema-anywhere");
    let out = run_in(&dir, &["schema"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let schema: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(schema["$id"], "https://deliveryboy.app/schema/v1.json");
    assert_eq!(schema["title"], ".deliver.yml");
}

/// Write the scaffold `init` proposes, then prove the config it wrote is one
/// the CLI accepts: a verify block that does not round-trip is a trap.
fn scaffold_and_validate(dir: &std::path::Path, extra: &[&str]) -> String {
    let mut cmd = deliver();
    cmd.args(["init", "--write", "--path"])
        .arg(dir)
        .args(extra)
        .stdin(std::process::Stdio::null());
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();

    // The editor sees the same file the CLI does: the modeline points it at the
    // schema, and the scaffold satisfies that schema.
    assert!(
        written.starts_with(
            "# yaml-language-server: $schema=https://deliveryboy.app/schema/v1.json\n"
        ),
        "{written}"
    );
    let errors = schema_errors(&written);
    assert!(
        errors.is_empty(),
        "the scaffold fails the schema: {errors:#?}\n{written}"
    );

    let check = run_in(dir, &["validate"]);
    assert!(
        check.status.success(),
        "the scaffold does not validate:\n{written}\n{}",
        String::from_utf8_lossy(&check.stderr)
    );
    written
}

#[test]
fn the_scaffolded_verify_url_is_the_host_init_was_given_not_example() {
    let dir = hugo_repo("verify-url");
    let written = scaffold_and_validate(&dir, &["--host", "demo.example.com"]);
    assert!(
        !written.contains("EXAMPLE"),
        "a check that fails every good release:\n{written}"
    );
    assert!(
        written.contains("url: https://demo.example.com/"),
        "{written}"
    );
    // And it survives compilation into a real step.
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("verify http https://demo.example.com/"),
        "{text}"
    );
}

#[test]
fn a_compose_service_is_scaffolded_with_a_container_up_probe() {
    let dir = compose_only_repo("verify-compose", COMPOSE_WITH_DB);
    let written =
        scaffold_and_validate(&dir, &["--host", "demo.example.com", "--dir", "/srv/demo"]);
    // The probe is built from the same -f files and -p project the deployer
    // will bring the project up with, so it cannot drift from what was started.
    assert!(
        written.contains("remote_command: cd /srv/demo &&"),
        "{written}"
    );
    assert!(written.contains("-f docker-compose.yml"), "{written}");
    assert!(
        written.contains(&format!(
            "-p {} ",
            dir.file_name().unwrap().to_string_lossy()
        )),
        "{written}"
    );
    assert!(
        written.contains("ps --status running -q | grep -q ."),
        "{written}"
    );
}

#[test]
fn the_compose_probe_says_it_runs_docker_as_the_deploy_user() {
    let dir = compose_only_repo("verify-compose-note", COMPOSE_WITH_DB);
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    // The one thing the scaffold cannot know about its own probe, said next to
    // the evidence rather than guessed at inside the check.
    assert!(text.contains("docker group"), "{text}");
    assert!(text.contains("fail a good release"), "{text}");
}

#[test]
fn a_front_end_files_service_is_scaffolded_with_a_check() {
    let dir = tmpdir("verify-files");
    std::fs::write(
        dir.join("package.json"),
        r#"{"name":"site","scripts":{"build":"vite build"},"devDependencies":{"vite":"^5"}}"#,
    )
    .unwrap();
    let written = scaffold_and_validate(&dir, &["--host", "demo.example.com"]);
    assert!(written.contains("deployer: files"), "{written}");
    assert!(
        written.contains("url: https://demo.example.com/"),
        "{written}"
    );
    // A files service is usually one app under a host serving several, so the
    // path is the part the scaffold says it is guessing at.
    let text = init_output(&dir, &["--host", "demo.example.com"]);
    assert!(text.contains("remote_subdir"), "{text}");
}

#[test]
fn a_macos_service_verifies_the_appcast_it_just_uploaded() {
    let dir = tmpdir("verify-macos");
    std::fs::create_dir_all(dir.join("apps/macos/Demo.xcodeproj")).unwrap();
    let written = scaffold_and_validate(&dir, &["--host", "demo.example.com"]);
    // Exact, not a guess: the check names the same URL the appcast block does,
    // read out of that block so the two cannot drift apart.
    assert!(
        written.contains("url: https://demo.example.com/download/mac/appcast.xml"),
        "{written}"
    );
    assert_eq!(
        written
            .matches("https://demo.example.com/download/mac/appcast.xml")
            .count(),
        2,
        "the check should quote the appcast block, not invent a URL:\n{written}"
    );
}

#[test]
fn plan_says_which_services_ship_without_a_verification_step() {
    let dir = tmpdir("verify-blind");
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: blind
defaults: {target: production}
targets:
  production: {host: box.example.com, dir: /var/universal/blind}
services:
  migrate:
    deployer: commands
    config: {steps: [{ssh: "echo migrating"}]}
  checked:
    deployer: commands
    needs: [migrate]
    config: {steps: [{ssh: "echo ok"}]}
    verify: [{remote_command: "true"}]
"#,
    )
    .unwrap();
    let out = run_in(&dir, &["plan"]);
    let text = fleet_text(&out);
    assert!(out.status.success(), "{text}");
    // Named, so a blind release is a decision rather than an oversight.
    assert!(text.contains("no verification step: migrate"), "{text}");
    assert!(
        !text.contains("no verification step: migrate, checked")
            && !text.contains("checked, migrate"),
        "the verified service should not be listed:\n{text}"
    );
    assert!(text.contains("cannot roll itself back"), "{text}");
}

#[test]
fn plan_says_nothing_about_verification_when_every_service_has_it() {
    let dir = hugo_repo("verify-quiet");
    scaffold_and_validate(&dir, &["--host", "demo.example.com"]);
    let out = run_in(&dir, &["plan"]);
    let text = fleet_text(&out);
    assert!(
        !text.contains("no verification step"),
        "the scaffold verifies every service it writes:\n{text}"
    );
}

// ---------------------------------------------------------------------------
// The advisory deploy lock. The whole point is what happens when two runs reach
// the same target, so these drive a `method: local` target — the "remote" is
// this machine, which makes the real acquire/refuse/release path exercisable
// with no server and no second process.

/// Where `deliver` will look for the lock of a `local_deploy_repo` target.
fn lock_dir(repo: &std::path::Path) -> std::path::PathBuf {
    let dest = repo.join("dest");
    repo.join(format!("{}.deliver-lock", dest.display()))
}

/// Pretend another run holds the lock, `age` seconds ago on this machine's clock.
fn hold_lock(repo: &std::path::Path, age: u64) {
    let dir = lock_dir(repo);
    std::fs::create_dir_all(&dir).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        dir.join("owner"),
        format!(
            "owner=someone@otherbox\npid=4242\nservices=ship\nrelease=v9.9.9\n\
             deploy=20260101-fff9999\nstarted_at=2026-01-01T00:00:00Z\n\
             started_epoch={}\n",
            now - age
        ),
    )
    .unwrap();
}

#[test]
fn a_deploy_refuses_while_another_run_holds_the_target() {
    let dir = local_deploy_repo("lock-busy");
    git_init_tagged(&dir, "v1.0.0");
    hold_lock(&dir, 120);

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("a deploy is already running"), "{text}");
    assert!(text.contains("someone@otherbox (pid 4242)"), "{text}");
    assert!(text.contains("v9.9.9"), "{text}");
    assert!(text.contains("2m ago"), "{text}");
    assert!(
        text.contains("nothing was built, shipped, or changed"),
        "{text}"
    );
    // The refusal must leave the other run's lock exactly as it found it.
    assert!(lock_dir(&dir).join("owner").is_file(), "{text}");
    // And nothing can have shipped.
    assert!(!dir.join("dest/payload.txt").exists(), "{text}");
}

#[test]
fn a_finished_deploy_gives_the_lock_back() {
    let dir = local_deploy_repo("lock-release");
    git_init_tagged(&dir, "v1.0.0");

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("Deploy lock"), "{text}");
    assert!(text.contains("locked"), "{text}");
    assert!(
        !lock_dir(&dir).exists(),
        "the lock outlived the deploy:\n{text}"
    );
}

#[test]
fn a_lock_older_than_the_stale_window_is_taken_over() {
    let dir = local_deploy_repo("lock-stale");
    git_init_tagged(&dir, "v1.0.0");
    hold_lock(&dir, 7_200); // two hours: past the one-hour default

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("took over an abandoned lock"), "{text}");
    assert!(!lock_dir(&dir).exists(), "{text}");
}

#[test]
fn a_stale_window_of_zero_never_takes_a_lock_over() {
    let dir = local_deploy_repo("lock-nostale");
    // The same repo, with the takeover disabled on the target.
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace("dir: ", "lock: {stale_after: 0}, dir: "),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    hold_lock(&dir, 7_200);

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("a deploy is already running"), "{text}");
}

#[test]
fn force_takes_a_lock_another_run_still_holds() {
    let dir = local_deploy_repo("lock-force");
    git_init_tagged(&dir, "v1.0.0");
    hold_lock(&dir, 60);

    let out = run_in(&dir, &["deploy", "--version", "2.0.0", "--force"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(!lock_dir(&dir).exists(), "{text}");
}

#[test]
fn a_dry_run_is_not_gated_on_someone_elses_release() {
    let dir = local_deploy_repo("lock-dryrun");
    git_init_tagged(&dir, "v1.0.0");
    hold_lock(&dir, 60);

    let out = run_in(&dir, &["deploy", "--dry-run", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("a deploy is already running"), "{text}");
    // A preview must not disturb the lock it did not take.
    assert!(lock_dir(&dir).join("owner").is_file(), "{text}");
}

#[test]
fn a_failed_deploy_still_gives_the_lock_back() {
    let dir = tmpdir("lock-failed");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {}}}
services:
  ship:
    deployer: commands
    config:
      steps:
        - command: "exit 3"
"#,
            dest.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        !lock_dir(&dir).exists(),
        "a failed deploy left the target locked:\n{text}"
    );
}

/// Staleness is the age of `started_epoch`, and nothing used to rewrite it,
/// so a release that ran longer than `lock.stale_after` was "abandoned" by
/// definition while it was still live. The lock is now refreshed before every
/// step: after a step long enough to matter, the stamp has moved.
///
/// A real local deploy, so `#[cfg(unix)]` like the others: the repo-local
/// paths in the config and the step commands are not shell-safe on Windows
/// (the open 2026-09-30 item).
#[cfg(unix)]
#[test]
fn a_running_release_keeps_its_lock_fresh() {
    let dir = tmpdir("lock-refresh");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dir.join(".gitignore"), "dest*\nowner-at-*\n").unwrap();
    let owner = lock_dir(&dir).join("owner");
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {dest}, lock: {{stale_after: 2}}}}
services:
  ship:
    deployer: commands
    config:
      steps:
        - command: "cp {owner} {dir}/owner-at-1"
        - command: "sleep 2"
        - command: "cp {owner} {dir}/owner-at-3"
"#,
            dest = dest.display(),
            owner = owner.display(),
            dir = dir.display(),
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");

    let out = run_in(&dir, &["deploy", "-y", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    let epoch = |name: &str| -> u64 {
        std::fs::read_to_string(dir.join(name))
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("started_epoch="))
            .expect("owner file carries a stamp")
            .trim()
            .parse()
            .unwrap()
    };
    let (at_first, at_third) = (epoch("owner-at-1"), epoch("owner-at-3"));
    assert!(
        at_third >= at_first + 2,
        "the stamp was not refreshed before step 3: {at_first} → {at_third}\n{text}"
    );
    assert!(
        !lock_dir(&dir).exists(),
        "the lock was still released:\n{text}"
    );
}

/// A lock another run took over as stale belongs to that run now. Releasing
/// it at the end of the first run used to leave the second run deploying
/// unlocked, without a word from either.
///
/// A real local deploy, so `#[cfg(unix)]` like the others: the repo-local
/// paths in the config and the step commands are not shell-safe on Windows
/// (the open 2026-09-30 item).
#[cfg(unix)]
#[test]
fn a_lock_taken_over_during_the_release_is_left_in_place() {
    let dir = tmpdir("lock-taken-over");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dir.join(".gitignore"), "dest*\n").unwrap();
    let owner = lock_dir(&dir).join("owner");
    // The step stands in for the other run: it overwrites the owner file the
    // way a stale takeover does, naming its own deploy id.
    std::fs::write(
        dir.join("takeover.sh"),
        format!(
            "printf 'owner=someone@otherbox\\npid=4242\\nservices=ship\\nrelease=v9.9.9\\n\
             deploy=20260101-fff9999\\nstarted_at=2026-01-01T00:00:00Z\\nstarted_epoch=%s\\n' \
             \"$(date -u +%s)\" > {}\n",
            owner.display()
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {}}}
services:
  ship:
    deployer: commands
    config:
      steps:
        - command: "sh takeover.sh"
"#,
            dest.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");

    let out = run_in(&dir, &["deploy", "-y", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    let held = std::fs::read_to_string(&owner).unwrap_or_default();
    assert!(
        held.contains("deploy=20260101-fff9999"),
        "the other run's lock was removed from under it:\n{held}\n{text}"
    );
    assert!(
        text.contains("is now held by another run (deploy 20260101-fff9999)"),
        "{text}"
    );
    assert!(text.contains("Left in place"), "{text}");
}

#[test]
fn a_rollback_contends_for_the_same_lock_as_a_deploy() {
    let dir = local_deploy_repo("lock-rollback");
    // A release-based service, so there is something to roll back: a config
    // with no undo at all is told so before any lock is contended.
    std::fs::create_dir_all(dir.join("site")).unwrap();
    std::fs::write(dir.join("site/index.html"), "hi\n").unwrap();
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace("{src: payload.txt}", "{src: site, remote_subdir: web}"),
    )
    .unwrap();
    // And a release before the live one, or the rollback is refused as having
    // nowhere to go before it reaches the lock.
    let releases = dir.join("dest/releases");
    std::fs::create_dir_all(releases.join("20260101-0900-aaa1111")).unwrap();
    std::fs::write(
        releases.join(".deliver-previous"),
        format!("{}\n", releases.join("20260101-0900-aaa1111").display()),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    hold_lock(&dir, 90);

    let out = run_in(&dir, &["rollback", "-y"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(text.contains("a deploy is already running"), "{text}");
    assert!(text.contains("nothing on the target was changed"), "{text}");
    assert!(lock_dir(&dir).join("owner").is_file(), "{text}");
}

#[test]
fn a_lock_taken_before_a_busy_one_is_given_straight_back() {
    // Two targets, the second already held: the first must not be left locked
    // by the run that refused.
    let dir = tmpdir("lock-partial");
    std::fs::write(dir.join("payload.txt"), "hi\n").unwrap();
    let one = dir.join("one");
    let two = dir.join("two");
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: one}}
targets:
  one: {{method: local, dir: {}}}
  two: {{method: local, dir: {}}}
services:
  a:
    deployer: files
    config: {{src: payload.txt}}
  b:
    deployer: files
    target: two
    needs: [a]
    config: {{src: payload.txt}}
"#,
            one.display(),
            two.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");

    let held = dir.join(format!("{}.deliver-lock", two.display()));
    std::fs::create_dir_all(&held).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        held.join("owner"),
        format!("owner=someone@otherbox\nstarted_epoch={now}\n"),
    )
    .unwrap();

    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        !dir.join(format!("{}.deliver-lock", one.display())).exists(),
        "the first target stayed locked after the run refused:\n{text}"
    );
    assert!(held.join("owner").is_file(), "{text}");
}

// ---------------------------------------------------------------------------
// `deliver init --from-workflow`: scaffold from the GitHub Actions workflow an
// app already deploys with. The scaffold has to be a config the CLI accepts
// unedited, and every step it could not carry over has to be named.

const DEPLOY_WORKFLOW: &str = r#"name: Deploy
on:
  push:
    tags: ['v*']
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
      - run: npm ci
      - name: Publish sourcemaps
        run: ./scripts/sentry.sh ${{ github.sha }}
  deploy:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - uses: appleboy/ssh-action@v1
        with:
          host: app.example.com
          username: deploy
          port: 2222
          key: ${{ secrets.SSH_KEY }}
          script: |
            cd /srv/demo
            echo "$API_TOKEN" > /dev/null
            docker compose up -d
          envs: ${{ secrets.API_TOKEN }}
      - uses: slackapi/slack-github-action@v1
"#;

fn workflow_repo(name: &str, workflow: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    std::fs::write(dir.join(".github/workflows/deploy.yml"), workflow).unwrap();
    dir
}

#[test]
fn init_from_workflow_scaffolds_a_config_the_cli_accepts() {
    let dir = workflow_repo("init-workflow", DEPLOY_WORKFLOW);
    let written = scaffold_and_validate(&dir, &["--from-workflow", ".github/workflows/deploy.yml"]);

    // The target comes from the ssh action's literal connection details.
    assert!(written.contains("host: app.example.com"), "{written}");
    assert!(written.contains("user: deploy"), "{written}");
    assert!(written.contains("port: 2222"), "{written}");
    // run: → command, the ssh script → one ssh step, job needs → service needs.
    assert!(written.contains("- command: npm ci"), "{written}");
    assert!(
        written.contains("- ssh: |\n            cd /srv/demo\n"),
        "{written}"
    );
    assert!(written.contains("needs: [build]"), "{written}");
    // on.push.tags → a tag release.
    assert!(written.contains("versioning:\n  from: tag"), "{written}");
    // The app secret is declared; the ssh key the runner used is not — deliver
    // connects with the operator's own ssh config.
    assert!(written.contains("- API_TOKEN"), "{written}");
    assert!(!written.contains("SSH_KEY"), "{written}");
    // Nothing from a runner-only expression leaks into a step.
    assert!(!written.contains("${{"), "{written}");

    let planned = run_in(&dir, &["plan", "--version", "1.0.0"]);
    let text = String::from_utf8_lossy(&planned.stdout);
    assert!(
        planned.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&planned.stderr)
    );
    assert!(text.contains("[ssh] ssh: cd /srv/demo"), "{text}");
}

#[test]
fn init_from_workflow_names_every_step_it_could_not_map() {
    let dir = workflow_repo("init-workflow-report", DEPLOY_WORKFLOW);
    let out = deliver()
        .args(["init", "--path"])
        .arg(&dir)
        .args(["--from-workflow", ".github/workflows/deploy.yml"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    // Headings go to stderr like every `ui::phase`; the report lines to stdout.
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("2 steps I could not map"), "{text}");
    assert!(text.contains("build · Publish sourcemaps"), "{text}");
    assert!(text.contains("`github.sha`"), "{text}");
    assert!(
        text.contains("`slackapi/slack-github-action` has no `deliver` equivalent"),
        "{text}"
    );
    // Runner setup is listed as skipped, not silently dropped.
    assert!(text.contains("build · actions/setup-node@v4"), "{text}");
    assert!(text.contains("not declared: SSH_KEY"), "{text}");
    // No --write and no input: nothing is written.
    assert!(!dir.join(".deliver.yml").exists());
}

#[test]
fn init_from_workflow_with_a_secret_host_asks_for_one() {
    let workflow = DEPLOY_WORKFLOW.replace("host: app.example.com", "host: ${{ secrets.HOST }}");
    let dir = workflow_repo("init-workflow-secret-host", &workflow);
    let out = deliver()
        .args(["init", "--path"])
        .arg(&dir)
        .args(["--from-workflow", ".github/workflows/deploy.yml"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("host: CHANGEME.example.com"), "{text}");
    assert!(text.contains("pass --host"), "{text}");

    let written = scaffold_and_validate(
        &dir,
        &[
            "--from-workflow",
            ".github/workflows/deploy.yml",
            "--host",
            "demo.example.com",
        ],
    );
    assert!(written.contains("host: demo.example.com"), "{written}");
    assert!(!written.contains("HOST"), "{written}");
}

#[test]
fn init_from_a_missing_workflow_is_an_error_not_an_empty_config() {
    let dir = tmpdir("init-workflow-missing");
    let out = deliver()
        .args(["init", "--write", "--path"])
        .arg(&dir)
        .args(["--from-workflow", ".github/workflows/nope.yml"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot read workflow"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!dir.join(".deliver.yml").exists());
}

#[test]
fn init_from_workflow_turns_an_image_build_into_the_compose_service() {
    let workflow = DEPLOY_WORKFLOW.replace(
        "      - run: npm ci\n",
        "      - run: npm ci\n      - uses: docker/build-push-action@v5\n        with: {push: true}\n",
    );
    let dir = workflow_repo("init-workflow-compose", &workflow);
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  api:\n    build: .\n",
    )
    .unwrap();
    std::fs::write(dir.join("Dockerfile"), "FROM scratch\n").unwrap();
    let written = scaffold_and_validate(&dir, &["--from-workflow", ".github/workflows/deploy.yml"]);
    assert!(written.contains("deployer: docker-compose"), "{written}");
    assert!(written.contains("needs: [deploy]"), "{written}");

    // Without a compose file there is nothing to build it from: reported.
    let bare = workflow_repo("init-workflow-no-compose", &workflow);
    let out = deliver()
        .args(["init", "--path"])
        .arg(&bare)
        .args(["--from-workflow", ".github/workflows/deploy.yml"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(text.contains("3 steps I could not map"), "{text}");
    assert!(text.contains("no compose file"), "{text}");
}

// --- soak window ------------------------------------------------------------
//
// A `commands` service on a `method: local` target, whose one verify check
// passes the first `passes` times it runs and fails after that — the release
// that answers its first probe and dies a minute later.

fn soak_repo(name: &str, passes: u32, soak: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = tmpdir(name);
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    // Outside the repo: a local "remote" step runs in the release's clean
    // copy, which is gone once the run ends.
    let counter = dest.join("probes");
    let probes = sh_path(&counter);
    let check = format!(
        "n=$(cat {probes} 2>/dev/null || echo 0); n=$((n+1)); echo $n > {probes}; [ $n -le {passes} ]"
    );
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
versioning:
  tag: {{enabled: true}}
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {dest}}}
services:
  api:
    deployer: commands
    config: {{steps: [{{ssh: "true"}}]}}
    verify: [{{remote_command: {check:?}}}]
    {soak}
"#,
            dest = dest.display(),
        ),
    )
    .unwrap();
    // Untagged HEAD, so `--version` names the release and a success tags it.
    git_init_tagged(&dir, "scratch");
    git_in(&dir, &["tag", "-d", "scratch"]);
    (dir, counter)
}

fn probes(counter: &std::path::Path) -> u32 {
    std::fs::read_to_string(counter)
        .map(|s| s.trim().parse().unwrap())
        .unwrap_or(0)
}

fn output_text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn soak_fails_a_release_that_stops_passing_after_it_went_live() {
    // Passes on arrival, fails on the second soak round.
    let (dir, counter) = soak_repo("soak-dies", 2, "soak: {for: 3s, every: 1s}");
    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("round 1/3: ✓ 1 check(s)"), "{text}");
    assert!(text.contains("✗ soak failed at"), "{text}");
    assert!(text.contains("round 2/3"), "{text}");
    assert!(
        text.contains("api passed its checks when it went live, then stopped passing"),
        "{text}"
    );
    // The unwind ran, and nothing downstream of a failed release did.
    assert!(text.contains("nothing to roll back"), "{text}");
    assert!(
        !tag_exists(&dir, "v2.0.0"),
        "a failed soak must not tag:\n{text}"
    );
    assert_eq!(probes(&counter), 3, "{text}");
}

/// Ctrl-C at a terminal reaches the whole foreground process group: `deliver`
/// and the step it is waiting on. The test stands in for the terminal.
#[cfg(unix)]
#[test]
fn ctrl_c_mid_deploy_stops_the_release_and_exits_1() {
    use std::os::unix::process::CommandExt;
    let dir = tmpdir("ctrl-c");
    let dest = dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let started = dir.join("started");
    let later = dir.join("later");
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
versioning:
  tag: {{enabled: true}}
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {dest}}}
services:
  api:
    deployer: commands
    config:
      steps:
        - ssh: "touch {started} && sleep 30"
        - ssh: "touch {later}"
"#,
            dest = dest.display(),
            started = started.display(),
            later = later.display(),
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "scratch");
    git_in(&dir, &["tag", "-d", "scratch"]);

    let begun = std::time::Instant::now();
    let child = deliver()
        .current_dir(&dir)
        .args(["deploy", "--version", "2.0.0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    while !started.exists() {
        assert!(begun.elapsed().as_secs() < 20, "the step never started");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let group = format!("-{}", child.id());
    let kill = std::process::Command::new("kill")
        .args(["-INT", "--", &group])
        .status()
        .unwrap();
    assert!(kill.success());
    let out = child.wait_with_output().unwrap();
    let text = output_text(&out);

    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(
        begun.elapsed().as_secs() < 20,
        "waited out the step: {text}"
    );
    assert!(text.contains("✗ interrupted at: ssh: touch"), "{text}");
    assert!(text.contains("interrupted (Ctrl-C)"), "{text}");
    assert!(text.contains("nothing to roll back"), "{text}");
    assert!(!later.exists(), "a step ran after Ctrl-C:\n{text}");
    assert!(
        !tag_exists(&dir, "v2.0.0"),
        "an interrupted release must not tag:\n{text}"
    );
}

#[test]
fn soak_passes_when_every_round_holds() {
    let (dir, counter) = soak_repo("soak-holds", 99, "soak: {for: 2s, every: 1s}");
    let out = run_in(&dir, &["deploy", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("round 2/2: ✓ 1 check(s)"), "{text}");
    assert!(text.contains("✓ soak: every check held for 2s"), "{text}");
    assert!(tag_exists(&dir, "v2.0.0"), "{text}");
    // Once on arrival, then once per round.
    assert_eq!(probes(&counter), 3, "{text}");
}

#[test]
fn no_soak_runs_the_checks_once_and_skips_the_window() {
    let (dir, counter) = soak_repo("soak-skipped", 1, "soak: {for: 1h, every: 30s}");
    let started = std::time::Instant::now();
    let out = run_in(&dir, &["deploy", "--version", "2.0.0", "--no-soak"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("re-running verify checks"), "{text}");
    assert!(
        started.elapsed().as_secs() < 60,
        "--no-soak waited:\n{text}"
    );
    assert!(tag_exists(&dir, "v2.0.0"), "{text}");
    assert_eq!(probes(&counter), 1, "{text}");
}

#[test]
fn dry_run_describes_the_soak_without_waiting_for_it() {
    let (dir, counter) = soak_repo("soak-dry", 1, "soak: {for: 1h, every: 30s}");
    let started = std::time::Instant::now();
    let out = run_in(&dir, &["deploy", "--dry-run", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("soak: re-running verify checks for 1h"),
        "{text}"
    );
    assert!(text.contains("1 check(s) every 30s for 1h"), "{text}");
    assert!(
        started.elapsed().as_secs() < 60,
        "the dry run waited:\n{text}"
    );
    assert_eq!(probes(&counter), 0, "{text}");
}

#[test]
fn plan_shows_the_soak_window_and_json_carries_it() {
    let (dir, _) = soak_repo("soak-plan", 1, "soak: {for: 5m, every: 90}");
    let out = run_in(&dir, &["plan", "--version", "2.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("soak: re-run 1 verify check(s) every 1m30s for 5m once live"),
        "{text}"
    );
    let out = run_in(&dir, &["plan", "--version", "2.0.0", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let soak = &json.as_array().unwrap()[0]["soak"];
    assert_eq!(soak["for"], 300, "{json}");
    assert_eq!(soak["every"], 90, "{json}");
    assert_eq!(soak["checks"].as_array().unwrap().len(), 1, "{json}");
}

#[test]
fn verify_never_soaks() {
    let (dir, counter) = soak_repo("soak-verify", 1, "soak: {for: 1h, every: 30s}");
    git_in(&dir, &["tag", "v1.0.0"]);
    let out = run_in(&dir, &["verify"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(!text.contains("re-running verify checks"), "{text}");
    assert_eq!(probes(&counter), 1, "{text}");
}

#[test]
fn a_soak_the_loader_cannot_honour_is_a_config_error() {
    let cases = [
        (
            "no verify checks",
            "soak: {for: 5m, every: 30s}",
            true,
            "there are none",
        ),
        (
            "every longer than for",
            "soak: {for: 30s, every: 5m}",
            false,
            "longer than `soak.for`",
        ),
        (
            "a zero window",
            "soak: {for: 0s, every: 0s}",
            false,
            "above zero",
        ),
        (
            "an unknown unit",
            "soak: {for: 5x, every: 30s}",
            false,
            "invalid duration",
        ),
        ("a missing interval", "soak: {for: 5m}", false, "every"),
        (
            "an unknown key",
            "soak: {for: 5m, every: 30s, grace: 1m}",
            false,
            "grace",
        ),
    ];
    for (what, soak, strip_verify, expect) in cases {
        let (dir, _) = soak_repo("soak-invalid", 1, soak);
        if strip_verify {
            let cfg = dir.join(".deliver.yml");
            let body = std::fs::read_to_string(&cfg).unwrap();
            let body: String = body
                .lines()
                .filter(|l| !l.trim_start().starts_with("verify:"))
                .map(|l| format!("{l}\n"))
                .collect();
            std::fs::write(&cfg, body).unwrap();
        }
        let out = run_in(&dir, &["validate"]);
        let text = output_text(&out);
        assert_eq!(out.status.code(), Some(2), "{what}: {text}");
        assert!(text.contains(expect), "{what}: {text}");
    }
}

// --- compose backup retention -----------------------------------------------

const BACKUP_BLOCK: &str =
    "      backup:\n        database: {service: db, user: demo, name: demo}\n        volumes: [media, media-thumbs]\n";

/// The compiled prune step's command, from `plan --json`.
fn prune_backups_command(dir: &std::path::Path) -> Option<String> {
    let out = run_in(dir, &["plan", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    json.as_array().unwrap()[0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| {
            s["label"]
                .as_str()
                .unwrap()
                .starts_with("prune old backups")
        })
        .map(|s| {
            assert_eq!(s["cleanup"], true, "pruning must never fail a deploy: {s}");
            s["kind"]["Ssh"]["command"].as_str().unwrap().to_string()
        })
}

#[test]
fn compose_backups_are_pruned_to_ten_of_each_kind_by_default() {
    let dir = compose_repo("compose-backup-keep-default", BACKUP_BLOCK);
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("prune old backups (keep 10 of each)"),
        "{text}"
    );
    // After the deploy's own work, as a cleanup step.
    assert!(
        text.find("record deploy").unwrap() < text.find("prune old backups").unwrap(),
        "{text}"
    );
}

#[test]
fn backup_keep_sets_how_many_of_each_kind_survive() {
    let extra = BACKUP_BLOCK.to_string() + "        keep: 3\n";
    let dir = compose_repo("compose-backup-keep-3", &extra);
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("prune old backups (keep 3 of each)"),
        "{text}"
    );
}

#[test]
fn a_compose_service_without_a_backup_block_prunes_nothing() {
    let dir = compose_repo("compose-backup-none", "");
    assert_eq!(prune_backups_command(&dir), None);
}

#[cfg(unix)]
#[test]
fn the_prune_keeps_the_newest_of_each_kind_and_touches_nothing_else() {
    let extra = BACKUP_BLOCK.to_string() + "        keep: 2\n";
    let dir = compose_repo("compose-backup-prune-run", &extra);
    let command = prune_backups_command(&dir).expect("no prune step");

    // Stand in for the target's backups directory.
    let backups = std::path::PathBuf::from("/var/universal/demo/backups");
    let fake = dir.join("fake-backups");
    std::fs::create_dir_all(&fake).unwrap();
    let stamps = ["20260101T000000Z", "20260201T000000Z", "20260301T000000Z"];
    for stamp in stamps {
        for name in [
            format!("predeploy-{stamp}.dump"),
            format!("media-{stamp}.tar.gz"),
            format!("media-thumbs-{stamp}.tar.gz"),
        ] {
            std::fs::write(fake.join(name), "x").unwrap();
        }
    }
    std::fs::write(fake.join("hand-made-notes.txt"), "keep me").unwrap();
    // The fixture target deploys under sudo; this stand-in is ours to delete from.
    let command = command
        .replace(&backups.display().to_string(), &fake.display().to_string())
        .replace("sudo ", "");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}\n{command}");

    let mut left: Vec<String> = std::fs::read_dir(&fake)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    left.sort();
    assert_eq!(
        left,
        vec![
            "hand-made-notes.txt",
            "media-20260201T000000Z.tar.gz",
            "media-20260301T000000Z.tar.gz",
            "media-thumbs-20260201T000000Z.tar.gz",
            "media-thumbs-20260301T000000Z.tar.gz",
            "predeploy-20260201T000000Z.dump",
            "predeploy-20260301T000000Z.dump",
        ],
        "{command}"
    );
}

#[cfg(unix)]
fn compose_status(name: &str, backup: &str, files: &[&str]) -> String {
    let dir = tmpdir(name);
    let root = dir.join("live");
    std::fs::create_dir_all(root.join(".deliver")).unwrap();
    std::fs::write(
        root.join(".deliver/history.tsv"),
        "7\t20260404-1100-ddd4444\tv1.0.0\tddd4444deadbeef00\t2026-04-04T11:00:00Z\n",
    )
    .unwrap();
    if !files.is_empty() {
        std::fs::create_dir_all(root.join("backups")).unwrap();
        for file in files {
            std::fs::write(root.join("backups").join(file), "x").unwrap();
        }
    }
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo:latest\n",
    )
    .unwrap();
    let cfg = write_config(
        &dir,
        &format!(
            r#"
version: 1
app: readbackcompose
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  stack:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
{backup}
"#,
            root.display()
        ),
    );
    let out = deliver()
        .current_dir(&dir)
        .arg("--config")
        .arg(&cfg)
        .arg("status")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    text
}

#[cfg(unix)]
#[test]
fn status_names_the_newest_backup_and_the_count() {
    let text = compose_status(
        "readback-backups",
        "      backup: {database: {service: db}, volumes: [media]}",
        &[
            "predeploy-20260301T000000Z.dump",
            "media-20260401T000000Z.tar.gz",
            "predeploy-20260401T000000Z.dump",
        ],
    );
    assert!(text.contains("backups       3 file(s) in"), "{text}");
    // Newest by stamp, not by name — and one deploy's backups share a stamp,
    // so the tie goes to the name.
    assert!(
        text.contains("newest media-20260401T000000Z.tar.gz"),
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn status_says_when_no_backup_has_been_taken_yet() {
    let text = compose_status(
        "readback-backups-none",
        "      backup: {database: {service: db}}",
        &[],
    );
    assert!(text.contains("backups       none yet in"), "{text}");
}

#[cfg(unix)]
#[test]
fn status_says_nothing_about_backups_for_a_service_that_takes_none() {
    let text = compose_status("readback-backups-off", "", &[]);
    assert!(!text.contains("backups "), "{text}");
}

// --- `--target`: aim the same config at another environment ----------------

/// Two local targets, a default of `production`, and one service that pins
/// its own target — the shape `--target` has to get right.
fn two_target_repo(name: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(dir.join("payload.txt"), "hi\n").unwrap();
    for env in ["staging", "production", "pinned"] {
        std::fs::create_dir_all(dir.join(env)).unwrap();
    }
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: production}}
targets:
  staging: {{method: local, dir: {staging}}}
  production: {{method: local, dir: {production}}}
  pinned: {{method: local, dir: {pinned}}}
services:
  ship:
    deployer: files
    config: {{src: payload.txt}}
  docs:
    deployer: files
    target: pinned
    config: {{src: payload.txt}}
"#,
            staging = dir.join("staging").display(),
            production = dir.join("production").display(),
            pinned = dir.join("pinned").display(),
        ),
    )
    .unwrap();
    dir
}

#[test]
fn target_flag_moves_unpinned_services_and_says_which_stay() {
    let dir = two_target_repo("target-plan");
    let text = output_text(&run_in(&dir, &["plan", "--target", "staging"]));
    assert!(text.contains("target: staging (--target)"), "{text}");
    assert!(text.contains("▸ ship  → staging"), "{text}");
    assert!(text.contains("▸ docs  → pinned"), "{text}");
    assert!(
        text.contains("service 'docs' pins target 'pinned' — --target does not move it."),
        "{text}"
    );

    // Without the flag the file's default still decides.
    let text = output_text(&run_in(&dir, &["plan"]));
    assert!(text.contains("▸ ship  → production"), "{text}");
    assert!(!text.contains("--target"), "{text}");
}

#[test]
fn target_flag_is_global_and_reaches_plan_json() {
    let dir = two_target_repo("target-json");
    let out = run_in(&dir, &["--target", "staging", "plan", "--json"]);
    assert!(out.status.success(), "{}", output_text(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let json_start = text.find('[').unwrap();
    let plan: serde_json::Value = serde_json::from_str(&text[json_start..]).unwrap();
    let ship = plan
        .as_array()
        .unwrap()
        .iter()
        .find(|sp| sp["service"] == "ship")
        .unwrap();
    assert_eq!(ship["target"], "staging");
}

#[test]
fn unknown_target_is_a_config_error_naming_the_real_ones() {
    let dir = two_target_repo("target-unknown");
    for cmd in ["plan", "preflight", "deploy", "verify", "rollback"] {
        let out = run_in(&dir, &[cmd, "--target", "prod"]);
        assert_eq!(out.status.code(), Some(2), "{cmd}: {}", output_text(&out));
        let text = output_text(&out);
        assert!(
            text.contains(
                "unknown target 'prod' — this config defines: pinned, production, staging"
            ),
            "{cmd}: {text}"
        );
    }
}

#[test]
fn dry_run_with_target_walks_the_selected_target() {
    let dir = two_target_repo("target-dry-run");
    git_init_tagged(&dir, "v1.0.0");
    let out = run_in(
        &dir,
        &[
            "deploy",
            "--dry-run",
            "--yes",
            "--service",
            "ship",
            "--target",
            "staging",
        ],
    );
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("ship → staging [localhost]"), "{text}");
    assert!(!text.contains("production/"), "{text}");
}

/// A real local deploy, so the files land where the test can look; like the
/// other real `method: local` deploys here, it runs where `sh` takes the
/// target path verbatim.
#[cfg(unix)]
#[test]
fn deploy_with_target_ships_there_and_leaves_the_default_alone() {
    let dir = two_target_repo("target-deploy");
    git_init_tagged(&dir, "v1.0.0");
    let out = run_in(
        &dir,
        &[
            "deploy",
            "--yes",
            "--service",
            "ship",
            "--target",
            "staging",
        ],
    );
    assert!(out.status.success(), "{}", output_text(&out));
    assert!(dir.join("staging/payload.txt").exists());
    assert!(
        std::fs::read_dir(dir.join("production"))
            .unwrap()
            .next()
            .is_none(),
        "production was touched: {}",
        output_text(&out)
    );
}

#[test]
fn release_confirmation_names_the_selected_target() {
    use std::io::Write;
    let dir = two_target_repo("target-confirm");
    git_init_tagged(&dir, "v3.1.4");
    let mut child = deliver()
        .current_dir(&dir)
        .args(["deploy", "--target", "staging"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"n\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = output_text(&out);
    let asked = text
        .lines()
        .find(|l| l.contains("Deploy release v3.1.4"))
        .unwrap_or_else(|| panic!("should confirm: {text}"));
    assert!(asked.contains(") to staging"), "{asked}");
    assert!(
        std::fs::read_dir(dir.join("staging"))
            .unwrap()
            .next()
            .is_none(),
        "declined, so nothing ships: {text}"
    );
}

#[test]
fn fleet_refuses_target() {
    let dir = tmpdir("target-fleet");
    let out = run_in(&dir, &["--target", "staging", "fleet", "status"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        output_text(&out).contains("--target names one config's target"),
        "{}",
        output_text(&out)
    );
}

#[test]
fn preflight_catches_a_missing_compose_file_before_the_build() {
    let dir = compose_repo("compose-files-missing", "");
    std::fs::remove_file(dir.join("docker-compose.prod.yml")).unwrap();
    let out = run_in(&dir, &["deploy", "--dry-run", "--yes"]);
    let text = output_text(&out);
    assert!(
        text.contains("missing file referenced by config: docker-compose.prod.yml"),
        "{text}"
    );
    assert!(
        !text.contains("docker build"),
        "stopped before the build: {text}"
    );
    assert_ne!(out.status.code(), Some(0), "{text}");
}

#[test]
fn preflight_checks_the_default_compose_file_and_includes() {
    let dir = compose_repo("compose-files-default", "      include: [nats/nats.conf]");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "      files: [docker-compose.yml, docker-compose.prod.yml]\n",
        "",
    );
    std::fs::write(&cfg, body).unwrap();
    std::fs::remove_file(dir.join("docker-compose.yml")).unwrap();
    let text = output_text(&run_in(&dir, &["preflight"]));
    for missing in ["docker-compose.yml", "nats/nats.conf"] {
        assert!(
            text.contains(&format!("missing file referenced by config: {missing}")),
            "{missing}: {text}"
        );
    }
}

// --- a dotenv secrets file git can see ---------------------------------------

/// A repo whose `.env.deploy` holds a secret, in the state `git_state` leaves
/// it: "tracked", "unignored", or "ignored".
fn dotenv_repo(name: &str, git_state: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::write(
        dir.join(".deliver.yml"),
        r#"
version: 1
app: demo
defaults: {target: local}
targets:
  local: {method: local, dir: .}
secrets:
  providers: [{file: .env.deploy}]
  define: {API_TOKEN: {}}
services:
  api:
    deployer: commands
    config: {steps: [{ssh: "true"}]}
"#,
    )
    .unwrap();
    std::fs::write(dir.join(".env.deploy"), "API_TOKEN=s3cr3t-value\n").unwrap();
    if git_state == "ignored" {
        std::fs::write(dir.join(".gitignore"), ".env.deploy\n").unwrap();
    }
    git_init_tagged(&dir, "v1.0.0");
    if git_state == "unignored" {
        git_in(&dir, &["rm", "-q", "--cached", ".env.deploy"]);
        git_in(&dir, &["commit", "-qm", "untrack"]);
        git_in(&dir, &["tag", "-f", "v1.0.0"]);
    }
    dir
}

#[test]
fn a_committed_secrets_file_fails_secrets_preflight_and_deploy() {
    let dir = dotenv_repo("dotenv-tracked", "tracked");
    for args in [vec!["secrets"], vec!["preflight"], vec!["deploy", "--yes"]] {
        let out = run_in(&dir, &args);
        let text = output_text(&out);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {text}");
        assert!(
            text.contains("✗ .env.deploy is committed to git"),
            "{args:?}: {text}"
        );
        assert!(
            text.contains("git rm --cached .env.deploy"),
            "{args:?}: {text}"
        );
        assert!(!text.contains("s3cr3t-value"), "{args:?}: {text}");
    }
}

#[test]
fn an_unignored_secrets_file_is_a_warning_not_a_failure() {
    let dir = dotenv_repo("dotenv-unignored", "unignored");
    let out = run_in(&dir, &["secrets"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("! .env.deploy is not in .gitignore"),
        "{text}"
    );
    assert!(
        text.contains("API_TOKEN — found in file .env.deploy"),
        "{text}"
    );
}

#[test]
fn an_ignored_secrets_file_says_nothing_about_git() {
    let dir = dotenv_repo("dotenv-ignored", "ignored");
    let out = run_in(&dir, &["secrets"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(!text.contains(".gitignore"), "{text}");
    assert!(!text.contains("committed to git"), "{text}");
}

// --- compose config snapshot ------------------------------------------------
// Real deploys against a `method: local` target, with `docker` stubbed out:
// what is under test is which Compose file and `.env` are live afterwards.

#[cfg(unix)]
fn compose_snapshot_repo(name: &str) -> (std::path::PathBuf, std::path::PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;

    let dir = tmpdir(name);
    let live = dir.join("live");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    // `exec` is the health check; it fails while `fail-health` exists.
    let stub = bin.join("docker");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"$*\" >> {0}/docker.log\ncase \"$*\" in *' exec '*) test ! -e {0}/fail-health;; *) exit 0;; esac\n",
            dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join(".gitignore"),
        "live/\nbin/\nfail-health\ndocker.log\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: nginx:1.25\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: snap
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  stack:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      env_file: {{literals: {{MODE: one}}}}
      health: {{service: web, command: "true", retries: 1, interval: 0}}
"#,
            live.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (dir, live, path)
}

#[cfg(unix)]
fn deliver_with_path(dir: &std::path::Path, path: &str, args: &[&str]) -> (bool, String) {
    let out = deliver()
        .current_dir(dir)
        .env("PATH", path)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

/// Ship release two: the image pin and the `.env` both change.
#[cfg(unix)]
fn change_release(dir: &std::path::Path) {
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: nginx:1.27\n",
    )
    .unwrap();
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace("MODE: one", "MODE: two"),
    )
    .unwrap();
    // A release ships its commit, not the working tree.
    commit_all(dir, "release two");
    // Deploy ids are UTC stamps to the second plus a sha, and the config
    // snapshot a rollback restores is the newest by *name* — so release two
    // landing in release one's second would be ordered by the two shas, and
    // `rollback` would restore release one's own (empty) snapshot about half
    // the time. A real release never lands twice a second; this test can.
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

#[cfg(unix)]
#[test]
fn a_failed_compose_deploy_puts_the_previous_config_back() {
    let (dir, live, path) = compose_snapshot_repo("compose-snapshot-unwind");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(ok, "{text}");
    assert!(text.contains("snapshot live config"), "{text}");
    let first = std::fs::read_to_string(live.join("docker-compose.yml")).unwrap();
    assert!(first.contains("nginx:1.25"), "{first}");

    change_release(&dir);
    std::fs::write(dir.join("fail-health"), "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(!ok, "the health check was meant to fail:\n{text}");

    let compose = std::fs::read_to_string(live.join("docker-compose.yml")).unwrap();
    assert!(compose.contains("nginx:1.25"), "{compose}\n{text}");
    let env = std::fs::read_to_string(live.join(".env")).unwrap();
    assert!(env.contains("MODE='one'"), "{env}\n{text}");
    assert!(
        text.contains("rolled back to the previous config"),
        "{text}"
    );
    // The unwind spent its snapshot; the one release one took is still there.
    let snapshots: Vec<_> = std::fs::read_dir(live.join(".deliver/config"))
        .unwrap()
        .collect();
    assert_eq!(snapshots.len(), 1, "{text}");
}

#[cfg(unix)]
#[test]
fn deliver_rollback_restores_the_compose_config_the_last_deploy_replaced() {
    let (dir, live, path) = compose_snapshot_repo("compose-snapshot-rollback");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(ok, "{text}");
    change_release(&dir);
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(ok, "{text}");
    let compose = std::fs::read_to_string(live.join("docker-compose.yml")).unwrap();
    assert!(compose.contains("nginx:1.27"), "{compose}");

    let (_, text) = deliver_with_path(&dir, &path, &["rollback", "-y"]);
    let compose = std::fs::read_to_string(live.join("docker-compose.yml")).unwrap();
    assert!(compose.contains("nginx:1.25"), "{compose}\n{text}");
    let env = std::fs::read_to_string(live.join(".env")).unwrap();
    assert!(env.contains("MODE='one'"), "{env}\n{text}");
}

#[cfg(unix)]
#[test]
fn env_values_with_dollars_hashes_and_quotes_reach_the_env_file_quoted() {
    let (dir, live, path) = compose_snapshot_repo("compose-env-quoting");
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace(
            "      env_file: {literals: {MODE: one}}\n",
            "      env_file:\n        literals: {MODE: one, NOTE: \"a #b\", QUIP: \"it's $5\"}\n        from_secrets: [DB_PASSWORD]\n",
        )
        .replace(
            "services:\n",
            "secrets: {providers: [env]}\nservices:\n",
        ),
    )
    .unwrap();
    commit_all(&dir, "quoted values");
    let out = deliver()
        .current_dir(&dir)
        .env("PATH", &path)
        .env("DB_PASSWORD", "x7$Kq9pL")
        .args(["deploy", "--version", "1.1.0"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    let env = std::fs::read_to_string(live.join(".env")).unwrap();
    assert_eq!(
        env, "DB_PASSWORD='x7$Kq9pL'\nMODE='one'\nNOTE='a #b'\nQUIP=\"it's $$5\"\n",
        "{text}"
    );
}

#[cfg(unix)]
#[test]
fn an_env_value_with_a_newline_fails_compile_by_name() {
    let (dir, _live, path) = compose_snapshot_repo("compose-env-newline");
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace("{MODE: one}", "{MODE: \"one\\ntwo\"}"),
    )
    .unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["plan"]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("env_file value MODE contains a newline"),
        "{text}"
    );
}

#[test]
fn compose_snapshots_are_pruned_to_the_backup_keep() {
    let dir = compose_repo(
        "compose-snapshot-prune",
        "      backup:\n        keep: 3\n        volumes: [media]\n",
    );
    let text = String::from_utf8_lossy(&run_in(&dir, &["plan"]).stdout).to_string();
    assert!(
        text.contains("snapshot live config → .deliver/config/"),
        "{text}"
    );
    assert!(
        text.contains("prune old config snapshots (keep 3)"),
        "{text}"
    );
}

// --- preflight: certificate names resolve to the target ---------------------
// `.invalid` is reserved never to resolve (RFC 6761), so the check has a name
// it is guaranteed to flag on any machine, CI included.

fn dns_repo(name: &str, preflight: &str) -> std::path::PathBuf {
    let dir = tmpdir(name);
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server {\n    listen 443 ssl;\n    server_name fresh.deliver-test.invalid;\n    \
         ssl_certificate /etc/letsencrypt/live/fresh.deliver-test.invalid/fullchain.pem;\n    \
         ssl_certificate_key /etc/letsencrypt/live/fresh.deliver-test.invalid/privkey.pem;\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: example
defaults: {{target: production}}
targets:
  production: {{host: 127.0.0.1, dir: /var/universal/example{preflight}}}
services:
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/site.conf
      certbot: {{email: ops@example.md}}
"#
        ),
    )
    .unwrap();
    dir
}

fn stderr_of(dir: &std::path::Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&run_in(dir, args).stderr).to_string()
}

#[test]
fn preflight_warns_when_a_certificate_name_does_not_resolve() {
    let dir = dns_repo("dns-warn", "");
    let err = stderr_of(&dir, &["preflight"]);
    assert!(
        err.contains(
            "! fresh.deliver-test.invalid does not resolve — target 127.0.0.1 is 127.0.0.1"
        ),
        "{err}"
    );
}

#[test]
fn preflight_dns_fail_makes_it_a_problem() {
    let dir = dns_repo("dns-fail", ", preflight: {dns: fail}");
    let err = stderr_of(&dir, &["preflight"]);
    assert!(
        err.contains("✗ fresh.deliver-test.invalid does not resolve"),
        "{err}"
    );
}

#[test]
fn preflight_dns_skip_does_not_look() {
    let dir = dns_repo("dns-skip", ", preflight: {dns: skip}");
    let err = stderr_of(&dir, &["preflight"]);
    assert!(!err.contains("deliver-test.invalid"), "{err}");
}

#[test]
fn a_dry_run_never_looks_up_certificate_names() {
    let dir = dns_repo("dns-dry-run", ", preflight: {dns: fail}");
    let err = stderr_of(&dir, &["deploy", "--dry-run", "--version", "1.0.0"]);
    assert!(!err.contains("does not resolve"), "{err}");
}

#[test]
fn an_unknown_dns_mode_is_refused() {
    let dir = dns_repo("dns-unknown", ", preflight: {dns: sometimes}");
    let out = run_in(&dir, &["validate"]);
    assert_eq!(out.status.code(), Some(2));
}

/// A target that runs its steps under a `sudo` that wants a password used to
/// pass preflight and then fail at the deploy lock with "a deploy is already
/// running" by "an unidentified run". Preflight now says what is wrong.
#[cfg(unix)]
#[test]
fn preflight_names_a_sudo_that_needs_a_password() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmpdir("preflight-sudo-password");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let sudo = bin.join("sudo");
    std::fs::write(
        &sudo,
        "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("payload.txt"), "hi\n").unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: local}}
targets:
  local: {{method: local, sudo: true, dir: {}}}
services:
  ship:
    deployer: files
    config: {{src: payload.txt}}
"#,
            dir.join("dest").display()
        ),
    )
    .unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = deliver()
        .current_dir(&dir)
        .env("PATH", path)
        .arg("preflight")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("sudo needs a password on the local target"),
        "{text}"
    );
    assert!(text.contains("sudo: false"), "{text}");
}

// --- a release is built from its commit ------------------------------------
//
// `deliver deploy --version` ships exactly the commit the version names,
// built in a clean copy of it, whatever state the checkout it runs from is in.
// Secrets and other files git ignores are still read from the checkout.

/// How many worktrees the repo has registered: 1 when the release's clean copy
/// was cleaned up after itself.
fn worktrees(dir: &std::path::Path) -> usize {
    git_stdout(dir, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count()
}

/// Uncommitted edits, untracked files and an uncommitted config change in the
/// checkout do not reach the target: the release is the tagged commit. The
/// target `dir` is relative, and still lands in the checkout rather than in
/// the copy that is thrown away. The checkout is left exactly as it was.
#[test]
fn a_dirty_checkout_ships_the_tagged_commit() {
    let dir = local_deploy_repo("source-dirty");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace(&format!("dir: {}", dir.join("dest").display()), "dir: dest");
    std::fs::write(&cfg, body).unwrap();
    std::fs::write(dir.join(".gitignore"), "dest/\n").unwrap();
    git_init_tagged(&dir, "v1.0.0");

    std::fs::write(dir.join("payload.txt"), "uncommitted edit\n").unwrap();
    std::fs::write(dir.join("untracked.txt"), "not in git\n").unwrap();
    let edited = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("src: payload.txt", "src: untracked.txt");
    std::fs::write(&cfg, &edited).unwrap();
    let status = git_stdout(&dir, &["status", "--porcelain"]);

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(dir.join("dest").join("payload.txt")).ok(),
        Some("hi\n".to_string()),
        "the committed payload should have shipped:\n{text}"
    );
    assert!(!dir.join("dest").join("untracked.txt").exists(), "{text}");
    assert!(
        text.contains("uncommitted and untracked files are not part of the release"),
        "{text}"
    );
    assert!(
        text.contains("using .deliver.yml as commit"),
        "the commit's config is the release's:\n{text}"
    );
    // The checkout is untouched, and the copy is gone.
    assert_eq!(
        std::fs::read_to_string(dir.join("payload.txt")).unwrap(),
        "uncommitted edit\n"
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), edited);
    assert_eq!(git_stdout(&dir, &["status", "--porcelain"]), status);
    assert_eq!(worktrees(&dir), 1, "the release's copy was left behind");
}

/// The release ships the committed bytes even where git would render them
/// with CRLF on checkout (`core.autocrlf`, Windows' default): an LF shell
/// script stays runnable on a Linux target.
#[test]
fn a_release_ships_the_committed_line_endings() {
    let dir = local_deploy_repo("source-eol");
    git_init_tagged(&dir, "v1.0.0");
    git_in(&dir, &["config", "core.autocrlf", "true"]);

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert_eq!(
        std::fs::read(dir.join("dest").join("payload.txt")).ok(),
        Some(b"hi\n".to_vec()),
        "{text}"
    );
}

/// A checkout on another branch, with work committed there, releases the
/// commit the version's tag names on main; HEAD stays where it was.
#[test]
fn a_checkout_on_another_branch_ships_the_tagged_commit() {
    let dir = local_deploy_repo("source-branch");
    git_init_tagged(&dir, "v1.0.0");
    git_in(&dir, &["branch", "-M", "main"]);
    let tagged = git_stdout(&dir, &["rev-parse", "HEAD"]);
    git_in(&dir, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(dir.join("payload.txt"), "feature work\n").unwrap();
    commit_all(&dir, "feature work");

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(dir.join("dest").join("payload.txt")).ok(),
        Some("hi\n".to_string()),
        "{text}"
    );
    assert!(
        text.contains(&format!("v1.0.0 names commit {}", &tagged[..7])),
        "{text}"
    );
    assert!(text.contains("this checkout is at feature"), "{text}");
    assert_eq!(git_stdout(&dir, &["branch", "--show-current"]), "feature");
    assert_eq!(
        git_stdout(&dir, &["rev-list", "-n", "1", "v1.0.0"]),
        tagged,
        "the tag must not move"
    );
    assert_eq!(worktrees(&dir), 1);
}

/// `versioning.branch` asks whether the release commit is on the branch, not
/// whether the checkout is: a tag on main releases from a feature checkout,
/// and a new number for the feature branch's own HEAD is refused.
#[test]
fn the_release_branch_rule_applies_to_the_release_commit() {
    let dir = local_deploy_repo("source-branch-rule");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "  tag: {enabled: true}",
        "  branch: main\n  tag: {enabled: true}",
    );
    std::fs::write(&cfg, body).unwrap();
    git_init_tagged(&dir, "v1.0.0");
    git_in(&dir, &["branch", "-M", "main"]);
    git_in(&dir, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(dir.join("payload.txt"), "feature work\n").unwrap();
    commit_all(&dir, "feature work");
    let feature = git_stdout(&dir, &["rev-parse", "HEAD"]);

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.1.0"]);
    let text = output_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains(&format!("release commit {} is not on main", &feature[..7])),
        "{text}"
    );
    assert!(!tag_exists(&dir, "v1.1.0"), "{text}");
    assert_eq!(worktrees(&dir), 1);
}

/// A config in a subdirectory of the repository is found, and deploys, from
/// the same subdirectory of the release's copy.
#[test]
fn a_config_in_a_subdirectory_builds_from_that_subdirectory_of_the_commit() {
    let repo = tmpdir("source-subdir");
    let app = repo.join("services").join("app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(repo.join("README"), "monorepo\n").unwrap();
    std::fs::write(app.join("payload.txt"), "from the subdirectory\n").unwrap();
    let dest = repo.join("dest");
    std::fs::write(repo.join(".gitignore"), "dest/\n").unwrap();
    std::fs::write(
        app.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: local}}
targets:
  local: {{method: local, dir: {}}}
services:
  ship:
    deployer: files
    config: {{src: payload.txt}}
"#,
            dest.display()
        ),
    )
    .unwrap();
    git_init_tagged(&repo, "v1.0.0");
    std::fs::write(app.join("payload.txt"), "uncommitted\n").unwrap();

    let out = run_in(&app, &["deploy", "-y", "--version", "1.0.0"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert_eq!(
        std::fs::read_to_string(dest.join("payload.txt")).ok(),
        Some("from the subdirectory\n".to_string()),
        "{text}"
    );
    assert_eq!(worktrees(&repo), 1);
}

/// Amplifier's shape: a Compose service whose image is built from a `src`
/// subfolder, and whose `.env` is rendered from a gitignored `.env.deploy`.
/// A stub `docker` records the build context it was handed and what that
/// context held.
#[cfg(unix)]
fn compose_release_repo(name: &str) -> (std::path::PathBuf, std::path::PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;

    let dir = tmpdir(name);
    let live = dir.join("live");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let stub = bin.join("docker");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\n\
             echo \"$PWD: $*\" >> {log}/docker.log\n\
             if [ \"$1\" = build ]; then\n\
               for last in \"$@\"; do :; done\n\
               {{ echo \"context=$PWD/$last\"; ls -A \"$last\"; cat \"$last/app.txt\"; }} > {log}/built.txt\n\
             fi\n\
             exit 0\n",
            log = dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join(".gitignore"),
        ".env.deploy\nlive/\nbin/\ndocker.log\nbuilt.txt\n",
    )
    .unwrap();
    std::fs::write(dir.join(".env.deploy"), "API_TOKEN=from-the-checkout\n").unwrap();
    std::fs::write(dir.join("src/Dockerfile"), "FROM scratch\nCOPY app.txt /\n").unwrap();
    std::fs::write(dir.join("src/app.txt"), "release one\n").unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  app:\n    image: demo:latest\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: demo
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
secrets:
  providers:
    - file: .env.deploy
  define:
    API_TOKEN: {{}}
services:
  app:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      image: {{tag: "demo:latest", context: src}}
      env_file:
        path: .env
        from_secrets: [API_TOKEN]
        literals: {{APP_VERSION: "{{version}}", APP_COMMIT: "{{sha}}"}}
"#,
            live.display()
        ),
    )
    .unwrap();
    git_init_tagged(&dir, "v1.0.0");
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (dir, live, path)
}

/// The image is built from `src` in the release's copy of the tagged commit
/// — not the checkout's edited `src`, and without its untracked files — and
/// the `.env` it ships carries the secret from the checkout's gitignored
/// `.env.deploy`, which the commit does not have.
#[cfg(unix)]
#[test]
fn a_subfolder_build_context_and_a_gitignored_secrets_file() {
    let (dir, live, path) = compose_release_repo("source-compose");
    let tagged = git_stdout(&dir, &["rev-parse", "--short", "HEAD"]);
    std::fs::write(dir.join("src/app.txt"), "uncommitted edit\n").unwrap();
    std::fs::write(dir.join("src/untracked.txt"), "not in git\n").unwrap();
    git_in(&dir, &["checkout", "-q", "-b", "elsewhere"]);

    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(ok, "{text}");

    let built = std::fs::read_to_string(dir.join("built.txt")).unwrap();
    let context = built.lines().next().unwrap();
    assert!(context.ends_with("/src"), "{built}");
    assert!(
        !context.starts_with(&format!("context={}", dir.display())),
        "built from the checkout, not the release's copy: {built}"
    );
    assert!(built.contains("Dockerfile"), "{built}");
    assert!(!built.contains("untracked.txt"), "{built}");
    assert!(built.ends_with("release one\n"), "{built}");

    let env = std::fs::read_to_string(live.join(".env")).unwrap();
    assert!(
        env.contains("API_TOKEN='from-the-checkout'"),
        "{env}\n{text}"
    );
    // Compose's `{version}` is the release as tagged.
    assert!(env.contains("APP_VERSION='v1.0.0'"), "{env}");
    assert!(env.contains(&format!("APP_COMMIT='{tagged}'")), "{env}");
    // The secret's value never reaches the output.
    assert!(!text.contains("from-the-checkout"), "{text}");
    assert_eq!(worktrees(&dir), 1);
}

/// Without the gitignored file in the checkout the release's secrets are
/// missing, and nothing is built.
#[cfg(unix)]
#[test]
fn a_missing_gitignored_secrets_file_stops_the_release() {
    let (dir, _live, path) = compose_release_repo("source-compose-no-secrets");
    std::fs::remove_file(dir.join(".env.deploy")).unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(!ok, "{text}");
    assert!(text.contains("API_TOKEN"), "{text}");
    assert!(!dir.join("built.txt").exists(), "{text}");
}

// --- a release number whose tag already exists ------------------------------

/// A local-target repo with three commits: the first tagged `v1.0.0`, the
/// third tagged `v1.0.1`, and HEAD detached on the untagged second — the
/// shape of a redeploy of an older commit, where the "next" patch is taken.
fn repo_between_releases(name: &str) -> std::path::PathBuf {
    let dir = local_deploy_repo(name);
    git_init_tagged(&dir, "v1.0.0");
    for (file, tag) in [("two.txt", None), ("three.txt", Some("v1.0.1"))] {
        std::fs::write(dir.join(file), "x\n").unwrap();
        let mut args = vec![vec!["add", "-A"], vec!["commit", "-qm", file]];
        if let Some(tag) = tag {
            args.push(vec!["tag", tag]);
        }
        for a in args {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(&a)
                .output()
                .unwrap();
        }
    }
    std::process::Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["checkout", "-q", "--detach", "HEAD~1"])
        .output()
        .unwrap();
    dir
}

fn git_stdout(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `--version` naming a tag that sits on another commit releases that commit,
/// wherever HEAD is (here: detached on an older, untagged one). Nothing new is
/// tagged: the release's tag already names what shipped.
#[test]
fn version_releases_the_commit_its_tag_names_from_a_detached_head() {
    let dir = repo_between_releases("tag-taken-version");
    let head = git_stdout(&dir, &["rev-parse", "HEAD"]);
    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.1"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    let tagged = git_stdout(&dir, &["rev-list", "-n", "1", "v1.0.1"]);
    assert_ne!(head, tagged);
    assert!(
        text.contains(&format!("v1.0.1 names commit {}", &tagged[..7])),
        "{text}"
    );
    assert!(
        text.contains(&format!("release v1.0.1 (tag) · sha {}", &tagged[..7])),
        "{text}"
    );
    assert!(
        text.contains("this checkout is at a detached HEAD"),
        "{text}"
    );
    assert!(
        text.contains("tag:            v1.0.1 (already present)"),
        "{text}"
    );
    assert_eq!(git_stdout(&dir, &["rev-parse", "HEAD"]), head, "HEAD moved");
    assert_eq!(
        std::fs::read_to_string(dir.join("dest").join("payload.txt")).ok(),
        Some("hi\n".to_string()),
        "{text}"
    );
}

/// A number typed at the prompt is a new release of HEAD, so one whose tag
/// sits on another commit is refused before preflight: nothing is shipped,
/// and the exit code is the config-error one.
#[test]
fn a_typed_version_whose_tag_is_taken_is_refused_before_anything_ships() {
    let dir = repo_between_releases("tag-taken-typed");
    let text = deploy_with_input(&dir, "1.0.1\n");
    let taken = git_stdout(&dir, &["rev-list", "-n", "1", "v1.0.1"]);
    assert!(
        text.contains(&format!(
            "tag v1.0.1 already exists on {} — pick another version",
            &taken[..7]
        )),
        "{text}"
    );
    assert!(
        text.contains("nothing was built, shipped, or changed."),
        "{text}"
    );
    assert!(
        !text.contains("Preflight"),
        "refused before preflight: {text}"
    );
    assert!(
        !dir.join("dest").join("payload.txt").exists(),
        "nothing should have shipped:\n{text}"
    );
}

/// The prompt skips a bump whose tag is taken and offers the next free one,
/// saying why on the option line.
#[test]
fn version_prompt_skips_a_taken_bump_and_says_why() {
    let dir = repo_between_releases("tag-taken-prompt");
    let out = run_in(&dir, &["deploy"]); // stdin is /dev/null: cancels after the offer
    let text = output_text(&out);
    let taken = git_stdout(&dir, &["rev-list", "-n", "1", "v1.0.1"]);
    assert!(
        text.contains(&format!(
            "patch         v1.0.2 (v1.0.1 is already on {})",
            &taken[..7]
        )),
        "{text}"
    );
    assert!(!text.contains("patch         v1.0.1"), "{text}");
    assert!(text.contains("minor         v1.1.0"), "{text}");
}

/// `deliver plan --version` is a preview, so the same finding is a warning.
#[test]
fn plan_with_a_taken_version_warns_and_still_plans() {
    let dir = repo_between_releases("tag-taken-plan");
    let out = run_in(&dir, &["plan", "--version", "1.0.1"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    let tagged = git_stdout(&dir, &["rev-list", "-n", "1", "v1.0.1"]);
    assert!(
        text.contains(&format!(
            "tag v1.0.1 already names {} — `deliver deploy --version` releases that commit",
            &tagged[..7]
        )),
        "{text}"
    );
    assert!(text.contains("Plan (nothing is executed)"), "{text}");
}

/// With `tag.push`, a tag a colleague pushed to origin that this clone never
/// fetched is refused too — the push would be rejected after the release.
#[test]
fn version_of_a_tag_held_only_by_origin_is_refused_when_pushing() {
    let dir = local_deploy_repo("tag-taken-remote");
    git_init_tagged(&dir, "v1.0.0");
    let first = git_stdout(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("two.txt"), "x\n").unwrap();
    let origin = tmpdir("tag-taken-remote-origin");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("tag: {enabled: true}", "tag: {enabled: true, push: true}");
    std::fs::write(&cfg, body).unwrap();
    for args in [
        vec!["add", "-A"],
        vec!["commit", "-qm", "two"],
        vec!["init", "-q", "--bare", origin.to_str().unwrap()],
        vec!["remote", "add", "origin", origin.to_str().unwrap()],
        vec!["push", "-q", "origin", "HEAD"],
        vec!["tag", "v1.0.1", first.as_str()],
        vec!["push", "-q", "origin", "v1.0.1"],
        vec!["tag", "-d", "v1.0.1"],
    ] {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(&args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(
        !tag_exists(&dir, "v1.0.1"),
        "the tag must exist only on origin"
    );

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.1"]);
    let text = output_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains(&format!(
            "tag v1.0.1 already exists on origin ({}) — run git fetch --tags to release that \
             commit, or pick another version",
            &first[..7]
        )),
        "{text}"
    );
    assert!(!dir.join("dest").join("payload.txt").exists(), "{text}");
    assert!(
        !tag_exists(&dir, "v1.0.1"),
        "the refusal must not create a tag"
    );
}

/// The tag `--version` looks for is the one `tag.name` renders, not the bare
/// release: `release-1.0.1` names the commit, and a stray `v1.0.1` elsewhere
/// is not this project's tag.
#[test]
fn the_tag_looked_up_is_the_templated_name() {
    let dir = local_deploy_repo("tag-taken-template");
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "tag: {enabled: true}",
        "tag: {enabled: true, name: 'release-{version}'}",
    );
    std::fs::write(&cfg, body).unwrap();
    git_init_tagged(&dir, "release-1.0.1");
    let first = git_stdout(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("two.txt"), "x\n").unwrap();
    commit_all(&dir, "two");
    git_in(&dir, &["tag", "v1.0.1"]);

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.1"]);
    let text = output_text(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains(&format!("release-1.0.1 names commit {}", &first[..7])),
        "{text}"
    );
    assert!(
        text.contains("tag:            release-1.0.1 (already present)"),
        "{text}"
    );
}

/// The commit was found by this checkout's `tag.name`; when that commit's own
/// config would tag the release under another name, nothing ships.
#[test]
fn a_release_whose_commit_names_its_tag_differently_is_refused() {
    let dir = local_deploy_repo("tag-template-differs");
    git_init_tagged(&dir, "v1.0.0");
    let first = git_stdout(&dir, &["rev-parse", "HEAD"]);
    let cfg = dir.join(".deliver.yml");
    let body = std::fs::read_to_string(&cfg).unwrap().replace(
        "tag: {enabled: true}",
        "tag: {enabled: true, name: 'release-{version}'}",
    );
    std::fs::write(&cfg, body).unwrap();
    commit_all(&dir, "rename the tags");
    git_in(&dir, &["tag", "release-1.0.1", first.as_str()]);

    let out = run_in(&dir, &["deploy", "-y", "--version", "1.0.1"]);
    let text = output_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains(&format!(
            "release-1.0.1 names commit {}, but that commit's own config tags this release v1.0.1",
            &first[..7]
        )),
        "{text}"
    );
    assert!(!dir.join("dest").join("payload.txt").exists(), "{text}");
    assert!(!tag_exists(&dir, "v1.0.1"), "{text}");
}

// Nested Compose layouts: real CLI and local temp targets, stub Docker only.
#[cfg(unix)]
fn nested_compose_repo(name: &str) -> (std::path::PathBuf, std::path::PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;
    let (dir, live, path) = compose_snapshot_repo(name);
    std::fs::create_dir_all(dir.join("deploy/assets")).unwrap();
    std::fs::create_dir_all(dir.join("override")).unwrap();
    std::fs::rename(
        dir.join("docker-compose.yml"),
        dir.join("deploy/compose.yml"),
    )
    .unwrap();
    std::fs::write(dir.join("override/compose.yml"), "services: {}\n").unwrap();
    std::fs::write(dir.join("deploy/assets/rules.txt"), "one\n").unwrap();
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(dir.join(".deliver.yml"), cfg.replace(
        "files: [docker-compose.yml]",
        "files: [./deploy/compose.yml, override/compose.yml]\n      include: [deploy/assets/rules.txt]"
    )).unwrap();
    let stub = dir.join("bin/docker");
    std::fs::write(
        &stub,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$PWD: $*" >> {0}/docker.log
previous=
for arg in "$@"; do
  if [ "$previous" = '-f' ] && [ ! -f "$arg" ]; then
    echo "missing compose input: $arg" >&2; exit 1
  fi
  previous=$arg
done
case "$*" in *' exec '*) test ! -e {0}/fail-health;; *) exit 0;; esac
"#,
            dir.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    commit_all(&dir, "nested fixture");
    (dir, live, path)
}

#[cfg(unix)]
fn change_nested_release(dir: &std::path::Path) {
    std::fs::write(
        dir.join("deploy/compose.yml"),
        "services:\n  web:\n    image: nginx:1.27\n",
    )
    .unwrap();
    std::fs::write(dir.join("deploy/assets/rules.txt"), "two\n").unwrap();
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace("MODE: one", "MODE: two"),
    )
    .unwrap();
    commit_all(dir, "nested release two");
    std::thread::sleep(std::time::Duration::from_millis(1100));
}

#[cfg(unix)]
#[test]
fn nested_compose_ships_distinct_basenames_and_unwinds_failed_release() {
    let (dir, live, path) = nested_compose_repo("nested-compose-unwind");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(ok, "{text}");
    assert!(live.join("deploy/compose.yml").is_file());
    assert_eq!(
        std::fs::read_to_string(live.join("override/compose.yml")).unwrap(),
        "services: {}\n"
    );
    assert!(!live.join("compose.yml").exists());
    change_nested_release(&dir);
    std::fs::write(dir.join("fail-health"), "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(!ok, "{text}");
    assert!(
        text.contains("rolled back to the previous config"),
        "{text}"
    );
    assert!(std::fs::read_to_string(live.join("deploy/compose.yml"))
        .unwrap()
        .contains("nginx:1.25"));
    assert_eq!(
        std::fs::read_to_string(live.join("deploy/assets/rules.txt")).unwrap(),
        "one\n"
    );
    assert!(std::fs::read_to_string(live.join(".env"))
        .unwrap()
        .contains("MODE='one'"));
}

#[cfg(unix)]
#[test]
fn nested_compose_rollback_recreates_missing_parents() {
    let (dir, live, path) = nested_compose_repo("nested-compose-rollback");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(ok, "{text}");
    change_nested_release(&dir);
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(ok, "{text}");
    std::fs::remove_dir_all(live.join("deploy")).unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["rollback", "-y"]);
    assert!(ok, "{text}");
    assert!(std::fs::read_to_string(live.join("deploy/compose.yml"))
        .unwrap()
        .contains("nginx:1.25"));
    assert_eq!(
        std::fs::read_to_string(live.join("deploy/assets/rules.txt")).unwrap(),
        "one\n"
    );
}

#[cfg(unix)]
#[test]
fn nested_compose_refuses_flat_legacy_target_without_target_changes() {
    let (dir, live, path) = nested_compose_repo("nested-compose-flat");
    std::fs::write(live.join("compose.yml"), "legacy bytes\n").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(
        !ok && text.contains("legacy flattened nested layout"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(live.join("compose.yml")).unwrap(),
        "legacy bytes\n"
    );
    assert!(!live.join(".deliver").exists());
    assert!(!live.join("deploy").exists());
    let log = std::fs::read_to_string(dir.join("docker.log")).unwrap_or_default();
    assert!(
        !log.contains(&format!("{}:", live.display())),
        "target docker ran: {log}"
    );
}

#[cfg(unix)]
#[test]
fn nested_compose_refuses_legacy_or_corrupt_snapshot_before_rollback() {
    for corrupt in [false, true] {
        let (dir, live, path) = nested_compose_repo(if corrupt {
            "nested-compose-corrupt"
        } else {
            "nested-compose-legacy"
        });
        let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
        assert!(ok, "{text}");
        change_nested_release(&dir);
        let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
        assert!(ok, "{text}");
        for snapshot in std::fs::read_dir(live.join(".deliver/config")).unwrap() {
            let marker = snapshot.unwrap().path().join(".layout-v1");
            if corrupt {
                std::fs::write(marker, "corrupt").unwrap();
            } else {
                std::fs::remove_file(marker).unwrap();
            }
        }
        let before = std::fs::read(live.join("deploy/compose.yml")).unwrap();
        let history = std::fs::read(live.join(".deliver/history.tsv")).unwrap();
        std::fs::write(dir.join("docker.log"), "").unwrap();
        let (ok, text) = deliver_with_path(&dir, &path, &["rollback", "-y"]);
        assert!(!ok, "{text}");
        assert!(
            text.contains(if corrupt {
                "snapshot layout mismatch"
            } else {
                "legacy nested config snapshot"
            }),
            "{text}"
        );
        assert_eq!(
            std::fs::read(live.join("deploy/compose.yml")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(live.join(".deliver/history.tsv")).unwrap(),
            history
        );
        assert_eq!(std::fs::read_to_string(dir.join("docker.log")).unwrap(), "");
    }
}

#[cfg(unix)]
#[test]
fn nested_compose_first_failure_removes_only_shipped_paths() {
    let (dir, live, path) = nested_compose_repo("nested-compose-first-failure");
    std::fs::write(live.join("keep.txt"), "keep").unwrap();
    std::fs::create_dir_all(live.join("deploy/assets")).unwrap();
    std::fs::write(live.join("deploy/assets/rules.txt"), "existing rules").unwrap();
    std::fs::write(live.join(".env"), "existing env").unwrap();
    std::fs::write(dir.join("fail-health"), "").unwrap();
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(!ok, "{text}");
    assert!(text.contains("first release: brought snap down"), "{text}");
    assert!(!live.join("deploy/compose.yml").exists());
    assert!(!live.join("override/compose.yml").exists());
    assert_eq!(
        std::fs::read_to_string(live.join(".env")).unwrap(),
        "existing env"
    );
    assert_eq!(
        std::fs::read_to_string(live.join("deploy/assets/rules.txt")).unwrap(),
        "existing rules"
    );
    assert_eq!(
        std::fs::read_to_string(live.join("keep.txt")).unwrap(),
        "keep"
    );
}

#[cfg(unix)]
#[test]
fn nested_compose_executes_paths_with_spaces_and_quotes() {
    let (dir, live, path) = nested_compose_repo("nested-compose-quotes");
    std::fs::create_dir_all(dir.join("deploy dir")).unwrap();
    let file = "deploy dir/it's compose.yml";
    std::fs::rename(dir.join("deploy/compose.yml"), dir.join(file)).unwrap();
    let cfg = std::fs::read_to_string(dir.join(".deliver.yml")).unwrap();
    std::fs::write(
        dir.join(".deliver.yml"),
        cfg.replace(
            "./deploy/compose.yml",
            &serde_json::to_string(file).unwrap(),
        ),
    )
    .unwrap();
    commit_all(&dir, "quoted nested fixture");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.1"]);
    assert!(ok, "{text}");
    assert!(std::fs::read_to_string(live.join(file))
        .unwrap()
        .contains("nginx:1.25"));
    std::fs::write(dir.join(file), "services:\n  web:\n    image: nginx:1.27\n").unwrap();
    change_nested_release(&dir);
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(ok, "{text}");
    let (ok, text) = deliver_with_path(&dir, &path, &["rollback", "-y"]);
    assert!(ok, "{text}");
    assert!(std::fs::read_to_string(live.join(file))
        .unwrap()
        .contains("nginx:1.25"));
}

#[test]
fn validate_refuses_unknown_deployer_missing_deployer_keys_and_unknown_verify() {
    let demo = |services: &str| {
        format!(
            "version: 1\napp: demo\ndefaults: {{target: prod}}\ntargets:\n  prod: {{host: demo.example.com, user: root, dir: /srv/demo}}\nservices:\n{services}"
        )
    };

    // 1. Unknown deployer
    let dir = tmpdir("validate-unknown-deployer");
    let cfg = write_config(&dir, &demo("  app:\n    deployer: ftp\n    config: {}\n"));
    let out = deliver()
        .args(["--config"])
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("✗ service 'app'"), "{err}");
    assert!(err.contains("unknown deployer 'ftp'"), "{err}");
    assert!(
        err.contains("fix the above — deliver plan would refuse this config"),
        "{err}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).trim().is_empty());

    // 2. Missing required keys on files and nginx-vhost — both reported in one pass
    let dir = tmpdir("validate-missing-keys");
    let cfg = write_config(
        &dir,
        &demo(
            "  assets:\n    deployer: files\n    config: {}\n  ingress:\n    deployer: nginx-vhost\n    config: {}\n",
        ),
    );
    let out = deliver()
        .args(["--config"])
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("✗ service 'assets'"), "{err}");
    assert!(err.contains("files: 'src' is required"), "{err}");
    assert!(err.contains("✗ service 'ingress'"), "{err}");
    assert!(err.contains("`conf:` or `vhosts:` is required"), "{err}");
    assert!(
        err.contains("fix the above — deliver plan would refuse this config"),
        "{err}"
    );

    // 3. Unknown verify check
    let dir = tmpdir("validate-unknown-verify");
    let cfg = write_config(
        &dir,
        &demo(
            "  app:\n    deployer: commands\n    config: {steps: [{command: \"echo ok\"}]}\n    verify: [{ping: \"https://demo.example.com/\"}]\n",
        ),
    );
    let out = deliver()
        .args(["--config"])
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("✗ service 'app'"), "{err}");
    assert!(err.contains("unknown verify check"), "{err}");
    assert!(err.contains("ping"), "{err}");
    assert!(
        err.contains("fix the above — deliver plan would refuse this config"),
        "{err}"
    );
}

#[test]
fn validate_catches_errors_on_disabled_services() {
    let dir = tmpdir("validate-disabled-service");
    let cfg = write_config(
        &dir,
        "version: 1\napp: demo\ndefaults: {target: prod}\ntargets:\n  prod: {host: demo.example.com, user: root, dir: /srv/demo}\nservices:\n  web:\n    deployer: commands\n    config: {steps: [{command: \"echo ok\"}]}\n  api:\n    enabled: false\n    deployer: docker-compose\n    config:\n      image:\n        name: demo-api\n        transport: ftp\n",
    );
    let out = deliver()
        .args(["--config"])
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("✗ service 'api'"), "{err}");
    assert!(err.contains("transport"), "{err}");
    assert!(err.contains("ftp"), "{err}");
    assert!(
        err.contains("fix the above — deliver plan would refuse this config"),
        "{err}"
    );
}

#[test]
fn validate_warns_not_fails_on_missing_inputs_and_unresolved_secrets() {
    // Missing nginx conf (managed vhost) and missing docker-compose include stay findings
    let dir = tmpdir("validate-missing-input");
    let cfg = write_config(
        &dir,
        r#"
version: 1
app: demo
defaults: {target: prod}
targets:
  prod: {host: demo.example.com, user: root, dir: /srv/demo}
services:
  nginx:
    deployer: nginx-vhost
    config: {conf: nginx/sample.conf}
  stack:
    deployer: docker-compose
    config:
      include: [monitoring/rules.yml]
"#,
    );
    let out = deliver()
        .args(["--config"])
        .arg(&cfg)
        .arg("validate")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("! service 'nginx': nginx-vhost: cannot read")
            && err.contains("deliver preflight"),
        "{err}"
    );
    assert!(
        err.contains("! service 'stack': docker-compose: include 'monitoring/rules.yml'")
            && err.contains("deliver preflight"),
        "{err}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("OK — demo:"));

    // Unresolved secrets in both docker-compose and nginx-vhost stay findings
    let dir = tmpdir("validate-unresolved-secrets");
    std::fs::create_dir_all(dir.join("nginx")).unwrap();
    std::fs::write(
        dir.join("nginx/site.conf"),
        "server { server_name __HOST__; }\n",
    )
    .unwrap();
    let cfg = write_config(
        &dir,
        r#"
version: 1
app: demo
defaults: {target: prod}
secrets:
  providers: [env]
  define: [DELIVER_TEST_MISSING_DB_PASS, DELIVER_TEST_MISSING_HOST]
targets:
  prod: {host: demo.example.com, user: root, dir: /srv/demo}
services:
  stack:
    deployer: docker-compose
    config:
      env_file:
        path: .env
        from_secrets: [DELIVER_TEST_MISSING_DB_PASS]
  nginx:
    deployer: nginx-vhost
    config:
      conf: nginx/site.conf
      render:
        __HOST__: "{secret:DELIVER_TEST_MISSING_HOST}"
"#,
    );
    let out = deliver()
        .args(["--config"])
        .arg(&cfg)
        .arg("validate")
        .env_remove("DELIVER_TEST_MISSING_DB_PASS")
        .env_remove("DELIVER_TEST_MISSING_HOST")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("! service 'stack':") && err.contains("deliver secrets"),
        "{err}"
    );
    assert!(
        err.contains("! service 'nginx':") && err.contains("deliver secrets"),
        "{err}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("OK — demo:"));
}

#[cfg(unix)]
#[test]
fn configs_sharing_a_target_dir_keep_separate_status_and_history_and_preserve_legacy_rows() {
    let dir = tmpdir("shared-dir-history");
    let target_dir = dir.join("shared-target");
    std::fs::create_dir_all(target_dir.join(".deliver")).unwrap();
    // Pre-existing legacy 5-column row (no app/service columns) must still count.
    std::fs::write(
        target_dir.join(".deliver/history.tsv"),
        "1\t20260101-0000-leg0001\tv0.1.0\t1111111deadbeef\t2026-01-01T00:00:00Z\n",
    )
    .unwrap();

    // Two configs in the same repo sharing one target dir:
    // - .deliver.yml (app: demo-app, compose stack)
    // - .deliveryboy/site.yml (app: demo-site, static files deployed into subdir `site`)
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo-app:latest\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("public")).unwrap();
    std::fs::write(dir.join("public/index.html"), "<h1>docs</h1>\n").unwrap();

    let app_cfg = write_config(
        &dir,
        &format!(
            r#"
version: 1
app: demo-app
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  stack:
    deployer: docker-compose
    config: {{files: [docker-compose.yml]}}
"#,
            target_dir.display()
        ),
    );
    std::fs::create_dir_all(dir.join(".deliveryboy")).unwrap();
    let site_cfg = dir.join(".deliveryboy/site.yml");
    std::fs::write(
        &site_cfg,
        format!(
            r#"
version: 1
app: demo-site
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {}}}
services:
  site:
    deployer: files
    config:
      src: public
      unpack: true
      remote_subdir: site
"#,
            target_dir.display()
        ),
    )
    .unwrap();

    // Record an app deploy, then deploy the site for real (method: local) so
    // the site's row is newer in the shared .deliver/history.tsv.
    let mut history_text =
        std::fs::read_to_string(target_dir.join(".deliver/history.tsv")).unwrap();
    history_text.push_str(
        "2\t20260916-1200-app1111\tv1.2.0\tapp1111deadbeef\t2026-09-16T12:00:00Z\tdeploy\tdemo-app\tstack\n",
    );
    std::fs::write(target_dir.join(".deliver/history.tsv"), history_text).unwrap();

    let deploy_site = deliver()
        .current_dir(&dir)
        .args(["--config"])
        .arg(&site_cfg)
        .args(["deploy", "--yes", "--version", "v2.0.0"])
        .output()
        .unwrap();
    let deploy_site_text = format!(
        "{}{}",
        String::from_utf8_lossy(&deploy_site.stdout),
        String::from_utf8_lossy(&deploy_site.stderr)
    );
    assert!(deploy_site.status.success(), "{deploy_site_text}");

    // The shared history file now contains the legacy row, the app row, and the site row.
    let shared_tsv = std::fs::read_to_string(target_dir.join(".deliver/history.tsv")).unwrap();
    assert!(
        shared_tsv.contains("\tdeploy\tdemo-site\tsite"),
        "{shared_tsv}"
    );
    assert!(
        shared_tsv.contains("\tdeploy\tdemo-app\tstack"),
        "{shared_tsv}"
    );

    // `deliver status` and `deliver history` for demo-app must show v1.2.0 (not v2.0.0)
    // and must include the legacy v0.1.0 row while hiding demo-site's deploy.
    let app_status = deliver()
        .current_dir(&dir)
        .args(["--config"])
        .arg(&app_cfg)
        .arg("status")
        .output()
        .unwrap();
    let app_status_text = format!(
        "{}{}",
        String::from_utf8_lossy(&app_status.stdout),
        String::from_utf8_lossy(&app_status.stderr)
    );
    assert!(app_status.status.success(), "{app_status_text}");
    assert!(
        app_status_text.contains("v1.2.0 · 20260916-1200-app1111"),
        "{app_status_text}"
    );
    assert!(!app_status_text.contains("v2.0.0"), "{app_status_text}");

    let app_history = deliver()
        .current_dir(&dir)
        .args(["--config"])
        .arg(&app_cfg)
        .arg("history")
        .output()
        .unwrap();
    let app_history_text = format!(
        "{}{}",
        String::from_utf8_lossy(&app_history.stdout),
        String::from_utf8_lossy(&app_history.stderr)
    );
    assert!(app_history.status.success(), "{app_history_text}");
    assert!(
        app_history_text.contains("20260916-1200-app1111"),
        "{app_history_text}"
    );
    assert!(
        app_history_text.contains("20260101-0000-leg0001"),
        "{app_history_text}"
    );
    assert!(!app_history_text.contains("v2.0.0"), "{app_history_text}");

    // `deliver status` and `deliver history` for demo-site must show v2.0.0 and
    // the legacy v0.1.0 row while hiding demo-app's deploy.
    let site_status = deliver()
        .current_dir(&dir)
        .args(["--config"])
        .arg(&site_cfg)
        .arg("status")
        .output()
        .unwrap();
    let site_status_text = format!(
        "{}{}",
        String::from_utf8_lossy(&site_status.stdout),
        String::from_utf8_lossy(&site_status.stderr)
    );
    assert!(site_status.status.success(), "{site_status_text}");
    assert!(site_status_text.contains("v2.0.0"), "{site_status_text}");
    assert!(
        !site_status_text.contains("20260916-1200-app1111"),
        "{site_status_text}"
    );

    let site_history = deliver()
        .current_dir(&dir)
        .args(["--config"])
        .arg(&site_cfg)
        .arg("history")
        .output()
        .unwrap();
    let site_history_text = format!(
        "{}{}",
        String::from_utf8_lossy(&site_history.stdout),
        String::from_utf8_lossy(&site_history.stderr)
    );
    assert!(site_history.status.success(), "{site_history_text}");
    assert!(site_history_text.contains("v2.0.0"), "{site_history_text}");
    assert!(
        site_history_text.contains("20260101-0000-leg0001"),
        "{site_history_text}"
    );
    assert!(
        !site_history_text.contains("20260916-1200-app1111"),
        "{site_history_text}"
    );
}

#[test]
fn validate_warns_when_sibling_config_for_another_app_shares_target_dir() {
    let dir = tmpdir("validate-shared-dir");
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo:latest\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("public")).unwrap();
    std::fs::write(dir.join("public/index.html"), "<h1>hi</h1>\n").unwrap();

    let app_cfg = write_config(
        &dir,
        r#"
version: 1
app: demo-app
defaults: {target: prod}
targets:
  prod: {host: app.example.com, user: deploy, dir: /srv/demo}
services:
  stack:
    deployer: docker-compose
    config: {files: [docker-compose.yml]}
"#,
    );
    std::fs::create_dir_all(dir.join(".deliveryboy")).unwrap();
    std::fs::write(
        dir.join(".deliveryboy/site.yml"),
        r#"
version: 1
app: demo-site
defaults: {target: prod}
targets:
  prod: {host: app.example.com, user: deploy, dir: /srv/demo/}
services:
  site:
    deployer: files
    config: {src: public, unpack: true, remote_subdir: site}
"#,
    )
    .unwrap();

    let out = deliver()
        .current_dir(&dir)
        .args(["--config"])
        .arg(&app_cfg)
        .arg("validate")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stderr.contains("app 'demo-app' and 'demo-site'")
            && stderr.contains("/srv/demo")
            && stderr.contains("app.example.com"),
        "{stderr}"
    );
    assert!(stdout.contains("OK — demo-app:"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn preflight_fails_when_docker_daemon_is_unreachable_before_any_remote_step() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tmpdir("preflight-docker-daemon-down");
    let live = dir.join("live");
    let bin = dir.join("bin");
    let marker = dir.join("remote-ran");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/Dockerfile"), "FROM scratch\n").unwrap();
    std::fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: demo:latest\n",
    )
    .unwrap();

    // Stub `docker`: `info` fails as if the local daemon is stopped, while
    // `compose version` and `compose config` succeed.
    let stub = bin.join("docker");
    std::fs::write(
        &stub,
        "#!/bin/sh\n\
         if [ \"$1\" = info ]; then\n\
           echo 'ERROR: Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?' >&2\n\
           exit 1\n\
         fi\n\
         exit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    std::fs::write(
        dir.join(".deliver.yml"),
        format!(
            r#"
version: 1
app: dockerpreflight
defaults: {{target: box}}
targets:
  box: {{host: localhost, method: local, sudo: false, dir: {live}}}
services:
  first:
    deployer: commands
    config:
      steps:
        - ssh: "touch {marker}"
  stack:
    deployer: docker-compose
    config:
      files: [docker-compose.yml]
      image:
        tag: demo:latest
        context: src
"#,
            live = live.display(),
            marker = marker.display()
        ),
    )
    .unwrap();

    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = deliver()
        .current_dir(&dir)
        .env("PATH", &path)
        .args(["deploy", "--yes", "--version", "1.0.0"])
        .output()
        .unwrap();
    let text = output_text(&out);
    assert_eq!(out.status.code(), Some(2), "{text}");
    assert!(
        text.contains("docker daemon is not reachable")
            && text.contains("Cannot connect to the Docker daemon"),
        "{text}"
    );
    assert!(
        text.contains("preflight failed — nothing was built, shipped, or changed."),
        "{text}"
    );
    assert!(
        !marker.exists(),
        "no deploy step may run when docker preflight fails:\n{text}"
    );
}

#[cfg(unix)]
#[test]
fn failed_block_repeats_failed_step_name_after_rollback() {
    let (dir, _live, path) = compose_snapshot_repo("failed-step-after-rollback");
    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "1.0.0"]);
    assert!(ok, "{text}");

    change_release(&dir);
    commit_all(&dir, "two");
    std::fs::write(dir.join("fail-health"), "").unwrap();

    let (ok, text) = deliver_with_path(&dir, &path, &["deploy", "--version", "2.0.0"]);
    assert!(!ok, "health check was meant to fail:\n{text}");

    let failed_block = text
        .split("▸ Failed")
        .nth(1)
        .expect("output must contain a ▸ Failed block");
    assert!(
        failed_block.contains("failed step: health check (web)"),
        "expected failed step name in ▸ Failed block:\n{failed_block}"
    );
    assert!(
        failed_block.contains("rolled back"),
        "expected rollback summary in ▸ Failed block:\n{failed_block}"
    );
}
