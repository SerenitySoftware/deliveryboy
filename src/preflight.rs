//! Preflight — cheap checks that run before anything is built or mutated.
//!
//! The point is ordering: a missing `hugo`, an unreadable conf, or an SSH key
//! that isn't loaded should fail in seconds, *before* we touch the target. See
//! docs/deploy-lifecycle.md. Every problem is reported in one pass rather than
//! one-at-a-time.

use crate::config::{Config, DnsCheck, Target};
use crate::deployers::{ComposeProject, StepKind};
use crate::plan::ServicePlan;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

pub struct Report {
    pub problems: Vec<String>,
    pub checked: Vec<String>,
    /// Printed, but not problems: the run goes on.
    pub warnings: Vec<String>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

fn have(tool: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {tool}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Tools the compiled plan will invoke locally.
fn tools_needed(plan: &[ServicePlan]) -> BTreeSet<String> {
    let mut tools = BTreeSet::new();
    for sp in plan {
        for step in &sp.steps {
            match &step.kind {
                StepKind::Command { command, .. } => {
                    // First word of the command line is the binary.
                    if let Some(first) = command.split_whitespace().next() {
                        if !first.contains('=') && !first.starts_with('(') {
                            tools.insert(first.to_string());
                        }
                    }
                }
                StepKind::Ssh { .. } => {
                    tools.insert("ssh".into());
                }
                StepKind::Http { .. } => {
                    tools.insert("curl".into());
                }
                // Written by the CLI itself — no external tool needed.
                StepKind::WriteFile { .. } => {}
                StepKind::ShipImage { .. } => {
                    tools.insert("docker".into());
                    tools.insert("tar".into());
                    tools.insert("ssh".into());
                }
                StepKind::ShipTarball { .. } => {
                    if step.remote_tools.iter().any(|t| t == "rsync") {
                        tools.insert("rsync".into());
                        tools.insert("ssh".into());
                    }
                }
                StepKind::TerraformGuard { binary, .. }
                | StepKind::TerraformOutputs { binary, .. } => {
                    tools.insert(binary.clone());
                }
            }
        }
    }
    // Shell builtins / control words are not binaries.
    for skip in [
        "set", "if", "cd", "test", "[", "printf", "echo", "for", "while",
    ] {
        tools.remove(skip);
    }
    tools
}

/// Binaries the plan's steps run on each (target, host), as the deployers
/// declared them. Declared rather than parsed: an ssh step is a compound shell
/// script, and some of them install their own tool when it is absent.
fn remote_tools_needed(plan: &[ServicePlan]) -> BTreeMap<(String, String), BTreeSet<String>> {
    let mut needed: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for sp in plan {
        for step in &sp.steps {
            if step.remote_tools.is_empty() {
                continue;
            }
            needed
                .entry((sp.target.clone(), sp.host.clone()))
                .or_default()
                .extend(step.remote_tools.iter().cloned());
        }
    }
    needed
}

/// One shell script that prints the name of every tool the target lacks, one
/// per line, and nothing else. A name with a space is a subcommand
/// (`docker compose` is a plugin, so `docker` alone proves nothing about it).
///
/// The sbin directories are appended because a deploy user's non-interactive
/// `PATH` usually omits them while the `sudo` the steps run under does not —
/// `nginx` lives in `/usr/sbin` on Debian. Probing through sudo instead would
/// fail on a host whose sudoers allows only the commands the deploy runs.
fn probe_script(tools: &BTreeSet<String>) -> String {
    let mut script = String::from("PATH=\"$PATH:/usr/local/sbin:/usr/sbin:/sbin\"");
    for tool in tools {
        let quoted = crate::remote::shell_quote(tool);
        let probe = if tool.contains(' ') {
            format!("{tool} version")
        } else {
            format!("command -v {quoted}")
        };
        script.push_str(&format!(
            "; {probe} >/dev/null 2>&1 || printf '%s\\n' {quoted}"
        ));
    }
    script.push_str("; true");
    script
}

/// The tools in `tools` that the target does not have, in one round trip.
fn missing_remote_tools(
    target: &Target,
    host: &str,
    tools: &BTreeSet<String>,
) -> Result<Vec<String>, String> {
    let script = probe_script(tools);
    let output = if target.is_local() {
        Command::new("sh").arg("-c").arg(&script).output()
    } else {
        Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
            .args(target.ssh_args())
            .arg(format!("{}@{host}", target.ssh.user))
            .arg(&script)
            .stderr(Stdio::null())
            .output()
    };
    match output {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| tools.contains(*line))
            .map(str::to_string)
            .collect()),
        _ => Err(format!(
            "could not check the tools on {}",
            where_on(target, host)
        )),
    }
}

/// Prints `missing` when there is no `sudo` and `password` when it would ask
/// for one, and nothing otherwise. Only those two: a host whose sudoers allows
/// just the commands the deploy runs refuses `true` and still deploys fine.
fn sudo_probe_script(sudo: &str) -> String {
    let q = crate::remote::shell_quote(sudo);
    format!(
        "PATH=\"$PATH:/usr/local/sbin:/usr/sbin:/sbin\"; \
         command -v {q} >/dev/null 2>&1 || {{ echo missing; exit 0; }}; \
         {q} -n true 2>&1 >/dev/null | grep -qi 'password is required' && echo password; true"
    )
}

/// Whether the `sudo` every step runs under will work, for a target that uses
/// it. Without it the first mutating step fails — the deploy lock, before the
/// lock learned to say why — and nothing in the output names `sudo`.
fn sudo_problem(target: &Target, host: &str) -> Option<String> {
    let script = sudo_probe_script("sudo");
    let output = if target.is_local() {
        Command::new("sh").arg("-c").arg(&script).output()
    } else {
        Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
            .args(target.ssh_args())
            .arg(format!("{}@{host}", target.ssh.user))
            .arg(&script)
            .stderr(Stdio::null())
            .output()
    };
    let answer = String::from_utf8_lossy(&output.ok()?.stdout)
        .trim()
        .to_string();
    let why = match answer.as_str() {
        "missing" => "sudo is not installed",
        "password" => "sudo needs a password",
        _ => return None,
    };
    Some(format!(
        "{why} on {}, and every step on this target runs under it — set `sudo: false` \
         on the target for a root login, or allow sudo without a password",
        where_on(target, host)
    ))
}

/// How a report line names the machine a remote check ran on.
fn where_on(target: &Target, host: &str) -> String {
    if target.is_local() {
        "the local target".to_string()
    } else {
        format!("{}@{host}", target.ssh.user)
    }
}

/// Local files the config points at must exist before we build or ship.
fn input_files(config: &Config, repo_root: &Path) -> Vec<(String, bool)> {
    let mut checks = Vec::new();
    for service in config.services.values() {
        if !service.enabled {
            continue;
        }
        for key in ["conf", "source", "src", "script"] {
            if let Some(rel) = service.config.get(key).and_then(|v| v.as_str()) {
                // `script` may carry arguments ("nginx/x.sh activate").
                let path = rel.split_whitespace().next().unwrap_or(rel);
                // Artifacts the deploy itself produces (e.g. the hugo tarball) don't exist yet.
                if path.ends_with(".tar.gz") {
                    continue;
                }
                // Nor does a `files` build's output on a clean checkout: the
                // `build:` step that creates `src` runs after preflight.
                if key == "src" && service.config.get("build").is_some() {
                    continue;
                }
                let full = repo_root.join(path);
                checks.push((path.to_string(), full.exists()));
            }
        }
        // The Compose files are the one input that deployer hangs on, and
        // without this a misspelled one is found only at `scp`, after the
        // image build.
        if service.deployer == "docker-compose" {
            for rel in crate::deployers::docker_compose::input_files(&service.config) {
                let exists = repo_root.join(&rel).exists();
                checks.push((rel, exists));
            }
        }
        if let Some(vhosts) = service.config.get("vhosts").and_then(|v| v.as_sequence()) {
            for vh in vhosts {
                if let Some(rel) = vh.get("conf").and_then(|v| v.as_str()) {
                    checks.push((rel.to_string(), repo_root.join(rel).exists()));
                }
            }
        }
    }
    checks
}

/// Maximum time `preflight` waits for `docker info` to confirm the local
/// Docker daemon is answering.
const DOCKER_INFO_TIMEOUT: Duration = Duration::from_secs(10);

/// Cap buffered stderr bytes forwarded from the `docker info` reader thread;
/// only the first non-empty line is reported, while the pipe keeps draining.
const DOCKER_INFO_MAX_STDERR_BYTES: usize = 64 * 1024;

/// Probe local Docker daemon reachability with a bounded wall-clock timeout.
/// Stderr is drained on a background thread so a noisy failure cannot block on
/// a full pipe, and both child polling and stderr collection share `timeout`
/// so a lingering child helper holding the pipe never delays return.
fn probe_docker_daemon(mut cmd: Command, timeout: Duration) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run `docker info`: {e}"))?;

    let (stderr_tx, stderr_rx) = mpsc::channel();
    if let Some(mut pipe) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sent < DOCKER_INFO_MAX_STDERR_BYTES {
                            let take = n.min(DOCKER_INFO_MAX_STDERR_BYTES - sent);
                            if stderr_tx.send(chunk[..take].to_vec()).is_err() {
                                break;
                            }
                            sent += take;
                        }
                    }
                }
            }
        });
    } else {
        drop(stderr_tx);
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    let _ = child.kill();
                    let _ = child.wait();
                    let secs = timeout.as_secs();
                    let budget = if secs > 0 && timeout.subsec_nanos() == 0 {
                        format!("{secs}s")
                    } else {
                        format!("{:.1}s", timeout.as_secs_f64())
                    };
                    return Err(format!(
                        "docker daemon did not respond to `docker info` within {budget} — start Docker and try again"
                    ));
                };
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not wait on `docker info`: {e}"));
            }
        }
    };

    if status.success() {
        return Ok(());
    }

    let mut stderr_bytes = Vec::new();
    loop {
        match stderr_rx.try_recv() {
            Ok(chunk) => {
                stderr_bytes.extend_from_slice(&chunk);
                continue;
            }
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {}
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match stderr_rx.recv_timeout(remaining) {
            Ok(chunk) => stderr_bytes.extend_from_slice(&chunk),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    let stderr_text = String::from_utf8_lossy(&stderr_bytes);
    let detail = stderr_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(crate::secrets::redact::scrub);

    match detail {
        Some(msg) => Err(format!(
            "docker daemon is not reachable (`docker info` failed: {msg}) — start Docker and try again"
        )),
        None => Err(format!(
            "docker daemon is not reachable (`docker info` exited {status}) — start Docker and try again"
        )),
    }
}

fn docker_daemon_reachable() -> Result<(), String> {
    let mut cmd = Command::new("docker");
    cmd.arg("info");
    probe_docker_daemon(cmd, DOCKER_INFO_TIMEOUT)
}

/// How long `<binary> version` may take.
const TERRAFORM_VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// How long each of `init` and `validate` may take during preflight.
const TERRAFORM_PROBE_TIMEOUT: Duration = Duration::from_secs(120);
/// Cap on stdout and on stderr kept from a probe.
const PROBE_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// How long to keep reading a probe's pipes after it exits, in case a helper
/// it started still holds them open.
const PROBE_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// The result of a bounded probe: what the command printed (stdout, then
/// stderr, each capped), or why it could not be run to completion.
enum Probe {
    Exited { success: bool, output: String },
    TimedOut,
    Spawn(String),
}

fn drain_pipe<R: Read + Send + 'static>(mut pipe: R, tx: mpsc::Sender<Vec<u8>>) {
    std::thread::spawn(move || {
        let mut sent = 0usize;
        let mut chunk = [0u8; 4096];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if sent < PROBE_MAX_OUTPUT_BYTES {
                        let take = n.min(PROBE_MAX_OUTPUT_BYTES - sent);
                        if tx.send(chunk[..take].to_vec()).is_err() {
                            break;
                        }
                        sent += take;
                    }
                }
            }
        }
    });
}

fn collect(rx: &mpsc::Receiver<Vec<u8>>, deadline: Instant) -> Vec<u8> {
    let mut bytes = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(chunk) => {
                bytes.extend_from_slice(&chunk);
                continue;
            }
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {}
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(_) => break,
        }
    }
    bytes
}

/// Run `cmd` with no stdin and at most `timeout` of wall clock. Both pipes are
/// drained on background threads (capped), so neither a chatty command nor a
/// helper that keeps a pipe open can stall the caller.
fn run_probe(mut cmd: Command, timeout: Duration) -> Probe {
    let mut child = match cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Probe::Spawn(e.to_string()),
    };
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    if let Some(pipe) = child.stdout.take() {
        drain_pipe(pipe, out_tx);
    }
    if let Some(pipe) = child.stderr.take() {
        drain_pipe(pipe, err_tx);
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Probe::TimedOut;
                };
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Probe::Spawn(format!("could not wait on the command: {e}"));
            }
        }
    };
    let grace = Instant::now() + PROBE_DRAIN_GRACE.min(timeout);
    let mut bytes = collect(&out_rx, grace);
    bytes.extend(collect(&err_rx, grace));
    Probe::Exited {
        success: status.success(),
        output: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// The first few non-empty lines of a probe's output, scrubbed of secrets and
/// joined onto one line.
fn probe_detail(output: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(max_lines)
        .collect();
    let joined = crate::secrets::redact::scrub(&lines.join(" / "));
    if joined.chars().count() > 600 {
        let cut: String = joined.chars().take(600).collect();
        format!("{cut}…")
    } else {
        joined
    }
}

fn budget(timeout: Duration) -> String {
    format!("{}s", timeout.as_secs())
}

/// Does the Terraform root hold at least one `.tf` or `.tf.json` file?
fn has_terraform_files(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                e.path().is_file() && (name.ends_with(".tf") || name.ends_with(".tf.json"))
            })
        })
        .unwrap_or(false)
}

/// `{secret:NAME}` references in an env value.
fn secret_refs(value: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("{secret:") {
        let after = &rest[start + "{secret:".len()..];
        let Some(end) = after.find('}') else {
            break;
        };
        names.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    names
}

/// Local checks for every enabled `terraform` service, run before any release
/// starts: the Terraform root and the files it reads exist, the env's secrets
/// resolve, the binary answers, and the configuration validates. Nothing here
/// touches remote state: `init` runs with `-backend=false` unless the service
/// sets `preflight_init: true`.
fn terraform_checks(
    config: &Config,
    repo_root: &Path,
    missing_tools: &BTreeSet<String>,
    problems: &mut Vec<String>,
    checked: &mut Vec<String>,
) {
    let mut resolver = None;
    for (name, service) in &config.services {
        if !service.enabled || service.deployer != "terraform" {
            continue;
        }
        // A config that does not parse is reported by the plan compiler.
        let Ok(parsed) = crate::deployers::terraform::parse_config(&service.config) else {
            continue;
        };
        let (_, files) = crate::deployers::terraform::terraform_inputs(&service.config);
        let mut inputs_ok = true;

        let dir = repo_root.join(&parsed.dir);
        if !dir.exists() {
            problems.push(format!("{MISSING_FILE}{}", parsed.dir));
            inputs_ok = false;
        } else if !dir.is_dir() {
            problems.push(format!(
                "{name}: terraform dir {} is not a directory",
                parsed.dir
            ));
            inputs_ok = false;
        } else if !has_terraform_files(&dir) {
            problems.push(format!(
                "{name}: terraform dir {} has no .tf or .tf.json files",
                parsed.dir
            ));
            inputs_ok = false;
        }
        for rel in files {
            if !dir.join(&rel).is_file() {
                let path = Path::new(&parsed.dir).join(&rel);
                problems.push(format!("{MISSING_FILE}{}", path.display()));
                inputs_ok = false;
            }
        }

        // Secrets the env refers to must resolve, or the run dies at its
        // first step with the plan.
        let mut env_ok = true;
        for (key, raw) in &parsed.env {
            for secret in secret_refs(raw) {
                let resolver = match &resolver {
                    Some(r) => r,
                    None => match crate::secrets::resolver(config, repo_root) {
                        Ok(r) => resolver.insert(r),
                        Err(e) => {
                            problems.push(format!("{name}: cannot read secrets config: {e:#}"));
                            env_ok = false;
                            continue;
                        }
                    },
                };
                let optional = resolver.definition(&secret).is_some_and(|d| !d.required);
                if resolver.get(&secret).is_none() && !optional {
                    problems.push(format!(
                        "{name}: env {key} needs secret '{secret}', which no provider has ({})",
                        resolver.describe()
                    ));
                    env_ok = false;
                }
            }
        }

        let binary = &parsed.binary;
        // `tools_needed` already reported a binary the plan runs and `have`
        // could not find; do not say it twice.
        let on_path = !missing_tools.contains(binary) && have(binary);
        if !on_path {
            if !missing_tools.contains(binary) {
                problems.push(format!(
                    "{name}: required tool not installed locally: {binary}"
                ));
            }
            continue;
        }
        let mut version = Command::new(binary);
        version.arg("version");
        match run_probe(version, TERRAFORM_VERSION_TIMEOUT) {
            Probe::Exited { success: true, .. } => {
                checked.push(format!("{name}: `{binary} version` answers"));
            }
            Probe::Exited {
                success: false,
                output,
            } => {
                let detail = probe_detail(&output, 1);
                problems.push(format!(
                    "{name}: `{binary} version` failed{}",
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                ));
                continue;
            }
            Probe::TimedOut => {
                problems.push(format!(
                    "{name}: `{binary} version` did not answer within {}",
                    budget(TERRAFORM_VERSION_TIMEOUT)
                ));
                continue;
            }
            Probe::Spawn(e) => {
                problems.push(format!("{name}: cannot run `{binary} version`: {e}"));
                continue;
            }
        }
        // Validation needs the root to be readable and the env to be known.
        if !inputs_ok || !env_ok {
            continue;
        }

        let mut init_env: Vec<(String, String)> = Vec::new();
        if parsed.preflight_init {
            for (key, raw) in &parsed.env {
                let mut value = raw.clone();
                for secret in secret_refs(raw) {
                    let found = resolver
                        .as_ref()
                        .and_then(|r| r.get(&secret))
                        .map(|f| f.value)
                        .unwrap_or_default();
                    value = value.replace(&format!("{{secret:{secret}}}"), &found);
                }
                init_env.push((key.clone(), value));
            }
        }
        let initialized = dir.join(".terraform").is_dir();
        if !initialized || parsed.preflight_init {
            let mut init = Command::new(binary);
            init.current_dir(&dir).arg("init").arg("-input=false");
            if !parsed.preflight_init {
                init.arg("-backend=false");
            } else {
                for item in &parsed.backend_config {
                    init.arg(format!("-backend-config={item}"));
                }
            }
            init.args(["-no-color"]).envs(init_env.iter().cloned());
            let shown = if parsed.preflight_init {
                format!("{binary} init -input=false")
            } else {
                format!("{binary} init -backend=false -input=false")
            };
            match run_probe(init, TERRAFORM_PROBE_TIMEOUT) {
                Probe::Exited { success: true, .. } => {}
                Probe::Exited {
                    success: false,
                    output,
                } => {
                    problems.push(format!(
                        "{name}: `{shown}` failed in {}: {}",
                        parsed.dir,
                        probe_detail(&output, 8)
                    ));
                    continue;
                }
                Probe::TimedOut => {
                    problems.push(format!(
                        "{name}: `{shown}` did not finish within {}",
                        budget(TERRAFORM_PROBE_TIMEOUT)
                    ));
                    continue;
                }
                Probe::Spawn(e) => {
                    problems.push(format!("{name}: cannot run `{shown}`: {e}"));
                    continue;
                }
            }
        }
        let mut validate = Command::new(binary);
        validate
            .current_dir(&dir)
            .args(["validate", "-no-color"])
            .envs(init_env.iter().cloned());
        match run_probe(validate, TERRAFORM_PROBE_TIMEOUT) {
            Probe::Exited { success: true, .. } => {
                checked.push(format!("{name}: `{binary} validate` passes"));
            }
            Probe::Exited {
                success: false,
                output,
            } => problems.push(format!(
                "{name}: `{binary} validate` rejects {}: {}",
                parsed.dir,
                probe_detail(&output, 8)
            )),
            Probe::TimedOut => problems.push(format!(
                "{name}: `{binary} validate` did not finish within {}",
                budget(TERRAFORM_PROBE_TIMEOUT)
            )),
            Probe::Spawn(e) => {
                problems.push(format!("{name}: cannot run `{binary} validate`: {e}"))
            }
        }
    }
}

/// `docker compose` is a plugin, so `docker` on the path proves nothing.
fn have_compose() -> bool {
    Command::new("docker")
        .args(["compose", "version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn run_docker(dir: &Path, args: &[String]) -> std::io::Result<Output> {
    Command::new("docker")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(from, to).map(|_| ())
    }
}

fn write_secret_file(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(contents.as_bytes())
}

/// Have `docker compose config --quiet` parse, merge and interpolate the
/// project exactly as the target's root will hold it — the Compose files and
/// includes where the ship steps put them, and the rendered `.env`, which a
/// service's `env_file:` needs and a clean checkout does not have. It needs no
/// daemon and touches nothing remote. The scratch copy, `.env` included, is
/// removed before this returns.
fn compose_config(
    project: &ComposeProject,
    repo_root: &Path,
    scratch: &Path,
    run: &dyn Fn(&Path, &[String]) -> std::io::Result<Output>,
) -> ComposeVerdict {
    let _ = std::fs::remove_dir_all(scratch);
    // Compose names files by absolute path; the scratch copy's means nothing
    // to the operator, the root-relative one does. Both spellings, longest
    // first: on macOS the temp dir is a symlink into `/private`.
    let mut prefixes = vec![format!("{}/", scratch.display())];
    let result = (|| {
        std::fs::create_dir_all(scratch)
            .map_err(|e| format!("cannot create {}: {e}", scratch.display()))?;
        if let Ok(real) = scratch.canonicalize() {
            prefixes.push(format!("{}/", real.display()));
        }
        prefixes.sort_by_key(|p| std::cmp::Reverse(p.len()));
        for (src, dest) in &project.layout {
            copy_tree(&repo_root.join(src), &scratch.join(dest))
                .map_err(|e| format!("cannot copy {src} to validate it: {e}"))?;
        }
        if let Some((path, contents)) = &project.env {
            write_secret_file(&scratch.join(path), contents)
                .map_err(|e| format!("cannot render {path} to validate it: {e}"))?;
        }
        let mut args = vec!["compose".to_string()];
        for file in &project.files {
            args.extend(["-f".to_string(), file.clone()]);
        }
        args.extend(
            ["-p", &project.project, "config", "--quiet"]
                .iter()
                .map(|a| a.to_string()),
        );
        run(scratch, &args).map_err(|e| format!("cannot run docker compose: {e}"))
    })();
    let _ = std::fs::remove_dir_all(scratch);
    let output = match result {
        Ok(output) => output,
        Err(why) => return ComposeVerdict::Unchecked(why),
    };

    // Values are scrubbed in case a parse error quotes a line of `.env`.
    let tidy = |line: &str| {
        let mut line = line.to_string();
        for prefix in &prefixes {
            line = line.replace(prefix.as_str(), "");
        }
        crate::secrets::redact::scrub(line.trim())
    };
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    for line in String::from_utf8_lossy(&output.stderr).lines() {
        if line.trim().is_empty() {
            continue;
        }
        if line.contains("level=warning") {
            let msg = line
                .split_once("msg=\"")
                .map(|(_, rest)| rest.strip_suffix('"').unwrap_or(rest).replace("\\\"", "\""))
                .unwrap_or_else(|| line.to_string());
            warnings.push(tidy(&msg));
        } else {
            errors.push(tidy(line));
        }
    }
    if output.status.success() {
        return ComposeVerdict::Valid(warnings);
    }
    let why = if errors.is_empty() {
        format!("exited {}", output.status)
    } else {
        errors.join("; ")
    };
    // An `env_file:` this deploy does not render may be kept on the target by
    // hand; it is missing here, not necessarily there, so say so and go on.
    if project.env.is_none() && why.starts_with("env file ") && why.contains(" not found") {
        return ComposeVerdict::Unchecked(format!(
            "{why} — this deploy does not render it, so it must already be on the target"
        ));
    }
    ComposeVerdict::Invalid(why)
}

enum ComposeVerdict {
    /// Parsed and merged; Compose's warnings (an unset `${VAR}` is one).
    Valid(Vec<String>),
    /// Could not be checked here, and that is not the project's fault.
    Unchecked(String),
    /// Compose refused it, and the target's `docker compose` would too.
    Invalid(String),
}

/// SSH must work without a prompt, or the deploy stalls mid-flight. Uses the
/// target's configured login method (identity file, jump host, options).
fn ssh_reachable(target: &Target, host: &str) -> Result<(), String> {
    if target.is_local() {
        return Ok(()); // nothing to reach
    }
    let status = Command::new("ssh")
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
        .args(target.ssh_args())
        .arg(format!("{}@{host}", target.ssh.user))
        .arg("true")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() => Ok(()),
        _ => {
            let hint = match target.ssh.key.as_deref() {
                Some(key) => format!("check the identity file ({key}) and access"),
                None => "load your key (ssh-add), or set targets.<name>.ssh.key".to_string(),
            };
            Err(format!(
                "cannot ssh non-interactively to {}@{host}:{} — {hint}",
                target.ssh.user, target.ssh.port
            ))
        }
    }
}

/// Every name a certificate step will ask a CA for, by (target, host).
fn cert_names(plan: &[ServicePlan]) -> BTreeMap<(String, String), BTreeSet<String>> {
    let mut names: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for sp in plan {
        for step in &sp.steps {
            if step.cert_domains.is_empty() {
                continue;
            }
            names
                .entry((sp.target.clone(), sp.host.clone()))
                .or_default()
                .extend(step.cert_domains.iter().cloned());
        }
    }
    names
}

/// The addresses a name resolves to here, or `None` when it does not.
fn resolve(name: &str) -> Option<BTreeSet<IpAddr>> {
    let addrs: BTreeSet<IpAddr> = (name, 443)
        .to_socket_addrs()
        .ok()?
        .map(|a| a.ip())
        .collect();
    (!addrs.is_empty()).then_some(addrs)
}

/// The name ssh would actually dial: a `Host` alias in `~/.ssh/config` is not
/// something DNS can answer for.
fn dial_name(host: &str) -> String {
    Command::new("ssh")
        .args(["-G", host])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .find_map(|line| line.strip_prefix("hostname ").map(str::to_string))
        })
        .unwrap_or_else(|| host.to_string())
}

fn show(addrs: &BTreeSet<IpAddr>) -> String {
    addrs
        .iter()
        .map(|a| a.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// One line per certificate name that does not resolve to the target, and
/// nothing when they agree. A wildcard cannot be looked up, and a name still
/// holding a placeholder is refused at compile time, so neither is asked.
fn dns_mismatches(
    names: &BTreeSet<String>,
    host: &str,
    lookup: impl Fn(&str) -> Option<BTreeSet<IpAddr>>,
) -> Vec<String> {
    let checkable: Vec<&String> = names
        .iter()
        .filter(|n| !n.starts_with("*.") && !n.contains("__") && !n.contains(['{', '$']))
        .collect();
    if checkable.is_empty() {
        return Vec::new();
    }
    let Some(target) = lookup(host) else {
        return vec![format!(
            "target {host} does not resolve here — cannot check that {} point at it",
            checkable
                .iter()
                .map(|n| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )];
    };
    checkable
        .into_iter()
        .filter_map(|name| match lookup(name) {
            None => Some(format!(
                "{name} does not resolve — target {host} is {}; certbot cannot issue it until it does",
                show(&target)
            )),
            Some(addrs) if addrs.is_disjoint(&target) => Some(format!(
                "{name} resolves to {} — target {host} is {}",
                show(&addrs),
                show(&target)
            )),
            Some(_) => None,
        })
        .collect()
}

/// How a missing input file is reported, ahead of its path.
pub const MISSING_FILE: &str = "missing file referenced by config: ";

/// `also_hosts` are (target, host) pairs to probe on top of the plan's own —
/// how `deliver preflight` still checks reachability for a service whose plan
/// would not compile. Empty for every other caller.
pub fn run(
    config: &Config,
    plan: &[ServicePlan],
    repo_root: &Path,
    check_remote: bool,
    also_hosts: &[(String, String)],
) -> Report {
    let mut problems = Vec::new();
    let mut checked = Vec::new();
    let mut warnings = Vec::new();

    // 1. local tooling
    let tools = tools_needed(plan);
    let (present, missing): (Vec<&String>, Vec<&String>) = tools.iter().partition(|t| have(t));
    if !present.is_empty() {
        checked.push(format!(
            "{} tool(s) present: {}",
            present.len(),
            present
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let missing_tools: Vec<String> = missing.iter().map(|t| t.to_string()).collect();
    for tool in missing {
        problems.push(format!("required tool not installed locally: {tool}"));
    }

    // 1b. local docker daemon — when the plan invokes `docker` locally, confirm
    // the daemon is answering before any remote step or build starts. Skipped
    // on `--dry-run` (`!check_remote`) so offline compose/config validation
    // still works without a running daemon.
    if check_remote && present.iter().any(|t| *t == "docker") {
        match docker_daemon_reachable() {
            Ok(()) => checked.push("docker daemon reachable".to_string()),
            Err(problem) => problems.push(problem),
        }
    }

    // 1c. terraform services: root, input files, secrets, binary, validate
    let missing_names: BTreeSet<String> = missing_tools.into_iter().collect();
    terraform_checks(
        config,
        repo_root,
        &missing_names,
        &mut problems,
        &mut checked,
    );

    // 2. input files
    let files = input_files(config, repo_root);
    let found = files.iter().filter(|(_, exists)| *exists).count();
    if found > 0 {
        checked.push(format!("{found} input file(s) present"));
    }
    for (path, exists) in &files {
        if !exists {
            problems.push(format!("{MISSING_FILE}{path}"));
        }
    }

    // 2b. each Compose project parses and merges. A file that exists but does
    // not would otherwise get as far as `start services`, after the live
    // config is overwritten — and that step's undo runs the same broken file.
    let mut seen = BTreeSet::new();
    let projects: Vec<(&str, &ComposeProject)> = plan
        .iter()
        .flat_map(|sp| {
            sp.steps
                .iter()
                .filter_map(move |s| s.compose_project.as_ref().map(|c| (sp.service.as_str(), c)))
        })
        .filter(|(service, _)| seen.insert(*service))
        .collect();
    if !projects.is_empty() {
        if have_compose() {
            for (service, project) in projects {
                // A missing input is already a problem above; validating
                // without it would only say so again, less clearly.
                if project
                    .layout
                    .iter()
                    .any(|(src, _)| !repo_root.join(src).exists())
                {
                    continue;
                }
                let scratch = std::env::temp_dir()
                    .join(format!("deliver-compose-{}-{service}", std::process::id()));
                match compose_config(project, repo_root, &scratch, &run_docker) {
                    ComposeVerdict::Valid(lines) => {
                        checked.push(format!("{service}: Compose project validates"));
                        warnings.extend(lines.into_iter().map(|l| format!("{service}: {l}")));
                    }
                    ComposeVerdict::Unchecked(why) => warnings.push(format!(
                        "{service}: Compose project not validated locally: {why}"
                    )),
                    ComposeVerdict::Invalid(why) => problems.push(format!(
                        "{service}: docker compose config rejects the project: {why}"
                    )),
                }
            }
        } else {
            warnings.push(
                "Compose project not validated: `docker compose` is not installed locally"
                    .to_string(),
            );
        }
    }

    // 3. remote reachability (skipped for --dry-run / plan)
    if check_remote {
        let remote_tools = remote_tools_needed(plan);
        let mut seen = BTreeSet::new();
        let pairs = plan
            .iter()
            .map(|sp| (sp.target.clone(), sp.host.clone()))
            .chain(also_hosts.iter().cloned());
        for (target_name, host) in pairs {
            // One check per (target, host) pair.
            if !seen.insert((target_name.clone(), host.clone())) {
                continue;
            }
            if let Some(target) = config.targets.get(&target_name) {
                match ssh_reachable(target, &host) {
                    // Only claim a check passed when it actually did.
                    Ok(()) => checked.push(if target.is_local() {
                        "target is local (no ssh needed)".to_string()
                    } else {
                        format!("{} reachable", target.describe(&host))
                    }),
                    Err(problem) => {
                        problems.push(problem);
                        continue;
                    }
                }
                // 4. the target's own tooling — only once we know we can ask.
                if target.uses_sudo() {
                    if let Some(problem) = sudo_problem(target, &host) {
                        problems.push(problem);
                    }
                }
                let Some(tools) = remote_tools.get(&(target_name.clone(), host.clone())) else {
                    continue;
                };
                match missing_remote_tools(target, &host, tools) {
                    Ok(missing) => {
                        let present: Vec<&str> = tools
                            .iter()
                            .filter(|tool| !missing.contains(tool))
                            .map(|tool| tool.as_str())
                            .collect();
                        if !present.is_empty() {
                            checked.push(format!(
                                "{} tool(s) present on {}: {}",
                                present.len(),
                                where_on(target, &host),
                                present.join(", ")
                            ));
                        }
                        for tool in missing {
                            problems.push(format!(
                                "required tool not installed on {}: {tool}",
                                where_on(target, &host)
                            ));
                        }
                    }
                    Err(problem) => problems.push(problem),
                }
            }
        }

        // 5. certificate names point at the target — certbot's HTTP-01
        // challenge cannot pass otherwise, and failed authorizations are
        // rate-limited. Read off this machine's resolver, not the target's.
        for ((target_name, host), names) in cert_names(plan) {
            let Some(target) = config.targets.get(&target_name) else {
                continue;
            };
            let mode = target.preflight.as_ref().map(|p| p.dns).unwrap_or_default();
            if target.is_local() || mode == DnsCheck::Skip {
                continue;
            }
            let lines = dns_mismatches(&names, &dial_name(&host), resolve);
            match mode {
                DnsCheck::Fail => problems.extend(lines),
                _ => warnings.extend(lines),
            }
        }
    }

    Report {
        problems,
        checked,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compose_repo(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("deliver-pf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("deploy")).unwrap();
        std::fs::create_dir_all(dir.join("conf/rules")).unwrap();
        std::fs::write(dir.join("deploy/compose.yml"), "services: {}\n").unwrap();
        std::fs::write(dir.join("conf/rules/a.yml"), "groups: []\n").unwrap();
        dir
    }

    fn project(env: Option<(&str, &str)>) -> ComposeProject {
        ComposeProject {
            project: "demo".into(),
            files: vec!["deploy/compose.yml".into()],
            layout: vec![
                ("deploy/compose.yml".into(), "deploy/compose.yml".into()),
                ("conf/rules".into(), "conf/rules".into()),
            ],
            env: env.map(|(p, c)| (p.to_string(), c.to_string())),
        }
    }

    fn exited(code: i32, stderr: &str) -> Output {
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code << 8)
        };
        #[cfg(windows)]
        let status = {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code as u32)
        };
        Output {
            status,
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn compose_is_validated_in_the_layout_the_target_root_will_hold() {
        let repo = compose_repo("layout");
        let scratch = repo.with_extension("scratch");
        let seen = std::cell::RefCell::new(None);
        let run = |dir: &Path, args: &[String]| {
            // Inspect the copy while it exists: it is gone once this returns.
            let env = std::fs::read_to_string(dir.join(".env")).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(dir.join(".env"))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            *seen.borrow_mut() = Some((
                args.to_vec(),
                dir.join("deploy/compose.yml").is_file(),
                dir.join("conf/rules/a.yml").is_file(),
                env,
            ));
            Ok(exited(0, ""))
        };
        let verdict = compose_config(&project(Some((".env", "A='1'\n"))), &repo, &scratch, &run);
        assert!(matches!(verdict, ComposeVerdict::Valid(ref w) if w.is_empty()));
        let (args, compose, include, env) = seen.into_inner().expect("compose ran");
        assert_eq!(
            args.join(" "),
            "compose -f deploy/compose.yml -p demo config --quiet"
        );
        assert!(
            compose,
            "a Compose file retains its repository-relative path"
        );
        assert!(include, "an include keeps its repo-relative path");
        assert_eq!(env, "A='1'\n");
        assert!(
            !scratch.exists(),
            "the scratch copy and its .env are removed"
        );
    }

    #[test]
    fn compose_warnings_and_errors_name_files_relative_to_the_root() {
        let repo = compose_repo("messages");
        let scratch = repo.with_extension("scratch");
        let s = scratch.display().to_string();
        let warn = r#"time="x" level=warning msg="The \"TOKEN\" variable is not set. Defaulting to a blank string."
"#;
        let run = |_: &Path, _: &[String]| Ok(exited(0, warn));
        match compose_config(&project(None), &repo, &scratch, &run) {
            ComposeVerdict::Valid(w) => assert_eq!(
                w,
                vec!["The \"TOKEN\" variable is not set. Defaulting to a blank string."]
            ),
            _ => panic!("a warning is not a refusal"),
        }
        let bad = format!(
            "{warn}validating {s}/compose.yml: services.app additional properties 'imag' not allowed\n"
        );
        let run = |_: &Path, _: &[String]| Ok(exited(1, &bad));
        match compose_config(&project(None), &repo, &scratch, &run) {
            ComposeVerdict::Invalid(why) => assert_eq!(
                why,
                "validating compose.yml: services.app additional properties 'imag' not allowed"
            ),
            _ => panic!("a non-zero exit is a refusal"),
        }
    }

    #[test]
    fn an_env_file_the_deploy_does_not_render_is_unchecked_not_refused() {
        // Kept on the target by hand: missing here proves nothing about there.
        let repo = compose_repo("handkept");
        let scratch = repo.with_extension("scratch");
        let msg = format!(
            "env file {}/.env not found: stat {}/.env: no such file or directory\n",
            scratch.display(),
            scratch.display()
        );
        let run = |_: &Path, _: &[String]| Ok(exited(1, &msg));
        assert!(matches!(
            compose_config(&project(None), &repo, &scratch, &run),
            ComposeVerdict::Unchecked(ref why) if why.starts_with("env file .env not found")
        ));
        // When this deploy renders it, the same message is a real refusal.
        assert!(matches!(
            compose_config(&project(Some((".other", "A=1\n"))), &repo, &scratch, &run),
            ComposeVerdict::Invalid(_)
        ));
    }

    #[test]
    fn real_compose_refuses_a_misspelled_key_and_reads_the_rendered_env() {
        if !have_compose() {
            return; // CI's macOS runners have no Docker; Linux runs this.
        }
        let repo = compose_repo("real");
        std::fs::write(
            repo.join("compose.yml"),
            "services:\n  app:\n    image: demo:latest\n    env_file: .env\n",
        )
        .unwrap();
        let scratch = repo.with_extension("scratch");
        let with_env = ComposeProject {
            project: "demo".into(),
            files: vec!["compose.yml".into()],
            layout: vec![("compose.yml".into(), "compose.yml".into())],
            env: Some((".env".into(), "A='1'\n".into())),
        };
        assert!(matches!(
            compose_config(&with_env, &repo, &scratch, &run_docker),
            ComposeVerdict::Valid(_)
        ));
        std::fs::write(
            repo.join("compose.yml"),
            "services:\n  app:\n    imag: demo:latest\n",
        )
        .unwrap();
        match compose_config(&with_env, &repo, &scratch, &run_docker) {
            ComposeVerdict::Invalid(why) => assert!(why.contains("imag"), "{why}"),
            _ => panic!("a misspelled key must be refused"),
        }
    }

    fn local() -> Target {
        serde_yaml::from_str("{method: local, dir: .}").unwrap()
    }

    fn tools(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn the_probe_names_exactly_the_tools_the_target_lacks() {
        let missing = missing_remote_tools(
            &local(),
            "localhost",
            &tools(&["sh", "deliver-no-such-tool-a", "deliver-no-such-tool-b"]),
        )
        .unwrap();
        assert_eq!(
            missing,
            vec!["deliver-no-such-tool-a", "deliver-no-such-tool-b"]
        );
    }

    #[test]
    fn a_subcommand_is_probed_as_itself_not_as_its_binary() {
        // `sh` exists, but `sh version` does not run a script called
        // "version" successfully — the probe must see through to that.
        let missing =
            missing_remote_tools(&local(), "localhost", &tools(&["sh deliver-no-such"])).unwrap();
        assert_eq!(missing, vec!["sh deliver-no-such"]);
        let script = probe_script(&tools(&["docker compose"]));
        assert!(script.contains("docker compose version"), "{script}");
        assert!(!script.contains("command -v 'docker compose'"), "{script}");
    }

    fn addrs(list: &[&str]) -> Option<BTreeSet<IpAddr>> {
        Some(list.iter().map(|a| a.parse().unwrap()).collect())
    }

    fn lookup(name: &str) -> Option<BTreeSet<IpAddr>> {
        match name {
            "box.example.com" => addrs(&["209.38.61.110"]),
            "example.com" | "www.example.com" => addrs(&["209.38.61.110", "2001:db8::1"]),
            "elsewhere.example.com" => addrs(&["203.0.113.9"]),
            _ => None,
        }
    }

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn names_that_point_at_the_target_say_nothing() {
        let lines = dns_mismatches(
            &names(&["example.com", "www.example.com"]),
            "box.example.com",
            lookup,
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn a_name_pointed_elsewhere_names_both_addresses() {
        let lines = dns_mismatches(
            &names(&["example.com", "elsewhere.example.com"]),
            "box.example.com",
            lookup,
        );
        assert_eq!(
            lines,
            vec!["elsewhere.example.com resolves to 203.0.113.9 — target box.example.com is 209.38.61.110"]
        );
    }

    #[test]
    fn a_name_that_does_not_resolve_yet_says_so() {
        let lines = dns_mismatches(&names(&["new.example.com"]), "box.example.com", lookup);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].starts_with("new.example.com does not resolve"),
            "{lines:?}"
        );
    }

    #[test]
    fn wildcards_and_placeholders_are_not_looked_up() {
        let lines = dns_mismatches(
            &names(&["*.example.com", "__SITE_DOMAIN__"]),
            "unresolvable.example.com",
            lookup,
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn the_probe_looks_where_sudo_would() {
        // nginx is in /usr/sbin on Debian, which a deploy user's PATH omits.
        let script = probe_script(&tools(&["nginx"]));
        assert!(script.starts_with("PATH=\"$PATH:/usr/local/sbin:/usr/sbin:/sbin\""));
        assert!(script.contains("command -v 'nginx'"), "{script}");
    }

    #[cfg(unix)]
    #[test]
    fn the_sudo_probe_names_a_missing_sudo_and_nothing_else() {
        let run = |sudo: &str| {
            let out = Command::new("sh")
                .arg("-c")
                .arg(sudo_probe_script(sudo))
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(run("deliver-no-such-sudo"), "missing");
        // A sudo that refuses `true` for any other reason — sudoers allowing
        // only the deploy's own commands — is not flagged (`env -n` errors).
        assert_eq!(run("env"), "");
    }

    #[cfg(unix)]
    #[test]
    fn docker_daemon_probe_passes_when_command_succeeds() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo 'Server Version: 27.0'; exit 0"]);
        assert!(probe_docker_daemon(cmd, Duration::from_secs(2)).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn docker_daemon_probe_reports_stderr_on_failure() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "echo 'Cannot connect to the Docker daemon at unix:///var/run/docker.sock' >&2; exit 1",
        ]);
        let err = probe_docker_daemon(cmd, Duration::from_secs(2)).unwrap_err();
        assert!(err.contains("docker daemon is not reachable"), "{err}");
        assert!(err.contains("Cannot connect to the Docker daemon"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn docker_daemon_probe_reports_exit_status_when_stderr_is_empty() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 1"]);
        let err = probe_docker_daemon(cmd, Duration::from_secs(2)).unwrap_err();
        assert!(err.contains("docker daemon is not reachable"), "{err}");
        assert!(err.contains("`docker info` exited"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn docker_daemon_probe_times_out_when_daemon_hangs() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 5"]);
        let start = Instant::now();
        let err = probe_docker_daemon(cmd, Duration::from_millis(150)).unwrap_err();
        let elapsed = start.elapsed();
        assert!(
            err.contains("did not respond to `docker info` within"),
            "{err}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "probe should time out promptly, took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn docker_daemon_probe_does_not_block_when_helper_keeps_stderr_open_on_success() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 2 >&2 & exit 0"]);
        let start = Instant::now();
        let result = probe_docker_daemon(cmd, Duration::from_millis(150));
        let elapsed = start.elapsed();
        assert!(result.is_ok(), "expected Ok(()), got {result:?}");
        assert!(
            elapsed < Duration::from_secs(1),
            "stderr drain exceeded budget: {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn docker_daemon_probe_bounds_stderr_drain_when_helper_keeps_stderr_open_on_failure() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "echo 'Cannot connect to the Docker daemon' >&2; sleep 2 >&2 & exit 1",
        ]);
        let start = Instant::now();
        let err = probe_docker_daemon(cmd, Duration::from_millis(150)).unwrap_err();
        let elapsed = start.elapsed();
        assert!(err.contains("docker daemon is not reachable"), "{err}");
        assert!(err.contains("Cannot connect to the Docker daemon"), "{err}");
        assert!(
            elapsed < Duration::from_secs(1),
            "stderr drain exceeded budget: {elapsed:?}"
        );
    }

    #[test]
    fn docker_daemon_probe_reports_spawn_error() {
        let cmd = Command::new("deliver-no-such-docker-binary");
        let err = probe_docker_daemon(cmd, Duration::from_secs(1)).unwrap_err();
        assert!(err.contains("cannot run `docker info`"), "{err}");
    }

    #[test]
    fn tools_needed_detects_docker_only_for_local_docker_steps() {
        use crate::deployers::PlannedStep;

        let docker_plan = vec![ServicePlan {
            service: "app".into(),
            target: "prod".into(),
            host: "box.example.com".into(),
            after_tag: false,
            steps: vec![PlannedStep::command("build", "docker build -t app:1 .")],
            soak: None,
        }];
        assert!(tools_needed(&docker_plan).contains("docker"));

        let ssh_only_plan = vec![ServicePlan {
            service: "web".into(),
            target: "prod".into(),
            host: "box.example.com".into(),
            after_tag: false,
            steps: vec![PlannedStep::ssh("reload", "nginx -s reload")],
            soak: None,
        }];
        assert!(!tools_needed(&ssh_only_plan).contains("docker"));
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    #[cfg(unix)]
    fn run_probe_returns_output_and_status() {
        match run_probe(sh("echo out; echo err >&2; exit 3"), Duration::from_secs(5)) {
            Probe::Exited { success, output } => {
                assert!(!success);
                assert!(output.contains("out") && output.contains("err"), "{output}");
            }
            _ => panic!("expected exit"),
        }
    }

    #[test]
    #[cfg(unix)]
    fn run_probe_times_out_a_hung_command() {
        let started = Instant::now();
        let probe = run_probe(sh("sleep 30"), Duration::from_millis(200));
        assert!(matches!(probe, Probe::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    #[cfg(unix)]
    fn run_probe_is_not_held_by_a_helper_that_keeps_the_pipe_open() {
        let started = Instant::now();
        let probe = run_probe(sh("sleep 5 & echo done"), Duration::from_secs(10));
        assert!(matches!(probe, Probe::Exited { success: true, .. }));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    #[cfg(unix)]
    fn run_probe_caps_what_it_keeps() {
        match run_probe(
            sh("head -c 300000 /dev/zero | tr '\\0' x"),
            Duration::from_secs(10),
        ) {
            Probe::Exited { output, .. } => assert!(output.len() <= PROBE_MAX_OUTPUT_BYTES),
            _ => panic!("expected exit"),
        }
    }

    #[test]
    fn run_probe_reports_spawn_errors() {
        let probe = run_probe(
            Command::new("deliver-no-such-binary"),
            Duration::from_secs(1),
        );
        assert!(matches!(probe, Probe::Spawn(_)));
    }

    #[test]
    fn probe_detail_joins_trims_and_scrubs_a_few_lines() {
        let out = "\n  Error: bad  \n\n  on main.tf\nthird\n";
        assert_eq!(probe_detail(out, 2), "Error: bad / on main.tf");
    }

    #[test]
    fn secret_refs_finds_every_reference() {
        assert_eq!(
            secret_refs("a-{secret:ONE}-{version}-{secret:TWO}"),
            vec!["ONE".to_string(), "TWO".to_string()]
        );
        assert!(secret_refs("plain {secret:open").is_empty());
    }
}
