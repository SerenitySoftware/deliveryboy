//! `.deliver.yml` — schema, loading, and validation.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const SUPPORTED_VERSION: u32 = 1;

/// The canonical per-repo config file, and what `deliver init` writes.
pub const CONFIG_FILENAME: &str = ".deliver.yml";

/// JSON Schema for `.deliver.yml`, for editors: completion, inline docs and
/// validation while the file is being written, before `deliver validate` can
/// run. Strict exactly where [`load`] is (the `deny_unknown_fields` structs),
/// descriptive where a deployer reads its `config:` block by hand.
pub const SCHEMA: &str = include_str!("config.schema.json");

/// Where [`SCHEMA`] is published — its `$id`, and what `deliver init` points
/// the editor at. Versioned with `version:`, so a v2 config gets its own URL.
pub const SCHEMA_URL: &str = "https://deliveryboy.app/schema/v1.json";

/// The first line of a scaffolded config: the yaml-language-server modeline
/// that VS Code, Zed, Helix and Neovim's yamlls read.
pub fn schema_modeline() -> String {
    format!("# yaml-language-server: $schema={SCHEMA_URL}")
}

/// Config locations searched (in order) at each directory level, when `--config`
/// isn't given. Both a single file and a `.deliveryboy/` directory are supported.
pub const CANDIDATES: &[&str] = &[
    ".deliver.yml",
    ".deliver.yaml",
    ".deliveryboy/config.yml",
    ".deliveryboy/config.yaml",
    ".deliveryboy.yml",
];

/// Find a config by walking up from `start` (so it works from a subdirectory,
/// like `git`). Stops at a repo root (`.git`) or the filesystem root.
pub fn discover(start: &Path) -> Result<PathBuf> {
    let start = start.canonicalize().unwrap_or_else(|_| start.to_path_buf());
    let mut dir = start.as_path();
    loop {
        for candidate in CANDIDATES {
            let path = dir.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
        // Don't climb past a repo boundary.
        if dir.join(".git").exists() {
            break;
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break,
        }
    }
    bail!(
        "no config file found in {} or any parent (looked for: {}).\n\
         Run `deliver init` to create one, or pass --config <path>.",
        start.display(),
        CANDIDATES.join(", ")
    )
}

/// Resolve the config path: an explicit `--config` wins, else discovery.
pub fn resolve(explicit: Option<&Path>) -> Result<PathBuf> {
    match explicit {
        Some(path) => {
            if !path.is_file() {
                bail!("no config file at {}", path.display());
            }
            Ok(path.to_path_buf())
        }
        None => discover(&std::env::current_dir()?),
    }
}

/// A target directory shared with another app's config in the same repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedTargetDir {
    pub other_app: String,
    pub other_config: PathBuf,
    pub host: String,
    pub dir: String,
}

/// Find sibling configs in `repo_root` whose `app` differs from `config.app`
/// and that deploy to the same `(host, dir)`.
///
/// Scans the standard config filenames plus any `*.yml` / `*.yaml` files under
/// `.deliveryboy/`. Unreadable or non-Delivery-Boy YAML files are skipped
/// quietly so unrelated files under `.deliveryboy/` never break validation.
pub fn shared_target_dirs(
    config: &Config,
    config_path: &Path,
    repo_root: &Path,
) -> Vec<SharedTargetDir> {
    let target_dirs = |cfg: &Config| -> std::collections::BTreeSet<(String, String)> {
        let mut anchored = cfg.clone();
        anchored.anchor_local_paths(repo_root);
        let mut out = std::collections::BTreeSet::new();
        for target in anchored.targets.values() {
            let dir = target.dir.trim_end_matches(['/', '\\']).to_string();
            if dir.is_empty() {
                continue;
            }
            if target.is_local() {
                out.insert(("local".to_string(), dir));
            } else {
                for host in target.hosts() {
                    if !host.is_empty() {
                        out.insert((host.clone(), dir.clone()));
                    }
                }
            }
        }
        out
    };

    let mine = target_dirs(config);
    if mine.is_empty() {
        return Vec::new();
    }

    let current = config_path
        .canonicalize()
        .unwrap_or_else(|_| config_path.to_path_buf());
    let mut candidates: Vec<PathBuf> = CANDIDATES
        .iter()
        .map(|rel| repo_root.join(rel))
        .filter(|p| p.is_file())
        .collect();
    if let Ok(entries) = std::fs::read_dir(repo_root.join(".deliveryboy")) {
        let mut extra: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            matches!(ext.to_ascii_lowercase().as_str(), "yml" | "yaml")
                        })
            })
            .collect();
        extra.sort();
        candidates.extend(extra);
    }

    let mut seen = std::collections::BTreeSet::new();
    seen.insert(current);
    let mut shared = Vec::new();
    for sibling in candidates {
        let canon = sibling.canonicalize().unwrap_or_else(|_| sibling.clone());
        if !seen.insert(canon) {
            continue;
        }
        let Ok(other) = load(&sibling) else {
            continue;
        };
        if other.app == config.app {
            continue;
        }
        for (host, dir) in target_dirs(&other) {
            if mine.contains(&(host.clone(), dir.clone())) {
                shared.push(SharedTargetDir {
                    other_app: other.app.clone(),
                    other_config: sibling.clone(),
                    host,
                    dir,
                });
            }
        }
    }
    shared
}

/// How to log in to a target: the ssh-specific knobs, kept together rather than
/// scattered across the target (user and port are ssh concerns, not target ones).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SshAuth {
    #[serde(default = "default_user")]
    pub user: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Identity file, e.g. ~/.ssh/deploy.pem (`-i`).
    #[serde(default)]
    pub key: Option<String>,
    /// Let the agent supply keys too. Default true.
    #[serde(default = "default_true")]
    pub agent: bool,
    /// `StrictHostKeyChecking` value (yes | no | accept-new).
    #[serde(default)]
    pub strict_host_key_checking: Option<String>,
    /// Per-run known_hosts file (`UserKnownHostsFile`). Enforces strict
    /// host-key pinning (`StrictHostKeyChecking=yes`, `GlobalKnownHostsFile=/dev/null`).
    #[serde(default)]
    pub known_hosts: Option<String>,
    /// ProxyJump host (`-J`), for a bastion.
    #[serde(default)]
    pub jump: Option<String>,
    /// Escape hatch: extra raw ssh arguments.
    #[serde(default)]
    pub options: Vec<String>,
}

impl Default for SshAuth {
    fn default() -> Self {
        Self {
            user: default_user(),
            port: default_port(),
            key: None,
            agent: true,
            strict_host_key_checking: None,
            known_hosts: None,
            jump: None,
            options: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// A single host — shorthand for `hosts: [x]`.
    #[serde(default)]
    pub host: Option<String>,
    /// Several hosts. Every service is planned and run once per host.
    #[serde(default)]
    pub hosts: Vec<String>,
    pub dir: String,
    /// `ssh` (default) or `local` (this machine — no remote hop).
    #[serde(default = "default_method")]
    pub method: String,
    #[serde(default)]
    pub ssh: SshAuth,
    /// Run privileged steps with sudo. Defaults to true for remote targets
    /// (server paths need it) and false for `method: local`, where the deploy
    /// directory is usually yours and a sudo prompt would just block.
    #[serde(default)]
    pub sudo: Option<bool>,
    /// Advisory deploy-lock knobs. Locking itself is not optional — see
    /// [`crate::lock`] — but how long an abandoned lock blocks the next run is.
    #[serde(default)]
    pub lock: Option<LockConfig>,
    /// Per-target preflight knobs.
    #[serde(default)]
    pub preflight: Option<PreflightConfig>,
    /// Deprecated: `user`/`port` now live under `ssh:`. Still accepted so older
    /// configs keep working; the values are folded into `ssh` on load.
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

/// What preflight does about a target it can only partly check from here.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreflightConfig {
    /// Whether every name a certificate is issued for resolves to the target.
    #[serde(default)]
    pub dns: DnsCheck,
}

/// A name behind a CDN or proxy legitimately resolves elsewhere, so a
/// mismatch only warns unless the target says it should stop the run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DnsCheck {
    Fail,
    #[default]
    Warn,
    Skip,
}

/// How long a deploy lock may sit before a later run is allowed to take it
/// over. The window exists because a Ctrl-C kills `deliver` outright, and a
/// lock nobody can release is worse than one that is briefly too generous.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockConfig {
    /// Seconds. `0` never takes a lock over, so a crashed run has to be cleared
    /// by hand or with `--force`.
    #[serde(default)]
    pub stale_after: Option<u64>,
}

/// An hour is longer than any release this tool has been observed to run and
/// far shorter than a working day, so an abandoned lock clears itself before
/// the next person needs the box.
pub const DEFAULT_LOCK_STALE_AFTER: u64 = 3600;

fn default_method() -> String {
    "ssh".to_string()
}

fn default_user() -> String {
    "root".to_string()
}

fn default_port() -> u16 {
    22
}

/// A local path as `sh` must see it. A `method: local` target's steps run
/// through `sh` with its `dir` spliced in, and `sh` reads each backslash in a
/// Windows path (`C:\Users\…`) as an escape: `mkdir -p` and `cp` then
/// succeed against a mangled relative path, and the deploy reports a release
/// that never reached the target. Windows accepts forward slashes everywhere,
/// so the path is written that way once, here, rather than quoted at every
/// step that uses it.
fn sh_path(path: &str, windows: bool) -> String {
    if windows {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

/// `~` in a config path refers to the operator's home, not a literal directory.
fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            return std::path::Path::new(&home)
                .join(rest)
                .to_string_lossy()
                .to_string();
        }
    }
    path.to_string()
}

impl Target {
    /// Fold the deprecated top-level user/port into `ssh`, and validate.
    fn normalize(&mut self, name: &str) -> Result<()> {
        if let Some(user) = self.user.take() {
            if self.ssh.user == default_user() {
                self.ssh.user = user;
            }
        }
        if let Some(port) = self.port.take() {
            if self.ssh.port == default_port() {
                self.ssh.port = port;
            }
        }
        if self.host.is_some() && !self.hosts.is_empty() {
            bail!("target '{name}': set either `host:` or `hosts:`, not both");
        }
        if self.hosts.is_empty() {
            match self.host.clone() {
                Some(h) => self.hosts.push(h),
                None if self.is_local() => self.hosts.push("localhost".to_string()),
                None => bail!("target '{name}': `host:` or `hosts:` is required"),
            }
        }
        if self.method != "ssh" && self.method != "local" {
            bail!(
                "target '{name}': method must be 'ssh' or 'local' (got '{}')",
                self.method
            );
        }
        if let Some(known_hosts) = &self.ssh.known_hosts {
            if known_hosts.trim().is_empty() || known_hosts.chars().any(char::is_control) {
                bail!("target '{name}': ssh.known_hosts must be a non-empty path without control characters");
            }
            if let Some(shkc) = &self.ssh.strict_host_key_checking {
                if shkc != "yes" {
                    bail!(
                        "target '{name}': ssh.known_hosts requires strict_host_key_checking: yes (got '{shkc}')"
                    );
                }
            }
        }
        if self.is_local() {
            self.dir = sh_path(&self.dir, cfg!(windows));
        }
        Ok(())
    }

    pub fn hosts(&self) -> &[String] {
        &self.hosts
    }

    pub fn is_local(&self) -> bool {
        self.method == "local"
    }

    pub fn uses_sudo(&self) -> bool {
        self.sudo.unwrap_or(!self.is_local())
    }

    /// Where the advisory deploy lock lives: *beside* the target directory, not
    /// inside it. When a `files` service serves the release root, `dir` is the
    /// live symlink the deploy is about to swap, and a lock underneath it would
    /// be carried away mid-release. `<root>.releases` is the same convention.
    pub fn lock_dir(&self) -> String {
        format!("{}.deliver-lock", self.dir.trim_end_matches('/'))
    }

    pub fn lock_stale_after(&self) -> u64 {
        self.lock
            .as_ref()
            .and_then(|l| l.stale_after)
            .unwrap_or(DEFAULT_LOCK_STALE_AFTER)
    }

    /// Arguments for invoking ssh.
    ///
    /// A long silent remote command, such as a database migration, can outlast
    /// an idle timeout. These arguments probe every 30 seconds and give up
    /// after six missed replies. Values already present in `ssh.options` are
    /// left as written: OpenSSH keeps the first `-o` for a keyword, and a
    /// keyword set there is not repeated.
    pub fn ssh_args(&self) -> Vec<String> {
        let mut args = vec!["-p".to_string(), self.ssh.port.to_string()];
        if let Some(key) = &self.ssh.key {
            args.push("-i".into());
            args.push(expand_tilde(key));
            if !self.ssh.agent {
                args.push("-o".into());
                args.push("IdentitiesOnly=yes".into());
            }
        }
        if let Some(known_hosts) = &self.ssh.known_hosts {
            args.push("-o".into());
            args.push(format!("UserKnownHostsFile={}", expand_tilde(known_hosts)));
            args.push("-o".into());
            args.push("GlobalKnownHostsFile=/dev/null".into());
        }
        if let Some(shkc) = self
            .ssh
            .strict_host_key_checking
            .as_deref()
            .or_else(|| self.ssh.known_hosts.as_ref().map(|_| "yes"))
        {
            args.push("-o".into());
            args.push(format!("StrictHostKeyChecking={shkc}"));
        }
        if let Some(jump) = &self.ssh.jump {
            args.push("-J".into());
            args.push(jump.clone());
        }
        args.extend(self.ssh.options.iter().cloned());
        append_default_ssh_keepalives(&mut args, &self.ssh.options);
        args
    }

    /// Arguments for invoking scp.
    ///
    /// Identical to `ssh_args`, except for the port: scp spells it `-o Port=`,
    /// because it reserves `-p` for preserving mode and timestamps.
    pub fn scp_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        let mut rest = self.ssh_args().into_iter();
        while let Some(arg) = rest.next() {
            if arg == "-p" {
                if let Some(port) = rest.next() {
                    args.push("-o".into());
                    args.push(format!("Port={port}"));
                }
            } else {
                args.push(arg);
            }
        }
        args
    }

    /// `user@host:` for remote targets, empty for local ones.
    pub fn dest_prefix(&self, host: &str) -> String {
        if self.is_local() {
            String::new()
        } else {
            format!("{}@{host}:", self.ssh.user)
        }
    }

    pub fn describe(&self, host: &str) -> String {
        if self.is_local() {
            "local".to_string()
        } else {
            let key = self
                .ssh
                .key
                .as_deref()
                .map(|k| format!(" (key {k})"))
                .unwrap_or_else(|| " (agent)".to_string());
            format!("ssh {}@{host}:{}{key}", self.ssh.user, self.ssh.port)
        }
    }
}

fn ssh_keyword_matches(value: &str, key: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    value == key || value.starts_with(&format!("{key}=")) || value.starts_with(&format!("{key} "))
}

fn ssh_keyword_set(options: &[String], name: &str) -> bool {
    let key = name.to_ascii_lowercase();
    let mut index = 0;
    while index < options.len() {
        let arg = &options[index];
        let configured = if arg == "-o" {
            index += 1;
            options
                .get(index)
                .is_some_and(|value| ssh_keyword_matches(value, &key))
        } else if let Some(rest) = arg.strip_prefix("-o") {
            !rest.is_empty() && ssh_keyword_matches(rest, &key)
        } else {
            ssh_keyword_matches(arg, &key)
        };
        if configured {
            return true;
        }
        index += 1;
    }
    false
}

fn append_default_ssh_keepalives(args: &mut Vec<String>, options: &[String]) {
    for (name, value) in [
        ("ServerAliveInterval", "ServerAliveInterval=30"),
        ("ServerAliveCountMax", "ServerAliveCountMax=6"),
    ] {
        if !ssh_keyword_set(options, name) {
            args.push("-o".into());
            args.push(value.into());
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Defaults {
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretsConfig {
    /// Ordered fallback chain — the first provider that has a name wins.
    #[serde(default)]
    pub providers: Option<serde_yaml::Value>,
    /// The secrets this app needs. A list of names, or a mapping when a secret
    /// comes from somewhere other than the default chain.
    #[serde(default)]
    pub define: Option<serde_yaml::Value>,
}

/// Where a service's runtime logs live on the target, for `deliver logs`.
///
/// Only the `docker-compose` deployer can answer this from the deploy itself;
/// a `files` or `hugo` release is served by a web server the deploy never
/// configured, and a `commands` service could be anything. Rather than guess a
/// path that would be wrong on half of the hosts this tool targets, those
/// services say where to look.
///
/// Exactly one of `unit`, `files` or `command` is set — see [`LogsConfig::validate`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsConfig {
    /// A systemd unit, read with `journalctl -u`.
    #[serde(default)]
    pub unit: Option<String>,
    /// Log files on the target, read with `tail`.
    #[serde(default)]
    pub files: Vec<String>,
    /// Escape hatch: run this exact command on the target. `{tail}` becomes the
    /// line count and `{follow}` becomes `-f` when `--follow` is given.
    #[serde(default)]
    pub command: Option<String>,
}

impl LogsConfig {
    /// One source, not none and not several: two answers to "where are the
    /// logs?" would mean the command silently picks one of them.
    fn validate(&self, service: &str) -> Result<()> {
        let set: Vec<&str> = [
            self.unit.as_ref().map(|_| "unit"),
            (!self.files.is_empty()).then_some("files"),
            self.command.as_ref().map(|_| "command"),
        ]
        .into_iter()
        .flatten()
        .collect();
        match set.len() {
            1 => Ok(()),
            0 => bail!(
                "service '{service}': `logs:` needs one of `unit:`, `files:` or `command:`"
            ),
            _ => bail!(
                "service '{service}': `logs:` sets {} — use exactly one of `unit:`, `files:` or `command:`",
                set.join(" and ")
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub deployer: String,
    /// Managed nginx service to cover this service's release.
    #[serde(default)]
    pub maintenance: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Raw steps run before the deployer's own steps.
    #[serde(default, alias = "before")]
    pub pre: Vec<serde_yaml::Value>,
    /// Raw steps run after them.
    #[serde(default, alias = "after")]
    pub post: Vec<serde_yaml::Value>,
    #[serde(default)]
    pub config: serde_yaml::Value,
    #[serde(default)]
    pub verify: Vec<serde_yaml::Value>,
    /// Keep re-running `verify` for a while after the release is live.
    #[serde(default)]
    pub soak: Option<SoakConfig>,
    /// Where this service's runtime logs are, when the deployer cannot say.
    #[serde(default)]
    pub logs: Option<LogsConfig>,
}

fn default_true() -> bool {
    true
}

/// A soak window: after the release is live, `deliver deploy` stays attached
/// and re-runs the service's `verify` checks `every` so often `for` so long.
/// A release that answers one probe and dies ninety seconds later — a missing
/// env var, a failed migration, an OOM — fails inside the window and unwinds
/// like any other failed check, instead of after `deliver` has exited zero.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoakConfig {
    /// How long the window lasts.
    #[serde(rename = "for")]
    pub duration: Span,
    /// How often the checks re-run inside it.
    pub every: Span,
}

impl SoakConfig {
    fn validate(&self, service: &str, checks: usize) -> Result<()> {
        if checks == 0 {
            bail!("service '{service}': `soak:` re-runs the `verify:` checks, and there are none");
        }
        if self.duration.0 == 0 || self.every.0 == 0 {
            bail!("service '{service}': `soak:` needs a `for:` and an `every:` above zero");
        }
        if self.every.0 > self.duration.0 {
            bail!(
                "service '{service}': `soak.every` ({}) is longer than `soak.for` ({}), so the checks would never re-run",
                self.every,
                self.duration
            );
        }
        Ok(())
    }
}

/// A length of time in whole seconds, written as `90`, `90s`, `5m` or `1h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span(pub u64);

impl Span {
    pub fn parse(text: &str) -> Result<Span> {
        let text = text.trim();
        let (digits, unit) = text.split_at(
            text.find(|c: char| !c.is_ascii_digit())
                .unwrap_or(text.len()),
        );
        let scale = match unit {
            "" | "s" => 1,
            "m" => 60,
            "h" => 3600,
            _ => {
                bail!("invalid duration {text:?} (use seconds, or a number followed by s, m or h)")
            }
        };
        let n: u64 = digits.parse().map_err(|_| {
            anyhow::anyhow!(
                "invalid duration {text:?} (use seconds, or a number followed by s, m or h)"
            )
        })?;
        Ok(Span(n * scale))
    }
}

impl std::fmt::Display for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (h, m, s) = (self.0 / 3600, self.0 % 3600 / 60, self.0 % 60);
        let mut out = String::new();
        if h > 0 {
            out.push_str(&format!("{h}h"));
        }
        if m > 0 {
            out.push_str(&format!("{m}m"));
        }
        if s > 0 || out.is_empty() {
            out.push_str(&format!("{s}s"));
        }
        f.write_str(&out)
    }
}

impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Seconds(u64),
            Text(String),
        }
        match Raw::deserialize(d)? {
            Raw::Seconds(n) => Ok(Span(n)),
            Raw::Text(text) => Span::parse(&text).map_err(serde::de::Error::custom),
        }
    }
}

impl Serialize for Span {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_u64(self.0)
    }
}

/// Tag the commit that shipped, so "what's live?" is answerable from git alone.
/// Off by default — tagging is a side effect on your history, so it's opt-in.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Tag name template. `{version}` `{deploy}` `{sha}` are substituted.
    #[serde(default)]
    pub name: Option<String>,
    /// Push the tag after creating it.
    #[serde(default)]
    pub push: bool,
    #[serde(default)]
    pub remote: Option<String>,
    /// Annotated (default) vs lightweight.
    #[serde(default = "default_true")]
    pub annotate: bool,
}

/// Governs both identities: how the app's release number is derived, and
/// whether a successful deploy tags the commit that shipped. Delivery Boy's own
/// deploy id is always computed independently (see version.rs).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersioningConfig {
    /// tag (default) | commit | commit-count
    #[serde(default, alias = "from")]
    pub version_from: Option<String>,
    /// Refuse a release from a dirty working tree. Met by construction for a
    /// tagged release, which is built from a clean copy of its commit; it
    /// applies to `from: commit`/`commit-count`, which build in place.
    #[serde(default)]
    pub require_clean: bool,
    /// Refuse a release whose commit is not on the release branch's upstream
    /// (any pushed branch without `branch`). In place: HEAD must match it.
    #[serde(default)]
    pub require_pushed: bool,
    /// Branch the release's commit must be on (for example `main`). In
    /// place: the branch the checkout must be on.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub tag: Option<TagConfig>,
    /// Local steps that run only after the release tag exists and, when
    /// configured, has been pushed. Use this for work that needs the final tag,
    /// such as creating a GitHub release from artifacts built earlier.
    #[serde(default)]
    pub after_tag: Vec<serde_yaml::Value>,
}

fn default_notification_events() -> Vec<String> {
    vec![
        "succeeded".to_string(),
        "failed".to_string(),
        "rolled_back".to_string(),
    ]
}

/// A release-level notice. Notices run outside the deploy plan: a failed notice
/// cannot roll back a good release, and failures can still be announced after
/// the plan has unwound its reversible steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationConfig {
    /// `slack` is currently supported through an incoming webhook.
    pub channel: String,
    /// Name of a declared secret containing the webhook URL.
    pub webhook_secret: String,
    /// `started`, `succeeded`, and/or `failed`.
    #[serde(default = "default_notification_events")]
    pub events: Vec<String>,
    /// Optional command that prints a complete JSON payload for a successful
    /// release. It runs in the repository root.
    #[serde(default)]
    pub success_payload_command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    pub app: String,
    #[serde(default)]
    pub defaults: Defaults,
    pub targets: BTreeMap<String, Target>,
    #[serde(default)]
    pub secrets: Option<SecretsConfig>,
    /// `release:` remains accepted as the older spelling.
    #[serde(default, alias = "release")]
    pub versioning: Option<VersioningConfig>,
    #[serde(default)]
    pub notifications: Vec<NotificationConfig>,
    pub services: BTreeMap<String, Service>,
}

impl Config {
    /// Resolve a service's target name, falling back to `defaults.target`.
    pub fn target_name_for(&self, service: &Service) -> Result<String> {
        match service
            .target
            .clone()
            .or_else(|| self.defaults.target.clone())
        {
            Some(name) => Ok(name),
            None => bail!("service has no target and defaults.target is unset"),
        }
    }

    /// Aim the config at `name` (the `--target` flag): it becomes
    /// `defaults.target`, so every service without its own `target:` follows.
    /// Returns the services that pin a different target, which stay put.
    pub fn select_target(&mut self, name: &str) -> Result<Vec<(String, String)>> {
        if !self.targets.contains_key(name) {
            let known: Vec<&str> = self.targets.keys().map(|s| s.as_str()).collect();
            bail!(
                "unknown target '{name}' — this config defines: {}",
                known.join(", ")
            );
        }
        self.defaults.target = Some(name.to_string());
        Ok(self
            .services
            .iter()
            .filter_map(|(service, s)| {
                s.target
                    .as_ref()
                    .filter(|own| *own != name)
                    .map(|own| (service.clone(), own.clone()))
            })
            .collect())
    }

    pub fn target_for(&self, service: &Service) -> Result<(String, Target)> {
        let name = self.target_name_for(service)?;
        let target = self
            .targets
            .get(&name)
            .with_context(|| format!("unknown target '{name}'"))?;
        Ok((name, target.clone()))
    }

    /// Pin the config's relative paths to this machine to `checkout`.
    ///
    /// A release runs in a clean copy of its commit (see `source`), so a
    /// relative path would otherwise be read against the copy. Two of them name
    /// things that are this machine's rather than the commit's: a `method:
    /// local` target's `dir` — where the release lands, which must outlive the
    /// copy — and an ssh `key`, which git ignores when it sits in the repo.
    pub fn anchor_local_paths(&mut self, checkout: &Path) {
        self.anchor_paths(&checkout.to_string_lossy(), cfg!(windows));
    }

    /// [`Config::anchor_local_paths`], with the platform's path rules passed
    /// in so both can be tested anywhere. On Windows the checkout arrives
    /// canonicalized (`\\?\C:\…`, see `discover`), a form `sh` cannot use, and a
    /// local `dir` gets the forward slashes `load` gives every local `dir`.
    fn anchor_paths(&mut self, checkout: &str, windows: bool) {
        let checkout = if windows {
            without_verbatim(checkout)
        } else {
            checkout.to_string()
        };
        let separator = if windows { '\\' } else { '/' };
        let anchored = |path: &str| {
            let absolute = path.starts_with('~')
                || path.starts_with(['/', '\\'])
                || (windows && path.as_bytes().get(1) == Some(&b':'));
            (!absolute).then(|| {
                format!(
                    "{}{separator}{path}",
                    checkout.trim_end_matches(['/', '\\'])
                )
            })
        };
        for target in self.targets.values_mut() {
            if target.is_local() {
                if let Some(dir) = anchored(&target.dir) {
                    target.dir = sh_path(&dir, windows);
                }
            }
            if let Some(key) = target.ssh.key.as_deref().and_then(anchored) {
                target.ssh.key = Some(key);
            }
            if let Some(known_hosts) = target.ssh.known_hosts.as_deref().and_then(anchored) {
                target.ssh.known_hosts = Some(known_hosts);
            }
        }
    }
}

/// A Windows path without the verbatim prefix `canonicalize` adds:
/// `\\?\C:\x` is `C:\x`, and `\\?\UNC\server\share` is `\\server\share`.
fn without_verbatim(path: &str) -> String {
    match path.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_string(),
        },
        None => path.to_string(),
    }
}

pub fn load(path: &Path) -> Result<Config> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut config: Config =
        serde_yaml::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;

    if config.version != SUPPORTED_VERSION {
        bail!(
            "unsupported config version {} (this build supports {})",
            config.version,
            SUPPORTED_VERSION
        );
    }
    if config.targets.is_empty() {
        bail!("no targets defined");
    }
    if config.services.is_empty() {
        bail!("no services defined");
    }
    for (name, target) in config.targets.iter_mut() {
        target.normalize(name)?;
    }
    for (name, service) in &config.services {
        config
            .target_for(service)
            .with_context(|| format!("service '{name}'"))?;
        for dep in &service.needs {
            if !config.services.contains_key(dep) {
                bail!("service '{name}': needs unknown service '{dep}'");
            }
        }
        if let Some(logs) = &service.logs {
            logs.validate(name)?;
        }
        if let Some(soak) = &service.soak {
            soak.validate(name, service.verify.len())?;
        }
    }
    if let Some(versioning) = &config.versioning {
        if !versioning.after_tag.is_empty()
            && !versioning
                .tag
                .as_ref()
                .map(|tag| tag.enabled)
                .unwrap_or(false)
        {
            bail!("versioning.after_tag requires versioning.tag.enabled: true");
        }
    }
    for notice in &config.notifications {
        if notice.channel != "slack" {
            bail!(
                "notification channel '{}' is not supported (have: slack)",
                notice.channel
            );
        }
        for event in &notice.events {
            if !matches!(
                event.as_str(),
                "started" | "succeeded" | "failed" | "rolled_back"
            ) {
                bail!(
                    "notification event '{event}' is not supported (have: started, succeeded, failed, rolled_back)"
                );
            }
        }
    }
    Ok(config)
}

#[cfg(test)]
mod sh_path_tests {
    use super::sh_path;

    #[test]
    fn a_windows_path_reaches_sh_with_forward_slashes() {
        assert_eq!(
            sh_path(r"C:\Users\RUNNER~1\AppData\Local\Temp\dest", true),
            "C:/Users/RUNNER~1/AppData/Local/Temp/dest"
        );
        assert_eq!(sh_path("C:/already/forward", true), "C:/already/forward");
    }

    #[test]
    fn a_unix_path_is_left_exactly_as_written() {
        // A backslash is a legal (if odd) character in a unix file name.
        assert_eq!(sh_path(r"/srv/odd\name", false), r"/srv/odd\name");
    }

    fn anchored(checkout: &str, windows: bool) -> super::Config {
        let mut config: super::Config = serde_yaml::from_str(
            r#"
version: 1
app: demo
targets:
  here: {method: local, dir: dest, ssh: {key: deploy.pem}}
  there: {method: local, dir: /srv/demo, ssh: {key: ~/.ssh/demo}}
  box: {host: box.example.md, dir: srv, ssh: {key: keys/box.pem}}
services: {}
"#,
        )
        .unwrap();
        config.anchor_paths(checkout, windows);
        config
    }

    #[test]
    fn relative_local_paths_are_pinned_to_the_checkout() {
        let config = anchored("/home/me/app", false);
        assert_eq!(config.targets["here"].dir, "/home/me/app/dest");
        assert_eq!(
            config.targets["here"].ssh.key.as_deref(),
            Some("/home/me/app/deploy.pem")
        );
        assert_eq!(config.targets["there"].dir, "/srv/demo");
        assert_eq!(
            config.targets["there"].ssh.key.as_deref(),
            Some("~/.ssh/demo")
        );
        // A remote target's dir is on the remote, not here.
        assert_eq!(config.targets["box"].dir, "srv");
        assert_eq!(
            config.targets["box"].ssh.key.as_deref(),
            Some("/home/me/app/keys/box.pem")
        );
    }

    #[test]
    fn a_canonical_windows_checkout_reaches_sh_as_a_plain_path() {
        let config = anchored(r"\\?\C:\Users\me\app", true);
        assert_eq!(config.targets["here"].dir, "C:/Users/me/app/dest");
        assert_eq!(
            config.targets["here"].ssh.key.as_deref(),
            Some(r"C:\Users\me\app\deploy.pem")
        );
        let config = anchored(r"\\?\UNC\server\share\app", true);
        assert_eq!(config.targets["here"].dir, "//server/share/app/dest");
    }
}

#[cfg(test)]
mod schema_tests {
    //! The schema is a second description of what [`load`] accepts, so these
    //! tests hold the two together: every config the CLI accepts must satisfy
    //! the schema, every field `config.rs` gains must reach it, and a typo the
    //! loader refuses must be one an editor underlines.

    use super::*;
    use serde_json::Value as Json;
    use std::collections::BTreeSet;

    fn validator() -> jsonschema::Validator {
        let schema: Json = serde_json::from_str(SCHEMA).expect("SCHEMA is JSON");
        jsonschema::draft7::new(&schema).expect("SCHEMA is a valid draft-07 schema")
    }

    #[test]
    fn http_verification_schema_boolean_defaults() {
        let schema: Json = serde_json::from_str(SCHEMA).unwrap();
        for path in [
            "/definitions/verifyCheck/properties/http",
            "/definitions/dockerComposeConfig/properties/health",
        ] {
            let parent = schema.pointer(path).unwrap();
            let field = &parent["properties"]["follow_redirects"];
            assert!(field["type"] == "boolean" && field["default"] == false);
            assert!(field["description"].as_str().unwrap().contains("false"));
            let validate = jsonschema::draft7::new(parent).unwrap();
            for value in [
                serde_json::json!({"url": "https://example.com/health"}),
                serde_json::json!({"url": "https://example.com/health", "follow_redirects": false}),
                serde_json::json!({"url": "https://example.com/health", "follow_redirects": true}),
            ] {
                assert!(validate.is_valid(&value));
            }
            assert!(!validate.is_valid(&serde_json::json!({
                "url": "https://example.com/health", "follow_redirects": "true"
            })));
        }
    }

    fn yaml_to_json(text: &str) -> Json {
        let yaml: serde_yaml::Value = serde_yaml::from_str(text).expect("YAML");
        serde_json::to_value(yaml).expect("YAML with string keys")
    }

    fn schema_errors(instance: &Json) -> Vec<String> {
        let validator = validator();
        validator
            .iter_errors(instance)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect()
    }

    fn load_text(name: &str, text: &str) -> Result<Config> {
        let dir = std::env::temp_dir().join(format!("deliver-schema-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.yml"));
        std::fs::write(&path, text).unwrap();
        load(&path)
    }

    /// A file from the source tree, with a Windows checkout's CRLF folded to LF.
    fn manifest(rel: &str) -> Option<String> {
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel))
            .ok()
            .map(|text| text.replace("\r\n", "\n"))
    }

    /// Every config this repository writes down anywhere: the raw strings the
    /// integration tests feed the CLI, the YAML in the README and the docs, and
    /// the repo's own release config. Files missing from a packaged crate are
    /// skipped, not failed.
    fn corpus() -> Vec<(String, String)> {
        let mut out = Vec::new();
        if let Some(src) = manifest("tests/plan.rs") {
            for (i, chunk) in src.split("r#\"").skip(1).enumerate() {
                let body = chunk.split("\"#").next().unwrap_or_default();
                if body.contains("version: 1") && body.contains("services:") {
                    out.push((format!("tests/plan.rs raw string #{i}"), body.to_string()));
                }
            }
        }
        let mut docs = vec!["README.md".to_string()];
        if let Ok(entries) =
            std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("site/content/docs"))
        {
            for entry in entries.flatten() {
                docs.push(format!(
                    "site/content/docs/{}",
                    entry.file_name().to_string_lossy()
                ));
            }
        }
        for doc in docs {
            let Some(text) = manifest(&doc) else { continue };
            for (i, chunk) in text.split("```yaml\n").skip(1).enumerate() {
                let body = chunk.split("```").next().unwrap_or_default();
                if body.contains("version: 1") && body.contains("services:") {
                    out.push((format!("{doc} yaml block #{i}"), body.to_string()));
                }
            }
        }
        if let Some(own) = manifest(".deliver.yml") {
            out.push((".deliver.yml".into(), own));
        }
        out
    }

    #[test]
    fn the_schema_is_valid_and_published_where_init_points() {
        let schema: Json = serde_json::from_str(SCHEMA).unwrap();
        assert!(jsonschema::meta::is_valid(&schema));
        assert_eq!(schema["$id"], SCHEMA_URL);
        assert!(schema_modeline().ends_with(SCHEMA_URL));
    }

    /// The site serves a copy at [`SCHEMA_URL`]. A copy that drifts from the
    /// one the binary prints is a schema an editor enforces and the CLI does not.
    #[test]
    fn the_site_copy_is_the_same_schema() {
        let Some(site) = manifest("site/static/schema/v1.json") else {
            assert!(
                manifest("site/hugo.toml").is_none(),
                "the site exists but has no site/static/schema/v1.json"
            );
            return;
        };
        assert_eq!(
            site,
            SCHEMA.replace("\r\n", "\n"),
            "run: deliver schema > site/static/schema/v1.json"
        );
    }

    #[test]
    fn every_config_the_loader_accepts_satisfies_the_schema() {
        let corpus = corpus();
        assert!(corpus.len() >= 20, "corpus shrank to {}", corpus.len());
        let mut checked = 0;
        let mut failures = Vec::new();
        for (name, text) in &corpus {
            if load_text("corpus", text).is_err() {
                continue; // a deliberately bad config, or a template
            }
            // Loads, but exists to prove `plan` refuses it: a `commands`
            // service with no steps. The schema refusing it earlier is the point.
            if text.contains("deployer: commands\n    config: {}") {
                assert!(!schema_errors(&yaml_to_json(text)).is_empty(), "{name}");
                continue;
            }
            checked += 1;
            let errors = schema_errors(&yaml_to_json(text));
            if !errors.is_empty() {
                failures.push(format!("{name}:\n  {}\n{text}", errors.join("\n  ")));
            }
        }
        assert!(checked >= 20, "only {checked} corpus configs load");
        assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    }

    /// Uses every field `config.rs` defines, so the drift check below has a
    /// value for each of them.
    const KITCHEN_SINK: &str = r#"
version: 1
app: sink
defaults: {target: production}
targets:
  production:
    host: app.example.com
    dir: /srv/sink
    method: ssh
    sudo: true
    lock: {stale_after: 600}
    preflight: {dns: fail}
    ssh:
      user: deploy
      port: 2222
      key: ~/.ssh/deploy.pem
      agent: false
      strict_host_key_checking: accept-new
      jump: bastion.example.com
      options: [-o, ServerAliveInterval=30]
  edge:
    hosts: [a.example.com, b.example.com]
    dir: /srv/sink
    ssh:
      known_hosts: /tmp/deliver-known-hosts
secrets:
  providers: [env]
  define: [WEBHOOK]
versioning:
  version_from: commit-count
  require_clean: true
  require_pushed: true
  branch: main
  tag: {enabled: true, name: "v{version}", push: true, remote: origin, annotate: false}
  after_tag: [{command: "echo {version}"}]
notifications:
  - channel: slack
    webhook_secret: WEBHOOK
    events: [started, succeeded, failed]
    success_payload_command: ./payload.sh
services:
  web:
    deployer: files
    target: production
    enabled: true
    pre: [{command: make}]
    post: [{ssh: "true"}]
    config: {src: dist}
    verify: [{http: {url: "https://app.example.com/"}}]
    soak: {for: 5m, every: 30s}
    logs: {unit: web.service}
  worker:
    deployer: commands
    needs: [web]
    maintenance: ingress
    config: {steps: [{ssh: "true"}]}
    logs: {command: "tail {follow} -n {tail} /var/log/worker.log"}
  cron:
    deployer: commands
    config: {steps: [{ssh: "true"}]}
    logs: {files: [/var/log/cron.log]}
  ingress:
    deployer: nginx-vhost
    config: {conf: nginx/site.conf, maintenance: {health_path: /health}}
"#;

    /// Collect every field path the loaded config serializes, marking whether
    /// any instance of it carried a value. Map keys (target and service names)
    /// become `*`; user-authored blocks (`config`, steps, checks, secrets) stop
    /// the walk, since their keys are the deployer's to define, not `config.rs`'s.
    fn walk(value: &Json, path: String, seen: &mut BTreeSet<String>, set: &mut BTreeSet<String>) {
        const OPAQUE: &[&str] = &[
            "config",
            "pre",
            "post",
            "verify",
            "after_tag",
            "providers",
            "define",
        ];
        if let Json::Object(map) = value {
            for (key, child) in map {
                let dynamic = path == "targets" || path == "services";
                let next = match (path.is_empty(), dynamic) {
                    (true, _) => key.clone(),
                    (false, true) => format!("{path}.*"),
                    (false, false) => format!("{path}.{key}"),
                };
                if !dynamic {
                    seen.insert(next.clone());
                    if !child.is_null() {
                        set.insert(next.clone());
                    }
                }
                if !OPAQUE.contains(&key.as_str()) || dynamic {
                    walk(child, next, seen, set);
                }
            }
        } else if let Json::Array(items) = value {
            for item in items {
                walk(item, format!("{path}[]"), seen, set);
            }
        }
    }

    fn strip_nulls(value: &mut Json) {
        match value {
            Json::Object(map) => {
                map.retain(|_, v| !v.is_null());
                map.values_mut().for_each(strip_nulls);
            }
            Json::Array(items) => items.iter_mut().for_each(strip_nulls),
            _ => {}
        }
    }

    /// The loaded config, serialized back out, names every field `config.rs`
    /// has — defaults included — under its canonical spelling. So a field
    /// added to the structs without the schema learning it fails here twice
    /// over: the schema's `additionalProperties: false` rejects it, and if it
    /// is an `Option` the kitchen sink above never set, the walk reports it.
    #[test]
    fn a_field_added_to_config_rs_must_reach_the_schema() {
        let config = load_text("sink", KITCHEN_SINK).expect("the kitchen sink loads");
        let mut json = serde_json::to_value(&config).unwrap();

        let (mut seen, mut set) = (BTreeSet::new(), BTreeSet::new());
        walk(&json, String::new(), &mut seen, &mut set);
        // Folded into `ssh:` on load, by design.
        let folded = ["targets.*.user", "targets.*.port"];
        let unset: Vec<&String> = seen
            .difference(&set)
            .filter(|p| !folded.contains(&p.as_str()))
            .collect();
        assert!(
            unset.is_empty(),
            "KITCHEN_SINK never sets {unset:?}: give it a value there and describe it in config.schema.json"
        );

        strip_nulls(&mut json);
        let errors = schema_errors(&json);
        assert!(errors.is_empty(), "{errors:#?}");
    }

    /// Older spellings `load` still accepts are ones the schema accepts too.
    #[test]
    fn aliases_and_deprecated_keys_validate() {
        let text = r#"
version: 1
app: old
defaults: {target: prod}
targets:
  prod: {host: old.example.com, user: root, port: 22, dir: /srv/old}
release: {from: tag}
services:
  web:
    deployer: nginx_vhost
    before: [{command: make}]
    after: [{ssh: "true"}]
    config: {conf: nginx/site.conf}
"#;
        load_text("aliases", text).expect("load accepts the old spellings");
        assert_eq!(schema_errors(&yaml_to_json(text)), Vec::<String>::new());
    }

    const MINIMAL: &str = r#"
version: 1
app: typo
defaults: {target: prod}
targets:
  prod: {host: typo.example.com, dir: /srv/typo}
services:
  web: {deployer: files, config: {src: dist}}
"#;

    /// A mistake the loader refuses is one the editor underlines — the point of
    /// the schema is to move `deliver validate`'s error to the keystroke.
    #[test]
    fn typos_the_loader_refuses_are_schema_errors_too() {
        load_text("minimal", MINIMAL).expect("the baseline loads");
        assert!(schema_errors(&yaml_to_json(MINIMAL)).is_empty());

        let cases = [
            (
                "unknown top-level key",
                MINIMAL.replace("defaults:", "default:"),
            ),
            ("unknown target key", MINIMAL.replace("{host:", "{hots:")),
            (
                "bad method",
                MINIMAL.replace("dir: /srv/typo}", "dir: /srv/typo, method: rsync}"),
            ),
            (
                "port is not a number",
                MINIMAL.replace("dir: /srv/typo}", "dir: /srv/typo, ssh: {port: twenty}}"),
            ),
            (
                "unknown service key",
                MINIMAL.replace("{deployer: files,", "{deployer: files, verfy: [],"),
            ),
            (
                "unsupported version",
                MINIMAL.replace("version: 1", "version: 2"),
            ),
            (
                "unsupported notification channel",
                format!("{MINIMAL}notifications: [{{channel: email, webhook_secret: X}}]\n"),
            ),
            (
                "no services",
                MINIMAL.replace("  web: {deployer: files, config: {src: dist}}\n", "  {}\n"),
            ),
        ];
        for (what, text) in cases {
            assert!(
                load_text("typo", &text).is_err(),
                "{what}: load accepted\n{text}"
            );
            assert!(
                !schema_errors(&yaml_to_json(&text)).is_empty(),
                "{what}: the schema accepted what load refuses\n{text}"
            );
        }
    }

    /// Deployer settings the plan refuses, caught before `plan` runs.
    #[test]
    fn a_deployer_config_missing_what_it_requires_is_a_schema_error() {
        let cases = [
            ("unknown deployer", "{deployer: ftp}"),
            ("files without src", "{deployer: files, config: {}}"),
            ("commands without steps", "{deployer: commands, config: {}}"),
            (
                "macos-app without appcast.url",
                "{deployer: macos-app, config: {appcast: {}}}",
            ),
            ("terraform without dir", "{deployer: terraform, config: {}}"),
            (
                "a raw step that is neither",
                "{deployer: commands, config: {steps: [{run: ls}]}}",
            ),
            (
                "an unknown verify check",
                "{deployer: files, config: {src: d}, verify: [{ping: x}]}",
            ),
        ];
        for (what, service) in cases {
            let text = MINIMAL.replace("{deployer: files, config: {src: dist}}", service);
            assert!(
                !schema_errors(&yaml_to_json(&text)).is_empty(),
                "{what}: the schema accepted\n{text}"
            );
        }
    }

    #[test]
    fn known_hosts_enforces_strict_pinning_and_anchors_relative_paths() {
        for bad in ["no", "accept-new"] {
            let text = format!(
                r#"
version: 1
app: pin
defaults: {{target: prod}}
targets:
  prod:
    host: pin.example.com
    dir: /srv/pin
    ssh:
      known_hosts: /tmp/run/known_hosts
      strict_host_key_checking: {bad}
services:
  web: {{deployer: files, config: {{src: dist}}}}
"#
            );
            let err = load_text("pin", &text).unwrap_err().to_string();
            assert!(
                err.contains("strict_host_key_checking: yes"),
                "expected strict pinning error for {bad}: {err}"
            );
        }

        let rel = r#"
version: 1
app: pin
defaults: {target: prod}
targets:
  prod:
    host: pin.example.com
    dir: /srv/pin
    ssh:
      known_hosts: .run/known_hosts
services:
  web: {deployer: files, config: {src: dist}}
"#;
        let mut cfg = load_text("pin", rel).unwrap();
        cfg.anchor_paths("/checkout/root", false);
        assert_eq!(
            cfg.targets["prod"].ssh.known_hosts.as_deref(),
            Some("/checkout/root/.run/known_hosts")
        );
    }
}

#[cfg(test)]
mod ssh_keepalive_tests {
    use super::Target;

    fn has_option(args: &[String], value: &str) -> bool {
        args.windows(2)
            .any(|pair| pair[0] == "-o" && pair[1] == value)
    }

    #[test]
    fn ssh_and_scp_args_keep_idle_connections_alive() {
        let target: Target = serde_yaml::from_str("dir: /srv/app\n").unwrap();
        for args in [target.ssh_args(), target.scp_args()] {
            assert!(has_option(&args, "ServerAliveInterval=30"), "{args:?}");
            assert!(has_option(&args, "ServerAliveCountMax=6"), "{args:?}");
        }
        let scp = target.scp_args();
        assert!(has_option(&scp, "Port=22"), "{scp:?}");
        assert!(!scp.iter().any(|arg| arg == "-p"));
    }

    #[test]
    fn ssh_options_override_keepalive_defaults() {
        let target: Target = serde_yaml::from_str(
            r#"
dir: /srv/app
ssh:
  options: ["-o", "ServerAliveInterval=15", "-oServerAliveCountMax=2"]
"#,
        )
        .unwrap();
        let args = target.ssh_args();
        assert!(has_option(&args, "ServerAliveInterval=15"), "{args:?}");
        assert!(
            args.iter().any(|arg| arg == "-oServerAliveCountMax=2"),
            "{args:?}"
        );
        assert!(!args
            .iter()
            .any(|arg| arg.contains("ServerAliveInterval=30")));
        assert!(!args.iter().any(|arg| arg.contains("ServerAliveCountMax=6")));

        let interval_only: Target = serde_yaml::from_str(
            r#"
dir: /srv/app
ssh:
  options: ["-o", "serveraliveinterval=45"]
"#,
        )
        .unwrap();
        let args = interval_only.ssh_args();
        assert!(has_option(&args, "serveraliveinterval=45"), "{args:?}");
        assert!(!args
            .iter()
            .any(|arg| arg.to_ascii_lowercase().contains("serveraliveinterval=30")));
        assert!(has_option(&args, "ServerAliveCountMax=6"), "{args:?}");
        let user_at = args
            .iter()
            .position(|arg| arg == "serveraliveinterval=45")
            .unwrap();
        let default_at = args
            .iter()
            .position(|arg| arg == "ServerAliveCountMax=6")
            .unwrap();
        assert!(user_at < default_at, "{args:?}");
    }
}
