//! `terraform` — run Terraform or OpenTofu init, plan, and apply on a local target.
//!
//! ```yaml
//! infra:
//!   deployer: terraform
//!   config:
//!     dir: infra/terraform
//!     binary: terraform          # or tofu
//!     workspace: production
//!     var_files: [prod.tfvars]
//!     vars:
//!       app_version: "{version}"
//!     backend_config: [backend.hcl]
//!     lock_timeout: 5m
//!     allow_destroy: false
//!     outputs_file: tf-outputs.json
//! ```

use super::{cfg_bool, cfg_str, PlanContext, PlannedStep, ReleaseState};
use crate::remote::shell_quote;
use crate::secrets::redact::scrub;
use anyhow::{bail, Context, Result};
use serde_yaml::Value;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const DEFAULT_BINARY: &str = "terraform";
const DEFAULT_LOCK_TIMEOUT: &str = "5m";

/// Parsed `service.config` for the terraform deployer.
#[derive(Debug, Clone)]
pub struct TerraformConfig {
    pub dir: String,
    pub binary: String,
    pub workspace: Option<String>,
    pub var_files: Vec<String>,
    pub vars: Vec<(String, String)>,
    pub backend_config: Vec<String>,
    pub targets: Vec<String>,
    pub env: Vec<(String, String)>,
    pub lock_timeout: String,
    pub plan_file: String,
    pub allow_destroy: bool,
    pub parallelism: Option<u64>,
    pub outputs_file: Option<String>,
    pub extra_args: Vec<String>,
    /// Preflight runs a full `init` (backend included) instead of the
    /// offline `init -backend=false`. Needs backend credentials.
    pub preflight_init: bool,
}

fn expand(template: &str, ctx: &PlanContext) -> String {
    template
        .replace("{version}", &ctx.version.marketing_version())
        .replace("{release}", &ctx.version.release_display())
        .replace("{deploy}", &ctx.version.id)
        .replace("{sha}", &ctx.version.git.short_sha)
        .replace("{work}", &ctx.work_dir())
}

/// Expand `{secret:NAME}` against the resolver, then the usual templates.
fn expand_value(template: &str, ctx: &PlanContext) -> Result<String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}').map(|e| start + e) else {
            break;
        };
        let inner = &rest[start + 1..end];
        let Some((kind, name)) = inner.split_once(':') else {
            out.push_str(&rest[..=end]);
            rest = &rest[end + 1..];
            continue;
        };
        if kind != "secret" {
            out.push_str(&rest[..=end]);
            rest = &rest[end + 1..];
            continue;
        }
        let value = ctx
            .resolver()
            .get(name)
            .map(|found| found.value)
            .or_else(|| {
                ctx.resolver()
                    .definition(name)
                    .filter(|d| !d.required)
                    .map(|_| String::new())
            })
            .ok_or_else(|| {
                crate::secrets::Unresolved(format!(
                    "terraform: {{secret:{name}}} needs secret '{name}', which no provider has ({})",
                    ctx.resolver().describe()
                ))
            })?;
        out.push_str(&rest[..start]);
        out.push_str(&value);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(expand(&out, ctx))
}

fn string_list(cfg: &Value, key: &str) -> Result<Vec<String>> {
    let Some(value) = cfg.get(key) else {
        return Ok(Vec::new());
    };
    let seq = value
        .as_sequence()
        .with_context(|| format!("terraform: `{key}` must be a list of strings"))?;
    let mut out = Vec::new();
    for item in seq {
        let text = item
            .as_str()
            .with_context(|| format!("terraform: each `{key}` entry must be a string"))?;
        if text.is_empty() {
            bail!("terraform: `{key}` entries must be non-empty");
        }
        if text.contains('\0') || text.chars().any(char::is_control) {
            bail!("terraform: `{key}` entry contains a control character");
        }
        out.push(text.to_string());
    }
    Ok(out)
}

fn string_map(cfg: &Value, key: &str) -> Result<Vec<(String, String)>> {
    let Some(value) = cfg.get(key) else {
        return Ok(Vec::new());
    };
    let map = value
        .as_mapping()
        .with_context(|| format!("terraform: `{key}` must be a mapping of strings"))?;
    let mut out = Vec::new();
    for (k, v) in map {
        let name = k
            .as_str()
            .with_context(|| format!("terraform: `{key}` keys must be strings"))?;
        let value = v.as_str().map(str::to_string).or_else(|| match v {
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
        let Some(value) = value else {
            bail!("terraform: `{key}.{name}` must be a string");
        };
        out.push((name.to_string(), value));
    }
    Ok(out)
}

fn has_shell_meta(value: &str) -> bool {
    value.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                ';' | '&'
                    | '|'
                    | '$'
                    | '`'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '"'
                    | '\''
                    | '\\'
                    | '*'
                    | '?'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '!'
                    | '#'
                    | '~'
            )
    })
}

fn valid_binary(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_var_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Repo-relative path: no absolute prefix and no `..` component.
fn repo_relative(path: &str, what: &str) -> Result<String> {
    if path.is_empty() {
        bail!("terraform: `{what}` must be a non-empty repo-relative path");
    }
    if path.contains('\0') || path.chars().any(char::is_control) {
        bail!("terraform: `{what}` contains a control character");
    }
    let parsed = Path::new(path);
    if parsed.is_absolute() || path.starts_with('/') || path.starts_with('\\') {
        bail!("terraform: `{what}` must be repo-relative, not an absolute path ({path})");
    }
    // Windows drive paths are not absolute on Unix; still refuse them.
    if path.len() >= 2 && path.as_bytes()[1] == b':' {
        bail!("terraform: `{what}` must be repo-relative, not an absolute path ({path})");
    }
    for component in parsed.components() {
        match component {
            Component::ParentDir => {
                bail!("terraform: `{what}` must not contain '..' ({path})");
            }
            Component::Prefix(_) | Component::RootDir => {
                bail!("terraform: `{what}` must be repo-relative, not an absolute path ({path})");
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    if path.split(['/', '\\']).any(|part| part == "..") {
        bail!("terraform: `{what}` must not contain '..' ({path})");
    }
    Ok(path.to_string())
}

/// `outputs_file` may be repo-relative or a `{work}/…` scratch path.
fn optional_outputs_path(cfg: &Value) -> Result<Option<String>> {
    match cfg_str(cfg, "outputs_file") {
        Some(path) => Ok(Some(outputs_path_template(&path)?)),
        None if cfg.get("outputs_file").is_some() => {
            bail!("terraform: `outputs_file` must be a string")
        }
        None => Ok(None),
    }
}

fn outputs_path_template(path: &str) -> Result<String> {
    if path.is_empty() {
        bail!("terraform: `outputs_file` must be a non-empty path");
    }
    if path.contains('\0') || path.chars().any(char::is_control) {
        bail!("terraform: `outputs_file` contains a control character");
    }
    if path.split(['/', '\\']).any(|part| part == "..") {
        bail!("terraform: `outputs_file` must not contain '..' ({path})");
    }
    if path == "{work}" {
        bail!("terraform: `outputs_file` must name a file under {{work}}, not {{work}} itself");
    }
    if path.starts_with("{work}/") || path.starts_with("{work}\\") {
        return Ok(path.to_string());
    }
    repo_relative(path, "outputs_file")
}

fn resolve_outputs_file(template: &str, ctx: &PlanContext) -> Result<String> {
    let expanded = expand(template, ctx).replace("{service}", &ctx.service);
    if expanded.split(['/', '\\']).any(|part| part == "..") {
        bail!("terraform: `outputs_file` must not contain '..'");
    }
    let path = PathBuf::from(&expanded);
    if path.is_absolute() {
        let work = PathBuf::from(ctx.work_dir());
        if !path.starts_with(&work) {
            bail!("terraform: `outputs_file` must be repo-relative or under {{work}} ({expanded})");
        }
        return Ok(expanded);
    }
    Ok(ctx.repo_root.join(path).to_string_lossy().into_owned())
}

pub fn parse_config(cfg: &Value) -> Result<TerraformConfig> {
    let dir = cfg_str(cfg, "dir").context("terraform: `dir` is required (the Terraform root)")?;
    let dir = repo_relative(&dir, "dir")?;

    let binary = cfg_str(cfg, "binary").unwrap_or_else(|| DEFAULT_BINARY.to_string());
    if !valid_binary(&binary) {
        bail!(
            "terraform: `binary` must be a safe executable name such as terraform or tofu (got '{binary}')"
        );
    }

    let workspace = match cfg.get("workspace") {
        Some(value) => {
            let name = value
                .as_str()
                .context("terraform: `workspace` must be a string")?;
            if name.is_empty() || name.chars().any(char::is_control) || has_shell_meta(name) {
                bail!(
                    "terraform: `workspace` must be a non-empty name without shell metacharacters"
                );
            }
            Some(name.to_string())
        }
        None => None,
    };

    let mut var_files = Vec::new();
    for path in string_list(cfg, "var_files")? {
        var_files.push(repo_relative(&path, "var_files")?);
    }

    let mut vars = Vec::new();
    for (name, value) in string_map(cfg, "vars")? {
        if !valid_var_name(&name) {
            bail!("terraform: vars key '{name}' is not a valid Terraform variable name");
        }
        vars.push((name, value));
    }

    let backend_config = string_list(cfg, "backend_config")?;
    for item in &backend_config {
        if !item.contains('=') {
            repo_relative(item, "backend_config")?;
        }
    }

    let targets = string_list(cfg, "targets")?;

    let mut env = Vec::new();
    for (name, value) in string_map(cfg, "env")? {
        if !valid_env_name(&name) {
            bail!("terraform: env key '{name}' is not a valid environment variable name");
        }
        env.push((name, value));
    }

    let lock_timeout = cfg_str(cfg, "lock_timeout").unwrap_or_else(|| DEFAULT_LOCK_TIMEOUT.into());
    if lock_timeout.is_empty() || lock_timeout.chars().any(char::is_control) {
        bail!("terraform: `lock_timeout` must be a non-empty duration such as 5m");
    }

    let plan_file = cfg_str(cfg, "plan_file").unwrap_or_else(|| "{work}/{service}-tfplan".into());
    if plan_file.is_empty() || plan_file.contains('\0') {
        bail!("terraform: `plan_file` must be a non-empty path");
    }
    if plan_file.split(['/', '\\']).any(|part| part == "..") {
        bail!("terraform: `plan_file` must not contain '..'");
    }

    if cfg.get("allow_destroy").is_some()
        && cfg.get("allow_destroy").and_then(|v| v.as_bool()).is_none()
    {
        bail!("terraform: `allow_destroy` must be true or false");
    }
    let allow_destroy = cfg_bool(cfg, "allow_destroy", false);

    let parallelism = match cfg.get("parallelism") {
        Some(value) => {
            let n = value.as_u64().or_else(|| {
                value
                    .as_i64()
                    .and_then(|i| u64::try_from(i).ok())
                    .filter(|n| *n >= 1)
            });
            let Some(n) = n.filter(|n| *n >= 1) else {
                bail!("terraform: `parallelism` must be an integer >= 1");
            };
            Some(n)
        }
        None => None,
    };

    let outputs_file = optional_outputs_path(cfg)?;

    let extra_args = string_list(cfg, "extra_args")?;

    if cfg.get("preflight_init").is_some()
        && cfg
            .get("preflight_init")
            .and_then(|v| v.as_bool())
            .is_none()
    {
        bail!("terraform: `preflight_init` must be true or false");
    }
    let preflight_init = cfg_bool(cfg, "preflight_init", false);

    Ok(TerraformConfig {
        dir,
        binary,
        workspace,
        var_files,
        vars,
        backend_config,
        targets,
        env,
        lock_timeout,
        plan_file,
        allow_destroy,
        parallelism,
        outputs_file,
        extra_args,
        preflight_init,
    })
}

/// The Terraform root and the repo files this deployer reads besides it: var
/// files and file-like backend config entries (those without `=`).
pub fn terraform_inputs(cfg: &Value) -> (Option<String>, Vec<String>) {
    let mut files = Vec::new();
    if let Some(seq) = cfg.get("var_files").and_then(|v| v.as_sequence()) {
        for item in seq {
            if let Some(path) = item.as_str() {
                files.push(path.to_string());
            }
        }
    }
    if let Some(seq) = cfg.get("backend_config").and_then(|v| v.as_sequence()) {
        for item in seq {
            if let Some(entry) = item.as_str() {
                if !entry.contains('=') {
                    files.push(entry.to_string());
                }
            }
        }
    }
    (cfg_str(cfg, "dir"), files)
}

/// Repo files this deployer reads: the Terraform root, var files, and
/// file-like backend config entries (those without `=`).
#[cfg(test)]
pub fn input_files(cfg: &Value) -> Vec<String> {
    let (dir, files) = terraform_inputs(cfg);
    dir.into_iter().chain(files).collect()
}

struct ResolvedEnv {
    pairs: Vec<(String, String)>,
    secret: bool,
}

fn resolve_env(parsed: &TerraformConfig, ctx: &PlanContext) -> Result<ResolvedEnv> {
    let mut pairs = Vec::with_capacity(parsed.env.len());
    let mut secret = false;
    for (name, raw) in &parsed.env {
        if raw.contains("{secret:") {
            secret = true;
        }
        let value = expand_value(raw, ctx)?;
        pairs.push((name.clone(), value));
    }
    Ok(ResolvedEnv { pairs, secret })
}

fn record_deploy_step(ctx: &PlanContext) -> PlannedStep {
    let root = ctx.target.dir.trim_end_matches('/');
    let root = if root.is_empty() { "." } else { root };
    let history_path = format!("{root}/.deliver/history.tsv");
    let dir_q = shell_quote(&format!("{root}/.deliver"));
    let history_q = shell_quote(&history_path);
    let stamp = &ctx.version.id;
    let release = ctx.version.release_display();
    let sha = &ctx.version.git.sha;
    let stamp_q = shell_quote(stamp);
    let release_q = shell_quote(&release);
    let sha_q = shell_quote(sha);
    let app_q = shell_quote(&ctx.app);
    let service_q = shell_quote(&ctx.service);
    let sudo = ctx.sudo_prefix();

    PlannedStep::command(
        format!("record deploy {stamp} (release {release})"),
        format!(
            "set -e; {sudo}mkdir -p {dir_q}; \
             N=1; if {sudo}test -f {history_q}; then \
               N=$(( $({sudo}wc -l {history_q} | awk '{{print $1}}') + 1 )); fi; \
             printf '%s\\t%s\\t%s\\t%s\\t%s\\tdeploy\\t%s\\t%s\\n' \"$N\" {stamp_q} {release_q} {sha_q} \"$(date -u +%Y-%m-%dT%H:%M:%SZ)\" {app_q} {service_q} \
               | {sudo}tee -a {history_q} >/dev/null; \
             echo \"deploy #$N · {stamp} · release {release}\""
        ),
    )
    .with_release_state(ReleaseState {
        history_path,
        app: ctx.app.clone(),
        live_path: None,
        releases_dir: None,
        previous_marker: None,
        backups_dir: None,
    })
}

fn plan_parent(plan_file: &str) -> String {
    Path::new(plan_file)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".into())
}

fn next_secret_var_env(existing: &[(String, String)], index: &mut usize) -> String {
    loop {
        let candidate = format!("DELIVER_TF_SECRET_VAR_{}", *index);
        *index += 1;
        if !existing.iter().any(|(k, _)| k == &candidate) {
            return candidate;
        }
    }
}

fn mark_secret(mut step: PlannedStep, secret: bool) -> PlannedStep {
    if secret {
        step.secret = true;
    }
    step
}

pub fn compile(cfg: &Value, ctx: &PlanContext) -> Result<Vec<PlannedStep>> {
    if !ctx.target.is_local() {
        bail!(
            "terraform: this deployer runs on a `method: local` target (got host '{}'). \
             Point the service at a local target, for example `method: local`.",
            ctx.host
        );
    }

    let parsed = parse_config(cfg)?;

    let plan_file = expand(&parsed.plan_file, ctx).replace("{service}", &ctx.service);
    if plan_file.split(['/', '\\']).any(|part| part == "..") {
        bail!("terraform: `plan_file` must not contain '..'");
    }
    let parent = plan_parent(&plan_file);
    let ResolvedEnv {
        pairs: env_pairs,
        secret,
    } = resolve_env(&parsed, ctx)?;

    let mut steps = Vec::new();

    let mkdir = format!("mkdir -p {}", shell_quote(&parent));
    let mkdir_step = if Path::new(&plan_file).is_absolute() {
        PlannedStep::command(format!("ensure plan directory {parent}"), mkdir)
    } else {
        PlannedStep::command_in(
            format!("ensure plan directory {parent}"),
            mkdir,
            parsed.dir.clone(),
        )
    };
    steps.push(mkdir_step);

    let mut init = format!("{} init -input=false", parsed.binary);
    for item in &parsed.backend_config {
        init.push_str(&format!(
            " {}",
            shell_quote(&format!("-backend-config={item}"))
        ));
    }
    steps.push(mark_secret(
        PlannedStep::command_in(
            format!("{} init ({})", parsed.binary, parsed.dir),
            init,
            parsed.dir.clone(),
        )
        .with_env(env_pairs.clone()),
        secret,
    ));

    if let Some(workspace) = &parsed.workspace {
        let command = format!(
            "{} workspace select -or-create {}",
            parsed.binary,
            shell_quote(workspace)
        );
        steps.push(mark_secret(
            PlannedStep::command_in(
                format!("{} workspace {workspace}", parsed.binary),
                command,
                parsed.dir.clone(),
            )
            .with_env(env_pairs.clone()),
            secret,
        ));
    }

    let mut plan = format!(
        "{} plan -input=false -lock-timeout={} -out={}",
        parsed.binary,
        shell_quote(&parsed.lock_timeout),
        shell_quote(&plan_file)
    );
    for path in &parsed.var_files {
        plan.push_str(&format!(" {}", shell_quote(&format!("-var-file={path}"))));
    }
    let mut plan_env = env_pairs.clone();
    let mut plan_secret = secret;
    let mut secret_var_index = 0usize;
    for (name, raw) in &parsed.vars {
        let value = expand_value(raw, ctx)?;
        if raw.contains("{secret:") {
            plan_secret = true;
            let env_key = next_secret_var_env(&plan_env, &mut secret_var_index);
            plan_env.push((env_key.clone(), value));
            // Pass the value through a non-serialized process env var so
            // Terraform still parses `-var=<name>=<value>` with its native
            // type-directed rules (string vs HCL map/list/object) and `-var`
            // precedence, without putting secret values into the plan string.
            plan.push_str(&format!(" \"-var={name}=${{{env_key}}}\""));
        } else {
            plan.push_str(&format!(
                " {}",
                shell_quote(&format!("-var={name}={value}"))
            ));
        }
    }
    for target in &parsed.targets {
        plan.push_str(&format!(" {}", shell_quote(&format!("-target={target}"))));
    }
    if let Some(n) = parsed.parallelism {
        plan.push_str(&format!(" -parallelism={n}"));
    }
    for arg in &parsed.extra_args {
        plan.push_str(&format!(" {}", shell_quote(arg)));
    }
    steps.push(mark_secret(
        PlannedStep::command_in(
            format!("{} plan ({})", parsed.binary, parsed.dir),
            plan,
            parsed.dir.clone(),
        )
        .with_env(plan_env),
        plan_secret,
    ));

    if !parsed.allow_destroy {
        steps.push(mark_secret(
            PlannedStep::terraform_guard(
                format!("{} destroy guard ({})", parsed.binary, parsed.dir),
                parsed.binary.clone(),
                plan_file.clone(),
                parsed.dir.clone(),
                env_pairs.clone(),
            ),
            secret,
        ));
    }

    let mut apply = format!(
        "{} apply -input=false -auto-approve -lock-timeout={}",
        parsed.binary,
        shell_quote(&parsed.lock_timeout),
    );
    for arg in &parsed.extra_args {
        apply.push_str(&format!(" {}", shell_quote(arg)));
    }
    apply.push_str(&format!(" {}", shell_quote(&plan_file)));
    steps.push(mark_secret(
        PlannedStep::command_in(
            format!("{} apply ({})", parsed.binary, parsed.dir),
            apply,
            parsed.dir.clone(),
        )
        .with_env(env_pairs.clone()),
        secret,
    ));

    // Apply has changed infrastructure even if exporting outputs later fails.
    steps.push(record_deploy_step(ctx));

    if let Some(template) = &parsed.outputs_file {
        let outputs_file = resolve_outputs_file(template, ctx)?;
        steps.push(mark_secret(
            PlannedStep::terraform_outputs(
                format!("{} outputs ({})", parsed.binary, outputs_file),
                parsed.binary.clone(),
                outputs_file,
                parsed.dir.clone(),
                env_pairs,
            ),
            secret,
        ));
    }

    Ok(steps)
}

/// Resource addresses whose plan actions include `delete`.
pub fn destroy_addresses(plan_json: &str) -> Result<Vec<String>> {
    let value: serde_json::Value =
        serde_json::from_str(plan_json).context("terraform: plan JSON is not valid JSON")?;
    let mut addresses = Vec::new();
    let Some(changes) = value.get("resource_changes").and_then(|v| v.as_array()) else {
        return Ok(addresses);
    };
    for change in changes {
        let Some(actions) = change.pointer("/change/actions").and_then(|v| v.as_array()) else {
            continue;
        };
        if actions
            .iter()
            .any(|action| action.as_str() == Some("delete"))
        {
            let address = change
                .get("address")
                .and_then(|v| v.as_str())
                .unwrap_or("<unknown>");
            addresses.push(address.to_string());
        }
    }
    Ok(addresses)
}

fn destroy_refusal(addresses: &[String]) -> String {
    let mut msg = String::from(
        "terraform: plan would destroy or replace resources, and allow_destroy is false:\n",
    );
    for address in addresses {
        msg.push_str("  - ");
        msg.push_str(address);
        msg.push('\n');
    }
    msg.push_str("Review the plan, or set allow_destroy: true if this is intended.");
    msg
}

fn run_terraform(
    binary: &str,
    args: &[&str],
    cwd: &str,
    env: &[(String, String)],
) -> Result<std::process::Output> {
    Command::new(binary)
        .args(args)
        .current_dir(cwd)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .with_context(|| format!("terraform: failed to run {binary}"))
}

fn print_scrubbed(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    for line in String::from_utf8_lossy(bytes).lines() {
        eprintln!("{}", scrub(line));
    }
}

/// Run `<binary> show -json <plan_file>` and refuse destroy/replace actions.
///
/// Returns `Ok(None)` when the plan is safe to apply, or `Ok(Some(reason))`
/// when the step should fail. Spawn errors stay `Err`.
pub fn run_destroy_guard(
    binary: &str,
    plan_file: &str,
    cwd: &str,
    env: &[(String, String)],
    _json_mode: bool,
) -> Result<Option<String>> {
    let output = run_terraform(binary, &["show", "-json", plan_file], cwd, env)?;
    if !output.status.success() {
        print_scrubbed(&output.stderr);
        return Ok(Some(format!(
            "{binary} show -json {plan_file} failed with {}",
            output.status
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let addresses = match destroy_addresses(&stdout) {
        Ok(addresses) => addresses,
        Err(err) => {
            return Ok(Some(scrub(&format!("{err:#}"))));
        }
    };
    if addresses.is_empty() {
        return Ok(None);
    }
    Ok(Some(destroy_refusal(&addresses)))
}

fn write_outputs_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "outputs.json".into());
    let tmp = path.with_file_name(format!(".{file_name}.tmp"));
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path).with_context(|| {
        let _ = fs::remove_file(&tmp);
        format!("terraform: could not write outputs file {}", path.display())
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Run `<binary> output -json` and write the JSON to `outputs_file`.
pub fn run_outputs_export(
    binary: &str,
    outputs_file: &str,
    cwd: &str,
    env: &[(String, String)],
    json_mode: bool,
) -> Result<Option<String>> {
    let output = run_terraform(binary, &["output", "-json"], cwd, env)?;
    if !output.status.success() {
        print_scrubbed(&output.stderr);
        return Ok(Some(format!(
            "{binary} output -json failed with {}",
            output.status
        )));
    }
    if serde_json::from_slice::<serde_json::Value>(&output.stdout).is_err() {
        return Ok(Some(format!("{binary} output -json did not return JSON")));
    }
    write_outputs_atomic(Path::new(outputs_file), &output.stdout)?;
    if !json_mode {
        println!("        wrote Terraform outputs to {outputs_file} (mode 600, contents hidden)");
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deployers::http_test_support::Context;
    use crate::deployers::StepKind;

    fn local_ctx() -> Context {
        Context::new()
    }

    fn command_of(step: &PlannedStep) -> (&str, Option<&str>) {
        match &step.kind {
            StepKind::Command { command, cwd, .. } => (command.as_str(), cwd.as_deref()),
            other => panic!("expected command, got {other:?}"),
        }
    }

    fn command_steps(steps: &[PlannedStep]) -> Vec<&PlannedStep> {
        steps
            .iter()
            .filter(|step| matches!(step.kind, StepKind::Command { .. }))
            .collect()
    }

    #[test]
    fn defaults_compile_init_plan_apply() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str("dir: infra/terraform\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        assert_eq!(steps.len(), 6, "{steps:?}");

        let (mkdir, _) = command_of(&steps[0]);
        assert!(mkdir.starts_with("mkdir -p "), "{mkdir}");
        assert!(mkdir.contains("fixture-work"), "{mkdir}");

        let (init, cwd) = command_of(&steps[1]);
        assert_eq!(cwd, Some("infra/terraform"));
        assert!(init.contains("terraform init -input=false"), "{init}");

        let (plan, cwd) = command_of(&steps[2]);
        assert_eq!(cwd, Some("infra/terraform"));
        assert!(plan.contains("terraform plan -input=false"), "{plan}");
        assert!(
            plan.contains("-lock-timeout='5m'") || plan.contains("-lock-timeout=5m"),
            "{plan}"
        );
        assert!(plan.contains("fixture-service-tfplan"), "{plan}");

        match &steps[3].kind {
            StepKind::TerraformGuard {
                binary,
                plan_file,
                cwd,
                ..
            } => {
                assert_eq!(binary, "terraform");
                assert_eq!(cwd, "infra/terraform");
                assert!(plan_file.contains("fixture-service-tfplan"), "{plan_file}");
            }
            other => panic!("expected destroy guard, got {other:?}"),
        }

        let (apply, cwd) = command_of(&steps[4]);
        assert_eq!(cwd, Some("infra/terraform"));
        assert!(
            apply.contains("terraform apply -input=false -auto-approve"),
            "{apply}"
        );
        assert!(apply.contains("fixture-service-tfplan"), "{apply}");

        let record = &steps[5];
        assert!(record.label.contains("record deploy"), "{record:?}");
        let state = record
            .release_state
            .as_ref()
            .expect("record step attaches ReleaseState");
        assert_eq!(state.history_path, "/fixture/.deliver/history.tsv");
        assert_eq!(state.app, "fixture");
        assert_eq!(state.live_path, None);
        assert_eq!(state.releases_dir, None);
        assert_eq!(state.previous_marker, None);
    }

    #[test]
    fn tofu_binary_is_used() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str("dir: infra\nbinary: tofu\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let commands = command_steps(&steps);
        let (init, _) = command_of(commands[1]);
        assert!(init.contains("tofu init -input=false"), "{init}");
        let (plan, _) = command_of(commands[2]);
        assert!(
            plan.starts_with("tofu plan") || plan.contains(" tofu plan"),
            "{plan}"
        );
    }

    #[test]
    fn workspace_select_or_create_is_inserted() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str("dir: infra\nworkspace: staging\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        assert_eq!(steps.len(), 7);
        let (ws, cwd) = command_of(&steps[2]);
        assert_eq!(cwd, Some("infra"));
        assert!(
            ws.contains("terraform workspace select -or-create 'staging'")
                || ws.contains("terraform workspace select -or-create staging"),
            "{ws}"
        );
    }

    #[test]
    fn var_files_are_passed_in_order() {
        let fixture = local_ctx();
        let cfg: Value =
            serde_yaml::from_str("dir: infra\nvar_files: [common.tfvars, prod.tfvars]\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let (plan, _) = command_of(&steps[2]);
        let first = plan
            .find("-var-file=common.tfvars")
            .or_else(|| plan.find("-var-file='common.tfvars'"));
        let second = plan
            .find("-var-file=prod.tfvars")
            .or_else(|| plan.find("-var-file='prod.tfvars'"));
        assert!(
            first.is_some() && second.is_some() && first < second,
            "{plan}"
        );
    }

    #[test]
    fn vars_expand_release_templates() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str(
            r#"
dir: infra
vars:
  app_version: "{version}"
  release_name: "{release}"
  deploy_id: "{deploy}"
  git_sha: "{sha}"
  scratch: "{work}"
"#,
        )
        .unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let (plan, _) = command_of(&steps[2]);
        assert!(
            plan.contains("app_version=1.0.0") || plan.contains("app_version='1.0.0'"),
            "{plan}"
        );
        assert!(
            plan.contains("release_name=1.0.0") || plan.contains("1.0.0"),
            "{plan}"
        );
        assert!(plan.contains("fixture-release"), "{plan}");
        assert!(plan.contains("0000000"), "{plan}");
        assert!(plan.contains("fixture-work"), "{plan}");
    }

    #[test]
    fn non_local_target_is_refused() {
        let mut fixture = local_ctx();
        fixture.ctx.target =
            serde_yaml::from_str("{host: box.example.test, user: deploy, dir: /srv/app}").unwrap();
        fixture.ctx.host = "box.example.test".into();
        let cfg: Value = serde_yaml::from_str("dir: infra\n").unwrap();
        let err = compile(&cfg, &fixture.ctx).unwrap_err().to_string();
        assert!(err.contains("method: local"), "{err}");
        assert!(err.contains("terraform"), "{err}");
    }

    #[test]
    fn dir_traversal_is_refused() {
        let fixture = local_ctx();
        for dir in ["../outside", "/abs/path", "infra/../../etc"] {
            let cfg: Value = serde_yaml::from_str(&format!("dir: {dir}\n")).unwrap();
            let err = compile(&cfg, &fixture.ctx).unwrap_err().to_string();
            assert!(
                err.contains("repo-relative") || err.contains(".."),
                "{dir}: {err}"
            );
        }
    }

    #[test]
    fn input_files_include_dir_var_files_and_backend_files() {
        let cfg: Value = serde_yaml::from_str(
            r#"
dir: infra
var_files: [prod.tfvars]
backend_config: [backend.hcl, "bucket=example-tfstate"]
"#,
        )
        .unwrap();
        assert_eq!(
            input_files(&cfg),
            vec![
                "infra".to_string(),
                "prod.tfvars".to_string(),
                "backend.hcl".to_string()
            ]
        );
    }

    #[test]
    fn quoted_paths_survive_spaces() {
        let fixture = local_ctx();
        let cfg: Value =
            serde_yaml::from_str("dir: infra/terraform\nplan_file: '{work}/my plan.tfplan'\n")
                .unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let (plan, _) = command_of(&steps[2]);
        assert!(
            plan.contains("'fixture-work/my plan.tfplan'") || plan.contains("my plan.tfplan"),
            "{plan}"
        );
        assert!(!plan.contains(";"), "{plan}");
    }

    #[test]
    fn extra_args_precede_plan_file_on_apply() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str(
            r#"
dir: infra
extra_args: [-compact-warnings, -no-color]
"#,
        )
        .unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let apply_step = steps
            .iter()
            .find(|step| step.label.contains("apply"))
            .expect("apply step");
        let (apply, _) = command_of(apply_step);
        let flag_pos = apply.find("-compact-warnings").expect("{apply}");
        let color_pos = apply.find("-no-color").expect("{apply}");
        let plan_pos = apply.find("fixture-service-tfplan").expect("{apply}");
        assert!(flag_pos < color_pos && color_pos < plan_pos, "{apply}");
    }

    #[test]
    fn secret_in_vars_uses_env_indirection_and_keeps_secret_out_of_command_and_json() {
        let mut fixture = local_ctx();
        std::fs::write(
            fixture.ctx.repo_root.join(".env.test"),
            concat!(
                "TF_API_TOKEN=super'secret-token-value\n",
                "TF_SHORT=ab12\n",
                "TF_MAP={token=\"dummy-value\"}\n",
                "TF_LIST=[\"alpha\",\"beta\"]\n",
                "TF_OBJ={host=\"db.internal\",port=5432}\n",
            ),
        )
        .unwrap();
        fixture.ctx.secrets = std::rc::Rc::new(crate::secrets::Resolver::new(
            vec![crate::secrets::resolve::Provider::File {
                path: ".env.test".into(),
            }],
            &fixture.ctx.repo_root,
        ));
        let cfg: Value = serde_yaml::from_str(
            r#"
dir: infra
env:
  DELIVER_TF_SECRET_VAR_0: user-provided
vars:
  api_token: "{secret:TF_API_TOKEN}"
  short_pin: "{secret:TF_SHORT}"
  credentials: "{secret:TF_MAP}"
  items: "{secret:TF_LIST}"
  endpoint: "{secret:TF_OBJ}"
  app_version: "{version}"
"#,
        )
        .unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        assert!(!steps[1].secret);
        assert!(
            steps
                .iter()
                .all(|step| !matches!(step.kind, StepKind::WriteFile { .. })),
            "secret vars should bind via -var env indirection, not JSON WriteFile"
        );
        let plan_step = steps
            .iter()
            .find(|step| step.label.contains("terraform plan"))
            .expect("plan step");
        assert!(plan_step.secret);
        let StepKind::Command {
            command: plan_cmd,
            env: plan_env,
            ..
        } = &plan_step.kind
        else {
            panic!("expected Command plan step");
        };
        assert!(
            plan_cmd.contains("\"-var=api_token=${DELIVER_TF_SECRET_VAR_1}\""),
            "{plan_cmd}"
        );
        assert!(
            plan_cmd.contains("\"-var=short_pin=${DELIVER_TF_SECRET_VAR_2}\""),
            "{plan_cmd}"
        );
        assert!(
            plan_cmd.contains("\"-var=credentials=${DELIVER_TF_SECRET_VAR_3}\""),
            "{plan_cmd}"
        );
        assert!(
            plan_cmd.contains("\"-var=items=${DELIVER_TF_SECRET_VAR_4}\""),
            "{plan_cmd}"
        );
        assert!(
            plan_cmd.contains("\"-var=endpoint=${DELIVER_TF_SECRET_VAR_5}\""),
            "{plan_cmd}"
        );
        assert!(plan_cmd.contains("app_version=1.0.0"), "{plan_cmd}");

        let secrets = [
            "super'secret-token-value",
            "ab12",
            "dummy-value",
            "alpha",
            "db.internal",
        ];
        for secret in secrets {
            assert!(!plan_cmd.contains(secret), "{secret} leaked in {plan_cmd}");
        }

        let env_map: std::collections::BTreeMap<&str, &str> = plan_env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            env_map.get("DELIVER_TF_SECRET_VAR_0"),
            Some(&"user-provided")
        );
        assert_eq!(
            env_map.get("DELIVER_TF_SECRET_VAR_1"),
            Some(&"super'secret-token-value")
        );
        assert_eq!(env_map.get("DELIVER_TF_SECRET_VAR_2"), Some(&"ab12"));
        assert_eq!(
            env_map.get("DELIVER_TF_SECRET_VAR_3"),
            Some(&"{token=\"dummy-value\"}")
        );
        assert_eq!(
            env_map.get("DELIVER_TF_SECRET_VAR_4"),
            Some(&"[\"alpha\",\"beta\"]")
        );
        assert_eq!(
            env_map.get("DELIVER_TF_SECRET_VAR_5"),
            Some(&"{host=\"db.internal\",port=5432}")
        );

        let json = serde_json::to_string_pretty(&steps).unwrap();
        for secret in secrets {
            assert!(!json.contains(secret), "{secret} leaked in {json}");
        }

        let apply = steps
            .iter()
            .find(|step| step.label.contains("apply"))
            .expect("apply step");
        assert!(!apply.secret);
        if let StepKind::Command { env, .. } = &apply.kind {
            assert!(
                !env.iter().any(|(k, _)| k == "DELIVER_TF_SECRET_VAR_1"),
                "apply should not inherit plan-only secret var bindings: {env:?}"
            );
        }
    }

    #[test]
    fn allow_destroy_skips_the_guard_step() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str("dir: infra\nallow_destroy: true\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        assert!(
            steps
                .iter()
                .all(|step| !matches!(step.kind, StepKind::TerraformGuard { .. })),
            "{steps:?}"
        );
        assert!(steps.iter().any(|step| step.label.contains("apply")));
    }

    #[test]
    fn outputs_file_adds_an_export_step() {
        let fixture = local_ctx();
        let cfg: Value =
            serde_yaml::from_str("dir: infra\noutputs_file: tf-outputs.json\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let outputs_step = steps
            .iter()
            .find(|step| matches!(step.kind, StepKind::TerraformOutputs { .. }))
            .expect("outputs export step");
        match &outputs_step.kind {
            StepKind::TerraformOutputs { outputs_file, .. } => {
                assert!(outputs_file.ends_with("tf-outputs.json"), "{outputs_file}");
            }
            other => panic!("expected outputs export, got {other:?}"),
        }
        let record_index = steps
            .iter()
            .position(|step| step.release_state.is_some())
            .expect("record deploy step");
        let outputs_index = steps
            .iter()
            .position(|step| matches!(step.kind, StepKind::TerraformOutputs { .. }))
            .unwrap();
        assert!(record_index < outputs_index);
    }

    #[test]
    fn destroy_addresses_lists_delete_and_replace() {
        let json = r#"{
          "resource_changes": [
            {"address": "null_resource.keep", "change": {"actions": ["create"]}},
            {"address": "null_resource.gone", "change": {"actions": ["delete"]}},
            {"address": "null_resource.replace", "change": {"actions": ["delete", "create"]}},
            {"address": "null_resource.rebuild", "change": {"actions": ["create", "delete"]}}
          ]
        }"#;
        assert_eq!(
            destroy_addresses(json).unwrap(),
            vec![
                "null_resource.gone".to_string(),
                "null_resource.replace".to_string(),
                "null_resource.rebuild".to_string()
            ]
        );
    }

    #[test]
    fn validate_fixture_loads_and_compiles() {
        let fixture = local_ctx();
        let text = r#"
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
      var_files: [prod.tfvars]
      vars:
        app_version: "{version}"
"#;
        let path = fixture.ctx.repo_root.join(".deliver.yml");
        std::fs::write(&path, text).unwrap();
        std::fs::create_dir_all(fixture.ctx.repo_root.join("infra/terraform")).unwrap();
        let config = crate::config::load(&path).expect("fixture loads");
        let service = &config.services["infra"];
        let steps = compile(&service.config, &fixture.ctx).unwrap();
        assert!(steps.len() >= 4);
        let schema: serde_json::Value = serde_json::from_str(crate::config::SCHEMA).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_str(text).unwrap();
        let json = serde_json::to_value(yaml).unwrap();
        let validator = jsonschema::draft7::new(&schema).unwrap();
        let errors: Vec<String> = validator
            .iter_errors(&json)
            .map(|e| format!("{e} at {}", e.instance_path()))
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }
}
