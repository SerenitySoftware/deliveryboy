//! Commands on a single live service. Deploy history stays a release-only log;
//! exec attempts and results go beside it in exec-history.tsv.

use crate::{config::Config, deployers::LogSource, remote::shell_quote as q};
use anyhow::{bail, Context, Result};
use std::{io::IsTerminal, path::Path};

pub fn run(
    config: &Config,
    root: &Path,
    service: &str,
    container: Option<&str>,
    interactive: bool,
    command: &[String],
) -> Result<i32> {
    let svc = config
        .services
        .get(service)
        .context("exec: unknown service")?;
    if !matches!(svc.deployer.as_str(), "files" | "hugo" | "docker-compose") {
        bail!("exec supports files, hugo and docker-compose services");
    }
    let (_, target) = config.target_for(svc)?;
    if target.hosts().len() != 1 {
        bail!("exec needs a target with exactly one host; no fleet-wide exec is supported");
    }
    if interactive && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        bail!("-it needs a terminal on stdin and stdout");
    }
    if command.is_empty() || command[0].is_empty() {
        bail!("exec needs a program after --");
    }
    let version = crate::version::resolve(
        root,
        config
            .versioning
            .as_ref()
            .and_then(|v| v.version_from.as_deref()),
    );
    let plan = crate::plan::build(config, &[service.to_owned()], root, &version)?;
    let sp = plan.first().context("exec: service has no plan")?;
    let state = sp
        .steps
        .iter()
        .find_map(|s| s.release_state.as_ref())
        .context(
            "exec: service has no release directory or history (plain file copies are unsupported)",
        )?;
    let sudo = if target.uses_sudo() { "sudo " } else { "" };
    let argv = command.iter().map(|s| q(s)).collect::<Vec<_>>().join(" ");
    let invocation = if svc.deployer == "docker-compose" {
        let (compose, dir) = sp
            .steps
            .iter()
            .find_map(|s| match &s.log_source {
                Some(LogSource::Compose { compose, dir, .. }) => Some((compose, dir)),
                _ => None,
            })
            .context("exec: missing Compose project")?;
        // Query the deployed project, not local Compose input. `exec` inherits
        // the running container's rendered environment, including after rollback.
        let select = match container {
            Some(name) if !name.is_empty() && !name.starts_with('-') => format!("C={}; printf '%s\\n' \"$SVCS\" | grep -Fx -- \"$C\" >/dev/null || {{ echo 'exec: container is not running in this project' >&2; exit 1; }}", q(name)),
            Some(_) => bail!("exec: invalid container service"),
            None => format!("if printf '%s\\n' \"$SVCS\" | grep -Fx -- {} >/dev/null; then C={}; elif [ \"$(printf '%s\\n' \"$SVCS\" | wc -l | tr -d ' ')\" = 1 ] && [ -n \"$SVCS\" ]; then C=$SVCS; else echo 'exec: choose one running Compose service with --container NAME' >&2; exit 1; fi", q(service), q(service)),
        };
        let mode = if interactive {
            ""
        } else {
            "-T --interactive=false "
        };
        format!("cd {}; SVCS=$({sudo}{compose} ps --services --status running); {select}; {sudo}{compose} exec {mode}\"$C\" {argv}", q(dir))
    } else {
        if container.is_some() {
            bail!("--container applies only to docker-compose services");
        }
        let live = state
            .live_path
            .as_ref()
            .context("exec: no live release directory")?;
        // Resolve version placeholders from what is live, never today's checkout.
        let statuses = crate::readback::read(crate::readback::collect(&plan), &config.targets);
        let status = statuses
            .first()
            .context("exec: could not read live release")?;
        let deployed = status
            .live_deploy()
            .context("exec: live release has no deploy record")?;
        if !status.reachable {
            bail!("exec: target is unreachable");
        }
        let mut env = String::new();
        if let Some(values) = svc.config.get("env").and_then(|v| v.as_mapping()) {
            for (key, value) in values {
                let key = key.as_str().context("exec: env name must be text")?;
                if key.is_empty()
                    || !key.bytes().enumerate().all(|(i, b)| {
                        b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                    })
                {
                    bail!("exec: invalid env name");
                }
                let value = value
                    .as_str()
                    .context("exec: env value must be text")?
                    .replace("{version}", deployed.release.trim_start_matches('v'))
                    .replace("{release}", &deployed.release)
                    .replace("{deploy}", &deployed.deploy_id)
                    .replace("{sha}", &deployed.sha.chars().take(7).collect::<String>());
                env.push_str(&format!("export {key}={}; ", q(&value)));
            }
        }
        let script = format!("set -e; cd {}; {env}{argv}", q(live));
        format!("{sudo}sh -c {}", q(&script))
    };
    let audit_dir = Path::new(&state.history_path)
        .parent()
        .context("exec: invalid history path")?;
    let audit = audit_dir
        .join("exec-history.tsv")
        .to_string_lossy()
        .into_owned();
    let actor = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .context("exec: cannot identify the local operator")?;
    // Scrub before JSON escaping: quoted/newline-containing secret arguments
    // must not evade redaction or add forged history rows.
    let clean = crate::secrets::redact::scrub;
    let record = serde_json::to_string(&serde_json::json!({
        "id": crate::remote::nonce(), "actor": clean(&actor),
        "ssh_user": clean(&target.ssh.user), "service": clean(service),
        "target": clean(&sp.target), "host": clean(&sp.host),
        "command": command.iter().map(|s| clean(s)).collect::<Vec<_>>(),
        "container": container.map(clean), "interactive": interactive,
    }))?;
    let script = audited(&invocation, &audit, &record, sudo);
    if interactive {
        crate::ui::note(
            "WARNING: -it sends raw terminal bytes; input and output bypass the secrets scrubber.",
        );
        let mut cmd = if target.is_local() {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", &script]);
            cmd
        } else {
            let mut cmd = std::process::Command::new("ssh");
            cmd.args(["-tt", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
                .args(target.ssh_args())
                .arg(format!("{}@{}", target.ssh.user, sp.host))
                .arg(&script);
            cmd
        };
        Ok(if cmd.status()?.success() { 0 } else { 1 })
    } else {
        match crate::remote::stream(&target, &sp.host, &script) {
            Ok(ok) => Ok(if ok { 0 } else { 1 }),
            Err(err) => {
                crate::ui::fail(format!("exec transport failed: {err}"));
                Ok(1)
            }
        }
    }
}

fn audited(invocation: &str, history: &str, record: &str, sudo: &str) -> String {
    // A failed start write stops the command. A lost connection can leave a
    // start without a finish, which means unknown, never success.
    format!("umask 077; audit() {{ printf '%s\\t%s\\t%s\\n' \"$(date -u +%Y-%m-%dT%H:%M:%SZ)\" \"$1\" {} | {sudo}tee -a {} >/dev/null; }}; audit started || exit 1; ( set -e; {invocation} ); RC=$?; audit \"exit:$RC\" || exit 1; exit \"$RC\"", q(record), q(history))
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn audit_failure_prevents_execution_and_command_failure_is_recorded() {
        let dir = std::env::temp_dir().join(crate::remote::nonce());
        std::fs::create_dir_all(&dir).unwrap();
        let history = dir.join("history");
        let cmd = super::audited(
            "exit 7",
            history.to_str().unwrap(),
            r#"{"command":["quote'\n"]}"#,
            "",
        );
        let out = std::process::Command::new("sh")
            .args(["-c", &cmd])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7));
        let text = std::fs::read_to_string(&history).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains("\tstarted\t") && text.contains("\texit:7\t"));
        let cmd = super::audited(
            "touch SHOULD_NOT_EXIST",
            "/no-such-deliver-dir/history",
            "{}",
            "",
        );
        assert!(!std::process::Command::new("sh")
            .current_dir(&dir)
            .args(["-c", &cmd])
            .output()
            .unwrap()
            .status
            .success());
        assert!(!dir.join("SHOULD_NOT_EXIST").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
