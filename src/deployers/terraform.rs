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
//! ```

use super::{cfg_bool, cfg_str, PlanContext, PlannedStep};
use crate::remote::shell_quote;
use anyhow::{bail, Context, Result};
use serde_yaml::Value;
use std::path::{Component, Path};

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

fn optional_repo_path(cfg: &Value, key: &str) -> Result<Option<String>> {
    match cfg_str(cfg, key) {
        Some(path) => Ok(Some(repo_relative(&path, key)?)),
        None if cfg.get(key).is_some() => bail!("terraform: `{key}` must be a string"),
        None => Ok(None),
    }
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

    let outputs_file = optional_repo_path(cfg, "outputs_file")?;

    let extra_args = string_list(cfg, "extra_args")?;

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
    })
}

/// Repo files this deployer reads: the Terraform root, var files, and
/// file-like backend config entries (those without `=`).
///
/// Preflight will call this in a later change; keep it exported now so that
/// wiring does not have to rediscover the paths.
#[allow(dead_code)]
pub fn input_files(cfg: &Value) -> Vec<String> {
    let mut files = Vec::new();
    if let Some(dir) = cfg_str(cfg, "dir") {
        files.push(dir);
    }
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
    files
}

fn env_prefix(parsed: &TerraformConfig, ctx: &PlanContext) -> Result<(String, bool)> {
    let mut prefix = String::new();
    let mut secret = false;
    for (name, raw) in &parsed.env {
        if raw.contains("{secret:") {
            secret = true;
        }
        let value = expand_value(raw, ctx)?;
        prefix.push_str(&format!("export {name}={}; ", shell_quote(&value)));
    }
    Ok((prefix, secret))
}

fn plan_parent(plan_file: &str) -> String {
    Path::new(plan_file)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".into())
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
    // Keep the parsed flag so later PRs can refuse destroy plans.
    let _ = parsed.allow_destroy;
    let _ = &parsed.outputs_file;

    let plan_file = expand(&parsed.plan_file, ctx).replace("{service}", &ctx.service);
    if plan_file.split(['/', '\\']).any(|part| part == "..") {
        bail!("terraform: `plan_file` must not contain '..'");
    }
    let parent = plan_parent(&plan_file);
    let (env, secret) = env_prefix(&parsed, ctx)?;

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

    let mut init = format!("{env}{} init -input=false", parsed.binary);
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
        ),
        secret,
    ));

    if let Some(workspace) = &parsed.workspace {
        let command = format!(
            "{env}{} workspace select -or-create {}",
            parsed.binary,
            shell_quote(workspace)
        );
        steps.push(mark_secret(
            PlannedStep::command_in(
                format!("{} workspace {workspace}", parsed.binary),
                command,
                parsed.dir.clone(),
            ),
            secret,
        ));
    }

    let mut plan = format!(
        "{env}{} plan -input=false -lock-timeout={} -out={}",
        parsed.binary,
        shell_quote(&parsed.lock_timeout),
        shell_quote(&plan_file)
    );
    for path in &parsed.var_files {
        plan.push_str(&format!(" {}", shell_quote(&format!("-var-file={path}"))));
    }
    let mut plan_secret = secret;
    for (name, raw) in &parsed.vars {
        if raw.contains("{secret:") {
            plan_secret = true;
        }
        let value = expand_value(raw, ctx)?;
        plan.push_str(&format!(
            " {}",
            shell_quote(&format!("-var={name}={value}"))
        ));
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
        ),
        plan_secret,
    ));

    let mut apply = format!(
        "{env}{} apply -input=false -auto-approve -lock-timeout={}",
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
        ),
        secret,
    ));

    Ok(steps)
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
            StepKind::Command { command, cwd } => (command.as_str(), cwd.as_deref()),
            other => panic!("expected command, got {other:?}"),
        }
    }

    #[test]
    fn defaults_compile_init_plan_apply() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str("dir: infra/terraform\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        assert_eq!(steps.len(), 4, "{steps:?}");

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

        let (apply, cwd) = command_of(&steps[3]);
        assert_eq!(cwd, Some("infra/terraform"));
        assert!(
            apply.contains("terraform apply -input=false -auto-approve"),
            "{apply}"
        );
        assert!(apply.contains("fixture-service-tfplan"), "{apply}");
    }

    #[test]
    fn tofu_binary_is_used() {
        let fixture = local_ctx();
        let cfg: Value = serde_yaml::from_str("dir: infra\nbinary: tofu\n").unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        let (init, _) = command_of(&steps[1]);
        assert!(init.contains("tofu init -input=false"), "{init}");
        let (plan, _) = command_of(&steps[2]);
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
        assert_eq!(steps.len(), 5);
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
        let (apply, _) = command_of(&steps[3]);
        let flag_pos = apply.find("-compact-warnings").expect("{apply}");
        let color_pos = apply.find("-no-color").expect("{apply}");
        let plan_pos = apply.find("fixture-service-tfplan").expect("{apply}");
        assert!(flag_pos < color_pos && color_pos < plan_pos, "{apply}");
    }

    #[test]
    fn secret_in_vars_marks_plan_step_secret_without_leaking_label() {
        let mut fixture = local_ctx();
        std::fs::write(
            fixture.ctx.repo_root.join(".env.test"),
            "TF_API_TOKEN=super-secret-token-value\n",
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
vars:
  api_token: "{secret:TF_API_TOKEN}"
"#,
        )
        .unwrap();
        let steps = compile(&cfg, &fixture.ctx).unwrap();
        assert!(!steps[1].secret);
        assert!(steps[2].secret);
        assert!(!steps[2].label.contains("super-secret-token-value"));
        assert!(!steps[3].secret);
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
