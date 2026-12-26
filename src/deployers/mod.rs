//! Deployers are **compilers**: a service's config becomes an ordered list of
//! `PlannedStep`s. Nothing executes here — the executor runs the steps.

pub mod commands;
pub mod docker_compose;
pub mod files;
pub mod hugo;
pub mod macos_app;
pub mod nginx_vhost;
pub mod terraform;

use crate::config::{Config, Service, Target};
use anyhow::{bail, Result};
use serde::Serialize;
use serde_yaml::Value;

/// A local input file a deployer needs to read at compile time (e.g. an nginx
/// vhost conf or a Compose `include:` path) that is absent or unreadable.
///
/// Carried as a typed error so `deliver validate` can report it as a finding
/// (pointing at `deliver preflight`) rather than a config failure, while `plan`
/// and `deploy` still refuse to run without it.
#[derive(Debug)]
pub struct MissingInput {
    message: String,
    source: Option<std::io::Error>,
}

impl MissingInput {
    pub fn io(message: impl Into<String>, source: std::io::Error) -> Self {
        Self {
            message: message.into(),
            source: Some(source),
        }
    }

    pub fn missing(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }
}

impl std::fmt::Display for MissingInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MissingInput {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}

/// A deployer that requires a different host OS (e.g. `macos_app` on Linux or
/// Windows).
///
/// Carried as a typed error so `deliver validate` can report it as a finding
/// when linting a config on another OS, while `plan` and `deploy` still refuse
/// to run on an unsupported host.
#[derive(Debug)]
pub struct UnsupportedHost {
    message: String,
}

impl UnsupportedHost {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for UnsupportedHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UnsupportedHost {}

/// One concrete step. `Command` runs locally; `Ssh` runs on the target;
/// `Http` is a request (used by verify).
#[derive(Debug, Clone, Serialize)]
pub enum StepKind {
    Command {
        command: String,
        cwd: Option<String>,
        #[serde(skip_serializing)]
        env: Vec<(String, String)>,
    },
    Ssh {
        command: String,
    },
    Http {
        url: String,
        expect_status: u16,
        retries: u32,
        interval: u64,
        follow_redirects: bool,
    },
    /// Write a local file with an explicit mode. Used for rendered `.env`
    /// files: putting secret values in a shell command would leak them into
    /// plan output, `ps`, and shell history.
    WriteFile {
        path: String,
        mode: u32,
        #[serde(skip_serializing)]
        content: String,
    },
    /// Ship locally built Docker image(s) by sending only layers the target
    /// daemon does not already have, over an ephemeral loopback registry
    /// tunneled through `ssh -R`.
    ShipImage {
        tags: Vec<String>,
        sudo: bool,
    },
    /// Ship a pre-compressed tarball (such as a Docker image archive) to the
    /// target using a resumable transfer (`rsync --partial --inplace -p`, no
    /// extra compression) into `<dest>.part`, retrying transient drops with
    /// backoff and atomically renaming to `<dest>` once complete.
    ShipTarball {
        src: String,
        dest: String,
    },
    /// Inspect a saved Terraform plan in-process (`show -json`) and refuse
    /// destroy/replace actions when `allow_destroy` is false. Parsing stays
    /// inside the CLI so macOS, Linux, and Windows do not need `jq`.
    TerraformGuard {
        binary: String,
        plan_file: String,
        cwd: String,
        #[serde(skip_serializing)]
        env: Vec<(String, String)>,
    },
    /// Capture `terraform output -json` after apply and write it atomically.
    /// Output values stay out of logs.
    TerraformOutputs {
        binary: String,
        outputs_file: String,
        cwd: String,
        #[serde(skip_serializing)]
        env: Vec<(String, String)>,
    },
}

/// A long-lived config file on the target that a step overwrites, carried
/// alongside the step so `deliver` can diff it against what is running there
/// before the swap (see [`crate::configdiff`]).
///
/// Attached at compile time, by the deployer that already computed the content,
/// so there is no second code path deriving the same bytes a second way.
#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// Absolute path of the file as it exists on the target.
    pub remote_path: String,
    /// Exactly what this deploy will put there.
    pub content: String,
}

/// A Compose project as it will sit in the target's root: what `docker compose`
/// there is handed, and which repo file lands where. Attached by the deployer
/// that ships it, so preflight validates the same layout instead of guessing.
#[derive(Debug, Clone)]
pub struct ComposeProject {
    pub project: String,
    /// The `-f` arguments, exactly as the deployer passes them on the target.
    pub files: Vec<String>,
    /// (repo-relative source, path under the root it is shipped to).
    pub layout: Vec<(String, String)>,
    /// The rendered env file: (path under the root, contents). Secret.
    pub env: Option<(String, String)>,
}

/// Where a service keeps its deploy state on the target, carried alongside the
/// step that writes it so `deliver status` / `deliver history` can read back
/// what is live (see [`crate::readback`]).
///
/// Declared at compile time by the deployer that already computed these paths,
/// for the same reason [`LiveConfig`] is: the read-back must look exactly where
/// the deploy wrote, and a second derivation of the same paths is a second
/// thing to drift.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseState {
    /// The append-only TSV of past deploys (`.deliver/history.tsv`).
    pub history_path: String,
    /// The app (`config.app`) that owns this deploy state, used to filter
    /// shared `.deliver/history.tsv` files.
    pub app: String,
    /// The symlink pointing at the live release, for deployers that use the
    /// atomic release layout. `None` for a deployer that has no such layout
    /// (Compose replaces containers in place).
    pub live_path: Option<String>,
    /// The directory holding retained releases, when there is one.
    pub releases_dir: Option<String>,
    /// The file the activate step writes the outgoing release path to, so a
    /// one-step `deliver rollback` can find it. `Some` wherever
    /// `releases_dir` is, because a targeted rollback has to keep it honest:
    /// after swapping the live symlink somewhere else, the marker must name
    /// what *was* live, not what was live two rollbacks ago.
    pub previous_marker: Option<String>,
    /// Where pre-deploy backups land, for a deployer that takes them, so
    /// `deliver status` can say what there is to restore from.
    pub backups_dir: Option<String>,
}

/// Installed nginx paths and certificate names, declared by the install step.
#[derive(Debug, Clone, PartialEq)]
pub struct IngressState {
    pub conf_path: String,
    pub enabled_path: String,
    pub cert_names: Vec<String>,
}

/// Where a service's runtime logs can be read on the target, carried alongside
/// a step so `deliver logs` can tail them (see [`crate::logs`]).
///
/// Declared by the deployer that already knows the answer, for the same reason
/// [`ReleaseState`] is: the Compose invocation that tails the logs must be the
/// one that started the containers, down to the `-f` files and the `-p`
/// project, and a second derivation of it is a second thing to drift.
///
/// Deployers that genuinely cannot know are silent rather than guessing — a
/// `files` release is served by somebody else's web server, and where *that*
/// writes its logs is a fact about the host, not about the deploy. Those
/// services say so themselves, with a `logs:` block on the service.
#[derive(Debug, Clone, PartialEq)]
pub enum LogSource {
    /// A Compose project: its own `docker compose … logs`, run from `dir`,
    /// together with the image repositories owned by this deployer.
    Compose {
        compose: String,
        dir: String,
        images: Vec<String>,
    },
    /// A systemd unit, read with `journalctl -u`.
    Unit { name: String },
    /// Log files on the target, read with `tail`.
    Files { paths: Vec<String> },
    /// An exact command from the config's `logs.command`.
    Command { command: String },
}

impl LogSource {
    /// The shell command that reads this log on the target.
    ///
    /// `tail` is the number of existing lines to show first and `follow` keeps
    /// the stream open. `sudo` is the target's own prefix: the deploy writes
    /// these logs under sudo, so reading them usually needs the same.
    pub fn command(&self, sudo: &str, follow: bool, tail: usize) -> String {
        match self {
            LogSource::Compose { compose, dir, .. } => {
                let follow = if follow { " --follow" } else { "" };
                format!(
                    "cd {} && {sudo}{compose} logs --no-color --tail {tail}{follow}",
                    crate::remote::shell_quote(dir)
                )
            }
            LogSource::Unit { name } => {
                let follow = if follow { " -f" } else { "" };
                format!(
                    "{sudo}journalctl --no-pager -u {} -n {tail}{follow}",
                    crate::remote::shell_quote(name)
                )
            }
            LogSource::Files { paths } => {
                // `-F` rather than `-f`: a log file that rotates mid-tail is the
                // normal case, and `-f` would sit on the renamed inode forever.
                let follow = if follow { " -F" } else { "" };
                let quoted: Vec<String> = paths
                    .iter()
                    .map(|p| crate::remote::shell_quote(p))
                    .collect();
                format!("{sudo}tail -n {tail}{follow} -- {}", quoted.join(" "))
            }
            // Verbatim, with the two things the command cannot know filled in.
            // No sudo: an operator who wrote the command wrote the whole of it.
            LogSource::Command { command } => command
                .replace("{follow}", if follow { "-f" } else { "" })
                .replace("{tail}", &tail.to_string())
                .trim()
                .to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedStep {
    pub label: String,
    pub kind: StepKind,
    /// How to undo this step, if it can be undone. Set on mutating steps (e.g.
    /// activating a release); the executor unwinds these in reverse when a later
    /// step fails, so a failed deploy doesn't leave a half-changed target.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback: Option<String>,
    /// Concise remote command printed to the operator if `rollback` fails even
    /// after retries. Falls back to `rollback` when absent.
    #[serde(skip_serializing)]
    pub rollback_hint: Option<String>,
    /// Remote cleanup command run during automatic rollback if this step fails
    /// (for example a partial tarball left behind by an interrupted upload) or
    /// if a later step fails before post-deploy cleanup runs. Not run by manual
    /// `deliver rollback`.
    #[serde(skip_serializing)]
    pub unwind_cleanup: Option<String>,
    /// True when the step handles secret values, so plan/dry-run print a
    /// placeholder instead of its contents.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// True when the step performs a heavy network upload (such as shipping a
    /// container image) and should serialize against other `deliver` processes
    /// sharing the same machine's uplink.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upload_lock: bool,
    /// Cleanup steps run after the service's real steps, are never rolled back,
    /// and never fail a deploy. On failure they're skipped so the intermediate
    /// artifacts survive for debugging.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleanup: bool,
    /// The live file this step replaces, when it replaces one. Never
    /// serialized: a rendered vhost carries resolved secrets, exactly like
    /// `WriteFile::content`.
    #[serde(skip_serializing)]
    pub live_config: Option<LiveConfig>,
    /// Where this step records what was deployed, when it records anything.
    /// Not serialized: it is compile-time metadata for a local read-back, not
    /// part of the step the executor runs.
    #[serde(skip_serializing)]
    pub release_state: Option<ReleaseState>,
    #[serde(skip_serializing)]
    pub ingress_state: Option<IngressState>,
    /// How this step's service can be tailed on the target, when the deployer
    /// knows. Not serialized, for the same reason `release_state` is not: it is
    /// compile-time metadata for a local read, not part of the step.
    #[serde(skip_serializing)]
    pub log_source: Option<LogSource>,
    /// Whether the file source includes assumed nginx http-level defaults.
    #[serde(skip_serializing)]
    pub nginx_log_default: bool,
    /// Binaries this step invokes on the target, so preflight can check they
    /// exist there before anything is built or shipped. Declared by the
    /// deployer that wrote the command rather than parsed out of it: a step
    /// that installs its own tool (certbot) must not be reported as missing
    /// it. A name with a space is a subcommand (`docker compose`), probed with
    /// `<name> version`.
    #[serde(skip_serializing)]
    pub remote_tools: Vec<String>,
    /// Names this step asks a CA to issue a certificate for, so preflight can
    /// check they resolve to the target before an authorization is spent.
    #[serde(skip_serializing)]
    pub cert_domains: Vec<String>,
    /// The Compose project this step brings up, laid out as the target will
    /// hold it, so preflight can have `docker compose config` validate it
    /// locally. Never serialized: it carries the rendered `.env`.
    #[serde(skip_serializing)]
    pub compose_project: Option<ComposeProject>,
}

impl PlannedStep {
    pub fn command(label: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::Command {
                command: command.into(),
                cwd: None,
                env: Vec::new(),
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }
    pub fn command_in(
        label: impl Into<String>,
        command: impl Into<String>,
        cwd: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::Command {
                command: command.into(),
                cwd: Some(cwd.into()),
                env: Vec::new(),
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }
    pub fn ssh(label: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::Ssh {
                command: command.into(),
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Write a file locally with a fixed mode; contents stay out of logs.
    pub fn write_file(
        label: impl Into<String>,
        path: impl Into<String>,
        mode: u32,
        content: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::WriteFile {
                path: path.into(),
                mode,
                content: content.into(),
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: true,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Ship locally built Docker image(s) over an SSH reverse-tunneled
    /// ephemeral loopback registry, transferring only layers missing on the
    /// target.
    pub fn ship_image(label: impl Into<String>, tags: Vec<String>, sudo: bool) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::ShipImage { tags, sudo },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: true,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: vec!["docker".to_string()],
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Ship a pre-compressed tarball to the target via resumable `rsync` to a
    /// `.part` temporary path, retrying drops with backoff and renaming to
    /// `dest` on completion.
    pub fn ship_tarball(
        label: impl Into<String>,
        src: impl Into<String>,
        dest: impl Into<String>,
        is_local: bool,
    ) -> Self {
        let remote_tools = if is_local {
            Vec::new()
        } else {
            vec!["rsync".to_string()]
        };
        Self {
            label: label.into(),
            kind: StepKind::ShipTarball {
                src: src.into(),
                dest: dest.into(),
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: true,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools,
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Inspect a saved Terraform plan and refuse destroy/replace actions.
    pub fn terraform_guard(
        label: impl Into<String>,
        binary: impl Into<String>,
        plan_file: impl Into<String>,
        cwd: impl Into<String>,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::TerraformGuard {
                binary: binary.into(),
                plan_file: plan_file.into(),
                cwd: cwd.into(),
                env,
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Write Terraform outputs JSON after apply, without logging values.
    pub fn terraform_outputs(
        label: impl Into<String>,
        binary: impl Into<String>,
        outputs_file: impl Into<String>,
        cwd: impl Into<String>,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::TerraformOutputs {
                binary: binary.into(),
                outputs_file: outputs_file.into(),
                cwd: cwd.into(),
                env,
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: true,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Serialize this step against other local `deliver` uploads sharing the
    /// same machine's uplink.
    pub fn with_upload_lock(mut self) -> Self {
        self.upload_lock = true;
        self
    }

    /// Mark this as a cleanup step (runs last, non-fatal, skipped on failure).
    pub fn into_cleanup(mut self) -> Self {
        self.cleanup = true;
        self
    }

    /// Attach an undo command (run over ssh) to a mutating step.
    pub fn http(
        label: impl Into<String>,
        url: impl Into<String>,
        expect_status: u16,
        retries: u32,
        interval: u64,
    ) -> Self {
        Self {
            label: label.into(),
            kind: StepKind::Http {
                url: url.into(),
                expect_status,
                retries,
                interval,
                follow_redirects: false,
            },
            rollback: None,
            rollback_hint: None,
            unwind_cleanup: None,
            cleanup: false,
            secret: false,
            upload_lock: false,
            live_config: None,
            release_state: None,
            ingress_state: None,
            log_source: None,
            nginx_log_default: false,
            remote_tools: Vec::new(),
            cert_domains: Vec::new(),
            compose_project: None,
        }
    }

    /// Follow redirects only for a local HTTP check; all other steps ignore this.
    pub fn with_follow_redirects(mut self, follow: bool) -> Self {
        if let StepKind::Http {
            follow_redirects, ..
        } = &mut self.kind
        {
            *follow_redirects = follow;
        }
        self
    }

    /// Attach environment variables to a local `Command` step without
    /// embedding them in the shell command string or serialized plan JSON.
    pub fn with_env(mut self, vars: Vec<(String, String)>) -> Self {
        if let StepKind::Command { env, .. } = &mut self.kind {
            *env = vars;
        }
        self
    }

    pub fn with_rollback(mut self, rollback: impl Into<String>) -> Self {
        self.rollback = Some(rollback.into());
        self
    }

    pub fn with_rollback_hint(mut self, hint: impl Into<String>) -> Self {
        self.rollback_hint = Some(hint.into());
        self
    }

    pub fn with_unwind_cleanup(mut self, cleanup: impl Into<String>) -> Self {
        self.unwind_cleanup = Some(cleanup.into());
        self
    }

    /// Declare the live file this step overwrites, so a deploy can show what it
    /// changes on the target before changing it.
    pub fn with_live_config(
        mut self,
        remote_path: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        self.live_config = Some(LiveConfig {
            remote_path: remote_path.into(),
            content: content.into(),
        });
        self
    }

    /// Declare where this step records the deploy, so `status`, `history` and
    /// `rollback --to` can read it back from the target later.
    pub fn with_release_state(mut self, state: ReleaseState) -> Self {
        self.release_state = Some(state);
        self
    }

    /// Declare how this step's service writes its runtime logs, so
    /// `deliver logs` can tail exactly what this deploy started.
    pub fn with_log_source(mut self, source: LogSource) -> Self {
        self.log_source = Some(source);
        self
    }

    /// Declare the binaries this step runs on the target, so preflight can
    /// fail before the deploy reaches it.
    pub fn needs_remote(mut self, tools: &[&str]) -> Self {
        self.remote_tools
            .extend(tools.iter().map(|tool| tool.to_string()));
        self
    }

    /// Declare the Compose project this step brings up.
    pub fn brings_up(mut self, project: ComposeProject) -> Self {
        self.compose_project = Some(project);
        self
    }

    /// Declare the names this step has a certificate issued for.
    pub fn issues_cert_for(mut self, domains: &[String]) -> Self {
        self.cert_domains.extend(domains.iter().cloned());
        self
    }

    pub fn type_name(&self) -> &'static str {
        match self.kind {
            StepKind::Command { .. } => "command",
            StepKind::Ssh { .. } => "ssh",
            StepKind::Http { .. } => "http",
            StepKind::WriteFile { .. } => "write",
            StepKind::ShipImage { .. } => "ssh-layers",
            StepKind::ShipTarball { .. } => "rsync",
            StepKind::TerraformGuard { .. } => "terraform-guard",
            StepKind::TerraformOutputs { .. } => "terraform-outputs",
        }
    }

    pub fn detail(&self) -> String {
        match &self.kind {
            StepKind::Command { command, .. } | StepKind::Ssh { command } => command.clone(),
            StepKind::Http { url, .. } => url.clone(),
            // Never echo the contents — that's the point of this step kind.
            StepKind::WriteFile { path, mode, .. } => {
                format!("{path} (mode {mode:o}, contents hidden)")
            }
            StepKind::ShipImage { tags, .. } => {
                format!("ssh-layers pull ({})", tags.join(", "))
            }
            StepKind::ShipTarball { src, dest } => {
                format!(
                    "rsync --partial --inplace -p {src} → {} → {dest}",
                    crate::tarball_ship::part_path(dest)
                )
            }
            StepKind::TerraformGuard {
                binary, plan_file, ..
            } => {
                format!("{binary} show -json {plan_file}")
            }
            StepKind::TerraformOutputs {
                binary,
                outputs_file,
                ..
            } => {
                format!("{binary} output -json → {outputs_file} (mode 600, contents hidden)")
            }
        }
    }
}

/// Everything a deployer needs to compile, without touching the network.
pub struct PlanContext {
    pub app: String,
    pub service: String,
    pub target: Target,
    /// The specific host this plan is for — a target may have several.
    pub host: String,
    pub sudo: bool,
    /// Repo root, so deployers can read files they need at compile time
    /// (e.g. nginx_vhost parsing the vhost for domains + cert paths).
    pub repo_root: std::path::PathBuf,
    /// This deploy's identity (deploy id + the app's release number).
    pub version: crate::version::DeployVersion,
    /// Per-run scratch directory (see `work_dir`).
    pub work_dir: String,
    /// Resolves secret values from the configured provider chain.
    pub secrets: std::rc::Rc<crate::secrets::Resolver>,
}

impl PlanContext {
    pub fn sudo_prefix(&self) -> &'static str {
        if self.sudo {
            "sudo "
        } else {
            ""
        }
    }

    /// Copy files to the target over scp, honoring the target's login method
    /// (a plain `cp` when `method: local`).
    ///
    /// scp rather than rsync, deliberately. Everything shipped here is freshly
    /// built — an image tarball, a release archive, a rendered `.env` — so
    /// there is no delta for rsync to exploit, and requiring rsync on the far
    /// end buys nothing over the ssh that is already a hard dependency.
    ///
    /// `-p` preserves mode, which is what keeps a `0600` `.env` at `0600` in
    /// flight rather than relying on a follow-up chmod.
    pub fn copy(&self, src: &str, dest_dir: &str) -> String {
        self.copy_many(&[src.to_string()], dest_dir, false)
    }

    /// Copy a directory and its contents, creating `{dest_dir}/{basename}`.
    pub fn copy_dir(&self, src: &str, dest_dir: &str) -> String {
        self.copy_many(&[src.to_string()], dest_dir, true)
    }

    pub fn copy_many(&self, srcs: &[String], dest_dir: &str, recursive: bool) -> String {
        let sources = srcs.join(" ");
        if self.target.is_local() {
            let flags = if recursive { "-Rp" } else { "-p" };
            return format!("cp {flags} {sources} {dest_dir}/");
        }
        let recurse = if recursive { "-r " } else { "" };
        // Skip SSH zlib compression (`-C`) when every file is already
        // compressed: recompressing a `.tar.gz` or `.dmg` burns CPU on both
        // ends for zero wire savings.
        let compress = if !recursive
            && !srcs.is_empty()
            && srcs.iter().all(|src| is_already_compressed(src))
        {
            ""
        } else {
            "-C "
        };
        format!(
            "scp {compress}-p {recurse}{} {sources} {}{dest_dir}/",
            self.target.scp_args().join(" "),
            self.target.dest_prefix(&self.host)
        )
    }

    /// Scratch space for build intermediates (tarballs, staging dirs).
    ///
    /// Lives under the system temp dir, not the repo: a tarball is a build
    /// artifact, not project state, so it has no business in a working tree
    /// (or a .gitignore). Each run gets its own directory, so concurrent runs
    /// can't collide and nothing stale is ever picked up.
    pub fn work_dir(&self) -> String {
        self.work_dir.clone()
    }

    pub fn resolver(&self) -> &crate::secrets::Resolver {
        &self.secrets
    }

    /// Human label for where a copy is going.
    pub fn dest_label(&self) -> String {
        if self.target.is_local() {
            "local".to_string()
        } else {
            self.host.clone()
        }
    }
}

/// True when `path` (possibly single-quoted for `sh`) names a file whose format
/// is already compressed, so passing `-C` to `scp` would only waste CPU on both
/// ends trying to zlib-compress incompressible bytes.
pub(crate) fn is_already_compressed(path: &str) -> bool {
    let trimmed = path.trim();
    let unquoted = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(trimmed);
    let lower = unquoted.to_ascii_lowercase();
    [
        ".gz", ".tgz", ".zst", ".zstd", ".xz", ".txz", ".bz2", ".tbz2", ".zip", ".dmg", ".7z",
        ".lz4", ".br", ".png", ".jpg", ".jpeg", ".webp", ".mp4", ".woff2",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

/// Read a string field from a service's `config:` block.
pub fn cfg_str(cfg: &Value, key: &str) -> Option<String> {
    cfg.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

pub fn cfg_bool(cfg: &Value, key: &str, default: bool) -> bool {
    cfg.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub fn compile_service(
    config: &Config,
    service: &Service,
    ctx: &PlanContext,
) -> Result<Vec<PlannedStep>> {
    let mut steps = Vec::new();
    for raw in &service.pre {
        steps.push(compile_raw_step(raw, ctx)?);
    }
    steps.extend(match service.deployer.as_str() {
        "commands" => commands::compile(&service.config, ctx)?,
        "docker-compose" | "docker_compose" | "compose" => {
            docker_compose::compile(&service.config, ctx)?
        }
        "files" => files::compile(&service.config, ctx)?,
        "hugo" => hugo::compile(&service.config, ctx)?,
        // Hyphens are canonical; the underscore spellings stay accepted so
        // existing configs keep working.
        "macos-app" | "macos_app" => macos_app::compile(&service.config, ctx)?,
        "nginx-vhost" | "nginx_vhost" => nginx_vhost::compile(&service.config, ctx)?,
        "terraform" => terraform::compile(&service.config, ctx)?,
        other => bail!(
            "unknown deployer '{other}' (have: {})",
            known_deployers().join(", ")
        ),
    });
    for raw in &service.post {
        steps.push(compile_raw_step(raw, ctx)?);
    }
    for check in &service.verify {
        steps.push(crate::verify::compile(check, ctx)?);
    }
    let _ = config;
    Ok(steps)
}

/// `before`/`after` escape hatch: `{command: ...}` or `{ssh: ...}`.
pub fn compile_raw_step(raw: &Value, ctx: &PlanContext) -> Result<PlannedStep> {
    let expand = |value: &str| {
        value
            .replace("{version}", &ctx.version.marketing_version())
            .replace("{release}", &ctx.version.release_display())
            .replace("{deploy}", &ctx.version.id)
            .replace("{sha}", &ctx.version.git.short_sha)
            .replace("{work}", &ctx.work_dir())
    };
    if let Some(cmd) = raw.get("command").and_then(|v| v.as_str()) {
        let cmd = expand(cmd);
        return Ok(PlannedStep::command(format!("$ {cmd}"), cmd));
    }
    if let Some(cmd) = raw.get("ssh").and_then(|v| v.as_str()) {
        let cmd = expand(cmd);
        return Ok(PlannedStep::ssh(format!("ssh: {cmd}"), cmd));
    }
    bail!("unrecognized raw step (expected 'command' or 'ssh'): {raw:?}")
}

pub fn known_deployers() -> &'static [&'static str] {
    &[
        "commands",
        "docker-compose",
        "files",
        "hugo",
        "macos-app",
        "nginx-vhost",
        "terraform",
    ]
}

#[cfg(test)]
pub(crate) mod http_test_support {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub struct Context {
        pub ctx: PlanContext,
    }

    impl Context {
        pub fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "deliver-http-config-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir(&root).unwrap();
            let ctx = PlanContext {
                app: "fixture".into(),
                service: "fixture-service".into(),
                target: serde_yaml::from_str("{method: local, dir: /fixture}").unwrap(),
                host: "127.0.0.1".into(),
                sudo: false,
                secrets: std::rc::Rc::new(crate::secrets::Resolver::new(Vec::new(), &root)),
                repo_root: root,
                work_dir: "fixture-work".into(),
                version: crate::version::DeployVersion {
                    id: "fixture-release".into(),
                    release: Some("1.0.0".into()),
                    release_source: "argument",
                    git: crate::version::GitInfo {
                        sha: "0000000000000000000000000000000000000000".into(),
                        short_sha: "0000000".into(),
                        tag: None,
                        branch: None,
                        commit_count: 1,
                        dirty: false,
                    },
                },
            };
            Self { ctx }
        }
    }
    impl Drop for Context {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.ctx.repo_root);
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn http_verification_macos_producers_keep_no_follow() {
        let fixture = Context::new();
        let cfg = serde_yaml::from_str(
            r#"
strategy: command
command: echo fixture
app: Fixture.app
dmg: Fixture.dmg
appcast:
  url: https://example.com/appcast.xml
  download_url_prefix: https://example.com/download/
  notes: notes/{version}.html
  notes_url: https://example.com/notes/1.0.0.html
  ed_key_env: FIXTURE_SIGNING_KEY
publish:
  aliases: [latest.dmg]
  extra: [helper.dmg]
"#,
        )
        .unwrap();
        let steps = macos_app::compile(&cfg, &fixture.ctx).unwrap();
        let http: Vec<_> = steps
            .iter()
            .filter_map(|step| match &step.kind {
                StepKind::Http {
                    follow_redirects, ..
                } => Some(*follow_redirects),
                _ => None,
            })
            .collect();
        assert!(http.len() >= 6 && http.iter().all(|follow| !follow));
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn scp_omits_compression_for_already_compressed_archives() {
        let mut fixture = http_test_support::Context::new();
        fixture.ctx.target =
            serde_yaml::from_str("{host: box.example.test, user: deploy, dir: /srv/app}").unwrap();
        fixture.ctx.host = "box.example.test".into();

        let tar_gz = fixture.ctx.copy("/tmp/app-image.tar.gz", "/srv/app");
        assert!(tar_gz.starts_with("scp -p "), "{tar_gz}");
        assert!(!tar_gz.contains(" -C "), "{tar_gz}");

        let quoted_dmg = fixture.ctx.copy("'/tmp/App 1.0.dmg'", "/srv/app");
        assert!(quoted_dmg.starts_with("scp -p "), "{quoted_dmg}");
        assert!(!quoted_dmg.contains(" -C "), "{quoted_dmg}");

        let compose = fixture.ctx.copy("docker-compose.yml", "/srv/app");
        assert!(compose.starts_with("scp -C -p "), "{compose}");

        let mixed = fixture.ctx.copy_many(
            &["app-image.tar.gz".into(), "docker-compose.yml".into()],
            "/srv/app",
            false,
        );
        assert!(mixed.starts_with("scp -C -p "), "{mixed}");

        let dir = fixture.ctx.copy_dir("bundle.gz", "/srv/app");
        assert!(dir.starts_with("scp -C -p -r "), "{dir}");
    }
}
