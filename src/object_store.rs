//! S3-compatible object-storage publishing (AWS S3, Cloudflare R2, Spaces, MinIO).
//!
//! Shared across deployers (`files`, `hugo`, `macos-app`) so every service uses
//! one `s3:` config shape, one secret-redaction path, and one set of CLI guards.

use crate::deployers::{PlanContext, PlannedStep};
use crate::remote::shell_quote;
use anyhow::{bail, Context, Result};
use serde_yaml::Value;

/// Parsed `s3:` destination config, ready to emit secret-safe `PlannedStep`s.
pub struct S3Config {
    pub bucket: String,
    pub prefix: String,
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub cache_control: Option<String>,
    pub delete: bool,
    pub archive_prefix: Option<String>,
    pub env: Vec<(String, String)>,
    pub secret: bool,
}

/// One local file to upload into an S3 bucket.
pub struct UploadItem {
    pub local_path: String,
    pub dest_name: String,
    pub cache_control: Option<String>,
    pub attachment: bool,
}

impl S3Config {
    /// Parse an `s3:` YAML mapping. `build` is passed when the caller supports
    /// `{build}` placeholders (e.g. `macos-app`).
    pub fn parse(s3: &Value, ctx: &PlanContext, build: Option<&str>, owner: &str) -> Result<Self> {
        if !s3.is_mapping() {
            bail!("{owner}: s3 must be a mapping");
        }
        let get_str = |key: &str| -> Result<Option<String>> {
            let Some(v) = s3.get(key) else {
                return Ok(None);
            };
            let s = v
                .as_str()
                .with_context(|| format!("{owner}: s3.{key} must be a string"))?;
            Ok(Some(s.to_string()))
        };

        let bucket_raw =
            get_str("bucket")?.with_context(|| format!("{owner}: s3.bucket is required"))?;
        let (bucket, bucket_secret) = expand_secret_value(&bucket_raw, ctx, build, owner)?;
        if bucket.trim().is_empty() || bucket.contains('/') {
            bail!("{owner}: s3.bucket must be a non-empty bucket name without '/'");
        }

        let prefix_raw = get_str("prefix")?.unwrap_or_default();
        let (prefix_expanded, prefix_secret) = expand_secret_value(&prefix_raw, ctx, build, owner)?;
        let prefix = clean_prefix(&prefix_expanded, owner)?;

        let (endpoint, endpoint_secret) = match get_str("endpoint")? {
            Some(raw) if !raw.trim().is_empty() => {
                let (v, s) = expand_secret_value(&raw, ctx, build, owner)?;
                (Some(v), s)
            }
            _ => (None, false),
        };

        let region = match get_str("region")? {
            Some(raw) if !raw.trim().is_empty() => Some(expand_templates(&raw, ctx, build)),
            _ => endpoint.as_ref().map(|_| "auto".to_string()),
        };

        let cache_control = get_str("cache_control")?.filter(|s| !s.trim().is_empty());
        let delete = s3.get("delete").and_then(|v| v.as_bool()).unwrap_or(false);

        let (archive_prefix, archive_secret) = match get_str("archive_prefix")? {
            Some(raw) if !raw.trim().is_empty() => {
                let (expanded, archive_secret) = expand_secret_value(&raw, ctx, build, owner)?;
                let cleaned = clean_prefix(&expanded, owner)?;
                ((!cleaned.is_empty()).then_some(cleaned), archive_secret)
            }
            _ => (None, false),
        };

        let mut env = Vec::new();
        let mut secret = bucket_secret || prefix_secret || endpoint_secret || archive_secret;

        if let Some(raw) = get_str("access_key_id")? {
            let (val, is_sec) = expand_secret_value(&raw, ctx, build, owner)?;
            secret |= is_sec;
            if !val.is_empty() {
                env.push(("AWS_ACCESS_KEY_ID".to_string(), val));
            }
        }
        if let Some(raw) = get_str("secret_access_key")? {
            let (val, is_sec) = expand_secret_value(&raw, ctx, build, owner)?;
            secret |= is_sec;
            if !val.is_empty() {
                env.push(("AWS_SECRET_ACCESS_KEY".to_string(), val));
            }
        }
        if let Some(ref reg) = region {
            env.push(("AWS_DEFAULT_REGION".to_string(), reg.clone()));
        }
        if endpoint.is_some() {
            // AWS CLI v2 >= 2.23 defaults to CRC64NVME checksums that
            // S3-compatible stores like Cloudflare R2 reject on multipart uploads.
            env.push((
                "AWS_REQUEST_CHECKSUM_CALCULATION".to_string(),
                "when_required".to_string(),
            ));
            env.push((
                "AWS_RESPONSE_CHECKSUM_VALIDATION".to_string(),
                "when_required".to_string(),
            ));
        }

        Ok(Self {
            bucket,
            prefix,
            endpoint,
            region,
            cache_control,
            delete,
            archive_prefix,
            env,
            secret,
        })
    }

    /// Display URI for a prefix under this bucket (`s3://bucket` or `s3://bucket/prefix`).
    pub fn dest_uri(&self, prefix: &str) -> String {
        if prefix.is_empty() {
            format!("s3://{}", self.bucket)
        } else {
            format!("s3://{}/{prefix}", self.bucket)
        }
    }

    pub fn key(&self, prefix: &str, name: &str) -> String {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        }
    }

    pub fn object_uri(&self, prefix: &str, name: &str) -> String {
        format!("s3://{}/{}", self.bucket, self.key(prefix, name))
    }

    fn endpoint_region_flags(&self) -> String {
        let mut flags = String::new();
        if let Some(ref ep) = self.endpoint {
            flags.push_str(&format!(" --endpoint-url {}", shell_quote(ep)));
        }
        if let Some(ref reg) = self.region {
            flags.push_str(&format!(" --region {}", shell_quote(reg)));
        }
        flags
    }

    /// `--endpoint-url` / `--region` flags for `aws` CLI invocations.
    pub fn aws_flags(&self) -> String {
        self.endpoint_region_flags()
    }
}

/// Attach this destination's credentials and secret flag to a local command step.
pub fn with_s3_auth(cfg: &S3Config, mut step: PlannedStep) -> PlannedStep {
    step = step.with_env(cfg.env.clone());
    if cfg.secret {
        step.secret = true;
    }
    step
}

/// Pre-build guard so missing `aws` CLI fails immediately rather than after a build.
pub fn aws_cli_guard(owner: &str) -> PlannedStep {
    PlannedStep::command(
        "guard: aws CLI is installed for S3 publish".to_string(),
        format!(
            "command -v aws >/dev/null 2>&1 || {{ echo '{owner}: s3 publishing requires the aws CLI on PATH' >&2; exit 1; }}"
        ),
    )
}

/// Upload an ordered list of local files into `s3://<bucket>/<prefix>/...`.
pub fn upload_files_step(
    cfg: &S3Config,
    label: String,
    prefix: &str,
    items: &[UploadItem],
) -> PlannedStep {
    let mut cmds = vec!["set -e".to_string()];
    let common = cfg.endpoint_region_flags();
    for item in items {
        let mut cmd = format!(
            "aws s3 cp {} {}{common} --content-type {}",
            shell_quote(&item.local_path),
            shell_quote(&cfg.object_uri(prefix, &item.dest_name)),
            shell_quote(content_type_for(&item.dest_name)),
        );
        if let Some(ref cc) = item.cache_control {
            cmd.push_str(&format!(" --cache-control {}", shell_quote(cc)));
        }
        if item.attachment {
            let filename = item.dest_name.rsplit('/').next().unwrap_or(&item.dest_name);
            cmd.push_str(&format!(
                " --content-disposition {}",
                shell_quote(&format!("attachment; filename=\"{filename}\""))
            ));
        }
        cmds.push(cmd);
    }
    let mut step = PlannedStep::command(label, cmds.join("; ")).with_env(cfg.env.clone());
    step.upload_lock = true;
    if cfg.secret {
        step.secret = true;
    }
    step
}

/// Sync a local directory directly to `s3://<bucket>/<prefix>` without tarballs or SSH.
pub fn sync_dir_step(cfg: &S3Config, local_dir: &str) -> PlannedStep {
    let dest = cfg.dest_uri(&cfg.prefix);
    let mut cmd = format!(
        "aws s3 sync {} {}{}",
        shell_quote(local_dir),
        shell_quote(&dest),
        cfg.endpoint_region_flags(),
    );
    if cfg.delete {
        cmd.push_str(" --delete");
    }
    if let Some(ref cc) = cfg.cache_control {
        cmd.push_str(&format!(" --cache-control {}", shell_quote(cc)));
    }
    let mut step =
        PlannedStep::command(format!("sync {local_dir} → {dest}"), cmd).with_env(cfg.env.clone());
    step.upload_lock = true;
    if cfg.secret {
        step.secret = true;
    }
    step
}

/// Verify a private object exists in S3 via `head-object`.
pub fn verify_object_step(cfg: &S3Config, label: String, prefix: &str, name: &str) -> PlannedStep {
    let cmd = format!(
        "aws s3api head-object --bucket {} --key {}{} >/dev/null",
        shell_quote(&cfg.bucket),
        shell_quote(&cfg.key(prefix, name)),
        cfg.endpoint_region_flags(),
    );
    let mut step = PlannedStep::command(label, cmd).with_env(cfg.env.clone());
    if cfg.secret {
        step.secret = true;
    }
    step
}

pub fn content_type_for(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".xml") {
        "application/xml; charset=utf-8"
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".sha256") || lower.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

pub fn is_attachment(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".dmg",
        ".pkg",
        ".zip",
        ".tar.gz",
        ".tgz",
        ".exe",
        ".msi",
        ".appimage",
        ".deb",
        ".rpm",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn clean_prefix(raw: &str, owner: &str) -> Result<String> {
    let trimmed = raw.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            bail!("{owner}: s3 prefix '{raw}' must not contain empty, '.' or '..' segments");
        }
    }
    Ok(trimmed.to_string())
}

fn expand_templates(template: &str, ctx: &PlanContext, build: Option<&str>) -> String {
    let out = template
        .replace("{version}", &ctx.version.marketing_version())
        .replace("{release}", &ctx.version.release_display())
        .replace("{sha}", &ctx.version.git.short_sha)
        .replace("{deploy}", &ctx.version.id)
        .replace("{work}", &ctx.work_dir());
    match build {
        Some(b) => out.replace("{build}", b),
        None => out,
    }
}

fn expand_secret_value(
    template: &str,
    ctx: &PlanContext,
    build: Option<&str>,
    owner: &str,
) -> Result<(String, bool)> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut had_secret = false;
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
        had_secret = true;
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
                    "{owner}: {{secret:{name}}} needs secret '{name}', which no provider has ({})",
                    ctx.resolver().describe()
                ))
            })?;
        out.push_str(&rest[..start]);
        out.push_str(&value);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok((expand_templates(&out, ctx, build), had_secret))
}
