//! Visitor maintenance is independent of release state and rollback.
use crate::config::{Config, Target};
use crate::deployers::nginx_vhost::with_nginx_lock;
use crate::remote::{capture, nonce, shell_quote as q, stream};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Action {
    On,
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub health_path: String,
    #[serde(default)]
    pub page: Option<String>,
    #[serde(default = "retry_default")]
    pub retry_after: u32,
}

fn retry_default() -> u32 {
    120
}

pub fn settings(cfg: &serde_yaml::Value) -> Result<Option<Settings>> {
    let Some(raw) = cfg.get("maintenance") else {
        return Ok(None);
    };
    let settings: Settings = serde_yaml::from_value(raw.clone())?;
    if !settings.health_path.starts_with('/')
        || settings.health_path == "/"
        || !settings
            .health_path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/_.-".contains(c))
        || settings.retry_after == 0
    {
        bail!("maintenance needs a health_path such as /health and a positive retry_after");
    }
    if cfg
        .get("strategy")
        .and_then(|v| v.as_str())
        .unwrap_or("managed")
        != "managed"
    {
        bail!("maintenance requires managed nginx-vhost");
    }
    Ok(Some(settings))
}

pub fn flag(conf: &str) -> String {
    format!("{conf}.deliver-maintenance")
}

pub fn page(settings: &Settings, root: &Path) -> Result<String> {
    let page = match &settings.page {
        Some(path) => std::fs::read_to_string(root.join(path)).context("cannot read maintenance HTML file")?,
        None => "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Back shortly</title><h1>Back shortly</h1><p>We are updating this site. Please try again shortly.</p></html>\n".into(),
    };
    anyhow::ensure!(
        page.len() <= 65536 && !page.contains('\0'),
        "maintenance HTML must be UTF-8, at most 64 KiB, without NUL bytes"
    );
    Ok(page)
}

/// Parse nginx tokens without treating quoted braces or comments as blocks.
/// Only top-level server blocks are changed; upstream and map blocks stay intact.
pub fn inject(text: &str, conf: &str, settings: &Settings, page: &str) -> Result<String> {
    let mut cleaned = text.to_string();
    let begin = "\n    # deliver maintenance gate\n";
    let finish = "    # end deliver maintenance gate\n";
    while let Some(start) = cleaned.find(begin) {
        let end = cleaned[start..]
            .find(finish)
            .context("incomplete deliver maintenance gate; restore the vhost before retrying")?
            + start
            + finish.len();
        cleaned.replace_range(start..end, "");
    }
    let text = cleaned.as_str();
    if text.contains("$deliver_maintenance") || text.contains("@deliver_maintenance") {
        bail!("nginx config uses reserved deliver_maintenance name");
    }
    let mut positions = Vec::new();
    let mut depth = 0i32;
    let mut token = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;
    for (i, c) in text.char_indices() {
        if comment {
            if c == '\n' {
                comment = false;
            }
            continue;
        }
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if let Some(end) = quote {
            if c == end {
                quote = None;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            continue;
        }
        if c == '#' {
            comment = true;
            continue;
        }
        match c {
            '{' => {
                if depth == 0 && token == "server" {
                    positions.push(i + 1);
                }
                depth += 1;
                token.clear();
            }
            '}' => {
                depth -= 1;
                token.clear();
            }
            ';' => token.clear(),
            c if c.is_whitespace() => {}
            _ => token.push(c),
        }
        if depth < 0 {
            bail!("unbalanced nginx config");
        }
    }
    if quote.is_some() || depth != 0 || positions.is_empty() {
        bail!("maintenance needs complete top-level nginx server blocks");
    }
    // All values are constrained or quoted for nginx, independently of shell quoting.
    // geo values are literal strings, while `set` and `return` expand dollar
    // variables even inside quoted values. A per-vhost literal preserves HTML,
    // scripts and CSS containing dollar signs without interpreting them.
    let hash = format!("{:x}", Sha256::digest(conf.as_bytes()));
    let dollar = format!("$deliver_maintenance_dollar_{}", &hash[..12]);
    let nginx_quote = |s: &str| {
        format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('$', &format!("${{{}}}", &dollar[1..]))
                .replace('\n', "\\n")
                .replace('\r', "\\r")
                .replace('\t', "\\t")
        )
    };
    // nginx limits one config token to 4 KiB. Split the optional page into
    // quoted chunks, then return their joined value for every request method.
    let mut body = String::new();
    let mut vars = String::new();
    let mut start = 0;
    for index in 0.. {
        let mut end = (start + 1024).min(page.len());
        while !page.is_char_boundary(end) {
            end -= 1;
        }
        let var = format!("$deliver_maintenance_{index}");
        body.push_str(&format!(
            "        set {var} {};\n",
            nginx_quote(&page[start..end])
        ));
        vars.push_str(&var);
        start = end;
        if end == page.len() {
            break;
        }
    }
    let gate = format!("\n    # deliver maintenance gate\n    open_file_cache off;\n    set $deliver_maintenance 0;\n    if (-f {}) {{ set $deliver_maintenance 1; }}\n    if ($uri = {}) {{ set $deliver_maintenance 0; }}\n    if ($deliver_maintenance = 1) {{ return 599; }}\n    error_page 599 =503 @deliver_maintenance;\n    location @deliver_maintenance {{\n{body}        default_type text/html;\n        add_header Retry-After {} always;\n        add_header Cache-Control \"no-store\" always;\n        return 503 \"{vars}\";\n    }}\n    # end deliver maintenance gate\n", nginx_quote(&flag(conf)), nginx_quote(&settings.health_path), settings.retry_after);
    let mut out = text.to_string();
    for pos in positions.into_iter().rev() {
        out.insert_str(pos, &gate);
    }
    Ok(format!("\n    # deliver maintenance gate\ngeo {dollar} {{ default \"$\"; }}\n    # end deliver maintenance gate\n{out}"))
}

#[derive(Clone)]
pub struct Site {
    pub service: String,
    pub target_name: String,
    pub target: Target,
    pub host: String,
    pub conf: String,
    pub settings: Settings,
}

pub fn sites(config: &Config, names: &[String]) -> Result<Vec<Site>> {
    let mut result = Vec::new();
    for name in names {
        let svc = config
            .services
            .get(name)
            .with_context(|| format!("unknown maintenance service '{name}'"))?;
        if !matches!(svc.deployer.as_str(), "nginx-vhost" | "nginx_vhost") {
            bail!("maintenance service '{name}' must use nginx-vhost");
        }
        let settings = settings(&svc.config)?.with_context(|| {
            format!("nginx service '{name}' needs config.maintenance.health_path")
        })?;
        let (target_name, target) = config.target_for(svc)?;
        for conf in crate::deployers::nginx_vhost::maintenance_confs(&svc.config)? {
            for host in target.hosts() {
                result.push(Site {
                    service: name.clone(),
                    target_name: target_name.clone(),
                    target: target.clone(),
                    host: host.clone(),
                    conf: conf.clone(),
                    settings: settings.clone(),
                });
            }
        }
    }
    Ok(result)
}

pub fn automatic(config: &Config, selected: &[String]) -> Result<Vec<Site>> {
    let mut names = Vec::new();
    for name in crate::plan::selected(config, selected)? {
        let svc = &config.services[&name];
        if let Some(ingress) = &svc.maintenance {
            let covered = sites(config, std::slice::from_ref(ingress))?;
            let (target_name, _) = config.target_for(svc)?;
            if covered.iter().any(|s| s.target_name != target_name) {
                bail!(
                    "service '{name}' and its maintenance nginx service must use the same target"
                );
            }
            if svc.verify.is_empty() {
                bail!("service '{name}': automatic maintenance requires verify checks");
            }
            if !names.contains(ingress) {
                names.push(ingress.clone());
            }
        }
    }
    sites(config, &names)
}

pub fn configured(config: &Config) -> Vec<String> {
    config
        .services
        .iter()
        .filter(|(_, s)| {
            matches!(s.deployer.as_str(), "nginx-vhost" | "nginx_vhost")
                && s.config.get("maintenance").is_some()
        })
        .map(|(n, _)| n.clone())
        .collect()
}

pub fn recovery(site: &Site, config_path: &Path) -> String {
    format!(
        "deliver maintenance off --service {} --target {} --config {}",
        q(&site.service),
        q(&site.target_name),
        q(&config_path.to_string_lossy())
    )
}

pub fn toggle(site: &Site, root: &Path, config_path: &Path, action: Action) -> Result<()> {
    let sudo = if site.target.uses_sudo() { "sudo " } else { "" };
    let marker = q(&flag(&site.conf));
    if matches!(action, Action::Off) {
        if !stream(
            &site.target,
            &site.host,
            &format!(
                "exec 1>&2; {}",
                with_nginx_lock(
                    &format!("set -e; {sudo}rm -f {marker}; echo 'maintenance off'"),
                    sudo,
                    "maintenance off",
                )
            ),
        )? {
            bail!("could not turn maintenance off");
        }
        return Ok(());
    }
    let end = nonce();
    let current = capture(
        &site.target,
        &site.host,
        &format!("{sudo}cat {} && printf '%s' {}", q(&site.conf), q(&end)),
    )?;
    let current = current
        .strip_suffix(&end)
        .context("cannot read installed nginx vhost; deploy the nginx service first")?;
    let page = page(&site.settings, root)?;
    let updated = inject(current, &site.conf, &site.settings, &page)?;
    let conf = q(&site.conf);
    // Compare under the host lock, so a deploy between read and write cannot be overwritten.
    // The marker remains on if validation/reload fails: the caller gets the recovery command.
    let next = q(&format!("{}.deliver-next", site.conf));
    let script = format!(
        "set -e; printf '%s' {} | {sudo}cmp -s - {conf} || {{ echo 'vhost changed; retry maintenance on' >&2; exit 1; }}; \
         WAS_ON=0; if {sudo}test -f {marker}; then WAS_ON=1; fi; \
         {sudo}cp -p {conf} {next}; printf '%s' {} | {sudo}tee {next} >/dev/null; {sudo}mv -f {next} {conf}; \
         if ! {sudo}nginx -t; then {sudo}cp -p {conf} {next}; printf '%s' {} | {sudo}tee {next} >/dev/null; {sudo}mv -f {next} {conf}; exit 1; fi; \
         {sudo}touch {marker}; \
         if ! {sudo}systemctl reload nginx; then \
           {sudo}cp -p {conf} {next}; printf '%s' {} | {sudo}tee {next} >/dev/null; {sudo}mv -f {next} {conf}; \
           if [ $WAS_ON = 0 ]; then {sudo}rm -f {marker}; fi; \
           {sudo}nginx -t && {sudo}systemctl reload nginx; exit 1; \
         fi; echo 'maintenance on (503; health path stays live)'",
        q(current), q(&updated), q(current), q(current));
    if !stream(
        &site.target,
        &site.host,
        &format!(
            "exec 1>&2; {}",
            with_nginx_lock(&script, sudo, "maintenance on")
        ),
    )? {
        bail!(
            "maintenance on failed; check status, then {}",
            recovery(site, config_path)
        );
    }
    Ok(())
}

pub struct Cover {
    pub sites: Vec<Site>,
    pub config_path: PathBuf,
    pub armed: bool,
}
impl Drop for Cover {
    fn drop(&mut self) {
        if self.armed {
            for site in &self.sites {
                crate::ui::note(format!("maintenance remains on where enabled for {} on {}; check deliver status; remove it with: {}", site.service, site.host, recovery(site, &self.config_path)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            health_path: "/health".into(),
            page: None,
            retry_after: 120,
        }
    }

    #[test]
    fn injects_each_server_before_redirect_and_ignores_comments_and_quoted_braces() {
        let text = "# server { fake\nupstream app { server localhost:80; }\nserver { return 301 https://example.com; }\nserver\n{ location / { return 200 \"a } # {\"; } }\n";
        let out = inject(
            text,
            "/etc/nginx/sites-available/example.conf",
            &settings(),
            "Back shortly",
        )
        .unwrap();
        assert_eq!(out.matches("# deliver maintenance gate").count(), 3);
        assert!(out.find("return 503").unwrap() < out.find("return 301").unwrap());
        assert!(out.contains("if ($uri = \"/health\")"));
        assert!(out.contains("add_header Retry-After 120 always"));
        assert_eq!(
            inject(
                &out,
                "/etc/nginx/sites-available/example.conf",
                &settings(),
                "Back shortly"
            )
            .unwrap(),
            out
        );
    }

    #[test]
    fn rejects_unsafe_settings_and_incomplete_configs() {
        for path in [
            "/",
            "health",
            "/health; return 200",
            "/health?x",
            "/health\n",
        ] {
            let cfg = serde_yaml::from_str(&format!(
                "maintenance: {{health_path: {}}}",
                serde_json::to_string(path).unwrap()
            ))
            .unwrap();
            assert!(super::settings(&cfg).is_err());
        }
        for text in [
            "upstream a { server localhost; }",
            "server {",
            "server { return 200 'oops; }",
            "server { set $deliver_maintenance 1; }",
        ] {
            assert!(inject(text, "/tmp/site", &settings(), "Back shortly").is_err());
        }
    }

    #[test]
    fn automatic_requires_nginx_same_target_and_verify() {
        let raw = "version: 1\napp: demo\ndefaults: {target: box}\ntargets: {box: {hosts: [example.com], dir: /srv/demo}}\nservices:\n  web:\n    deployer: commands\n    maintenance: ingress\n    config: {steps: [{command: 'true'}]}\n    verify: [{remote_command: 'true'}]\n  ingress:\n    deployer: nginx-vhost\n    config: {conf: nginx/site.conf, maintenance: {health_path: /health}}\n";
        let mut cfg: Config = serde_yaml::from_str(raw).unwrap();
        let sites = automatic(&cfg, &["web".into()]).unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].service, "ingress");
        cfg.services.get_mut("web").unwrap().verify.clear();
        assert!(automatic(&cfg, &["web".into()]).is_err());
        cfg.services.get_mut("web").unwrap().maintenance = Some("web".into());
        assert!(automatic(&cfg, &["web".into()]).is_err());
    }
}
