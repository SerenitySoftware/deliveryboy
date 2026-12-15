//! `nginx_vhost` — install/refresh one or many vhosts, provisioning TLS as needed.
//!
//! Config shape (single vhost):
//! ```yaml
//! config:
//!   conf: nginx/site.conf          # ssl: true and provider: certbot by default
//! ```
//!
//! Multiple vhosts, each with its own domains:
//! ```yaml
//! config:
//!   provider: certbot              # default; `none` disables cert provisioning
//!   certbot: {webroot: /var/universal/letsencrypt, email: ops@example.com}
//!   vhosts:
//!     - conf: nginx/site.conf
//!     - conf: nginx/api.conf
//!       domains: [api.example.com] # override what the conf declares
//!       cert_name: api.example.com
//!     - conf: nginx/internal.conf
//!       ssl: false                 # opt this one out of certs
//! ```
//!
//! `managed` (the default strategy) owns the whole problem, so a repo needs no
//! bootstrap script:
//!
//!   1. Parse each vhost *per `server { }` block*, pairing every referenced
//!      certificate with the domains that actually use it (a conf can reference
//!      several; conflating them would check the wrong path and re-issue the
//!      wrong cert).
//!   2. For each cert missing on the target, break certbot's chicken-and-egg —
//!      an HTTPS vhost can't pass `nginx -t` without a cert, and certbot can't
//!      issue one without nginx serving the HTTP-01 challenge. So: temporary
//!      HTTP-only ACME vhost → reload → issue → remove. Skipped once the cert
//!      exists, so it's a no-op on later deploys. Certs shared by several vhosts
//!      are provisioned once.
//!   3. Install each vhost *staged*: back up, copy, symlink, `nginx -t`, reload —
//!      **restoring the backup if either fails**, so a bad config can't leave
//!      nginx broken (it's a shared host).
//!
//! `script` remains for repos that genuinely want to own the lifecycle.
//!
//! Vhosts are reinstalled on *every* deploy on purpose: otherwise edits to
//! `*.conf` silently never reach the server.
//!
//! A vhost that needs a value it can't hold in git — a CSP origin, a shared
//! header token — gets it at install time:
//!
//! ```yaml
//! config:
//!   conf: nginx/site.conf
//!   render:
//!     __SENTRY_CONNECT_ORIGIN__: "{origin:SENTRY_DSN}"
//!   snippets:
//!     - path: /etc/nginx/snippets/admin-access.conf
//!       mode: "0600"
//!       content: 'proxy_set_header X-Admin-Access "{secret:ADMIN_TOKEN}";'
//! ```

use super::{cfg_bool, cfg_str, IngressState, LogSource, PlanContext, PlannedStep};
use crate::remote::shell_quote;
use anyhow::{bail, Context, Result};
use serde_yaml::Value;
use std::path::Path;

/// The scheme-host-port of a URL-shaped secret, and nothing else.
///
/// A Sentry DSN carries its public key in the userinfo. A CSP `connect-src` only
/// needs the origin, and every visitor can read that header — so publishing the
/// whole DSN there would leak the key to anyone who views source.
fn origin_of(url: &str, name: &str) -> Result<String> {
    if url.is_empty() {
        return Ok(String::new());
    }
    if url.chars().any(|c| (c as u32) < 32 || c as u32 == 127) {
        bail!("nginx-vhost: {name} contains a control character");
    }
    let (scheme, rest) = url
        .split_once("://")
        .with_context(|| format!("nginx-vhost: {name} is not a URL, so it has no origin"))?;
    if scheme != "https" {
        bail!("nginx-vhost: {name} must be https to be used as an origin (got '{scheme}')");
    }
    // Drop userinfo (the part an origin must never carry), then path/query.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, Some(p)),
        _ => (hostport, None),
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        bail!("nginx-vhost: {name} has an invalid hostname");
    }
    Ok(match port {
        Some(p) => format!("https://{host}:{p}"),
        None => format!("https://{host}"),
    })
}

/// Expand `{secret:NAME}` and `{origin:NAME}` against the resolver.
fn expand_secrets(template: &str, ctx: &PlanContext) -> Result<String> {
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
        if kind != "secret" && kind != "origin" {
            out.push_str(&rest[..=end]);
            rest = &rest[end + 1..];
            continue;
        }
        let value = ctx
            .resolver()
            .get(name)
            .map(|f| f.value)
            .or_else(|| {
                // Optional-and-absent is a legitimate empty value, not a failure.
                ctx.resolver()
                    .definition(name)
                    .filter(|d| !d.required)
                    .map(|_| String::new())
            })
            .ok_or_else(|| {
                crate::secrets::Unresolved(format!(
                    "nginx-vhost: {{{kind}:{name}}} needs secret '{name}', which no provider has ({})",
                    ctx.resolver().describe()
                ))
            })?;
        out.push_str(&rest[..start]);
        out.push_str(&if kind == "origin" {
            origin_of(&value, name)?
        } else {
            value
        });
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A certificate a vhost depends on, with the domains of the server block(s)
/// that use it.
#[derive(Debug, Clone, PartialEq)]
pub struct CertNeed {
    pub cert_name: String,
    pub domains: Vec<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct VhostFacts {
    /// Every domain mentioned by any server block.
    pub domains: Vec<String>,
    /// One entry per distinct certificate referenced.
    pub certs: Vec<CertNeed>,
    /// File destinations in this conf, including defaults for omitted log directives.
    pub log_paths: Vec<String>,
    pub nginx_log_default: bool,
}

/// One vhost to install, after config is resolved.
#[derive(Debug, Clone)]
struct VhostSpec {
    conf: String,
    site_name: String,
    ssl: bool,
    domains: Option<Vec<String>>,
    cert_name: Option<String>,
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

/// Parse a vhost, tracking `server { }` blocks so each certificate is paired
/// with the domains that actually use it.
pub fn parse_vhost(text: &str) -> VhostFacts {
    let mut facts = VhostFacts::default();
    let mut depth: i32 = 0;
    let mut in_server = false;
    let mut block_domains: Vec<String> = Vec::new();
    let mut block_cert: Option<String> = None;
    let mut access_log = false;
    let mut error_log = false;

    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim().to_string();
        if line.is_empty() {
            continue;
        }

        if depth == 0 && line.starts_with("server") && line.contains('{') {
            in_server = true;
            block_domains.clear();
            block_cert = None;
            access_log = false;
            error_log = false;
        }

        if in_server {
            // A destination is the first argument; later tokens name a format,
            // level or buffer settings. An explicit non-file destination also
            // suppresses the corresponding default.
            let mut directive_depth = depth;
            for part in line.split_inclusive([';', '{', '}']) {
                let directive = part.trim_end_matches([';', '{', '}']).trim();
                let mut tokens = directive.splitn(2, char::is_whitespace);
                let seen = match tokens.next() {
                    Some("access_log") => Some(&mut access_log),
                    Some("error_log") => Some(&mut error_log),
                    _ => None,
                };
                if let Some(seen) = seen {
                    // A location-level override does not suppress the server’s
                    // inherited destination for requests outside that location.
                    if directive_depth == 1 {
                        *seen = true;
                    }
                    if let Some(rest) = tokens.next() {
                        let rest = rest.trim_start();
                        let path = if let Some(quote) =
                            rest.chars().next().filter(|c| *c == '"' || *c == '\'')
                        {
                            rest[1..].split(quote).next().unwrap_or("")
                        } else {
                            rest.split_whitespace().next().unwrap_or("")
                        };
                        if path != "off"
                            && path != "stderr"
                            && !path.starts_with("syslog:")
                            && !path.starts_with("memory:")
                        {
                            push_unique(&mut facts.log_paths, path);
                        }
                    }
                }
                if part.ends_with('{') {
                    directive_depth += 1;
                }
                if part.ends_with('}') {
                    directive_depth -= 1;
                }
            }
            if let Some(rest) = line.strip_prefix("server_name") {
                for token in rest.trim_end_matches(';').split_whitespace() {
                    let d = token.trim().trim_end_matches(';');
                    // `_` is nginx's catch-all; wildcards can't use HTTP-01.
                    if d == "_" || d.starts_with('*') {
                        continue;
                    }
                    push_unique(&mut block_domains, d);
                    push_unique(&mut facts.domains, d);
                }
            }
            if line.starts_with("ssl_certificate") {
                if let Some(idx) = line.find("/live/") {
                    let tail = &line[idx + "/live/".len()..];
                    if let Some((name, _)) = tail.split_once('/') {
                        block_cert = Some(name.to_string());
                    }
                }
            }
        }

        depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;

        if in_server && depth <= 0 {
            for (seen, path) in [
                (access_log, "/var/log/nginx/access.log"),
                (error_log, "/var/log/nginx/error.log"),
            ] {
                if !seen {
                    push_unique(&mut facts.log_paths, path);
                    facts.nginx_log_default = true;
                }
            }
            if let Some(cert) = block_cert.take() {
                match facts.certs.iter_mut().find(|c| c.cert_name == cert) {
                    Some(existing) => {
                        for d in &block_domains {
                            push_unique(&mut existing.domains, d);
                        }
                    }
                    None => facts.certs.push(CertNeed {
                        cert_name: cert,
                        domains: block_domains.clone(),
                    }),
                }
            }
            in_server = false;
            depth = 0;
        }
    }
    facts
}

fn shell_lines(lines: &[String]) -> String {
    // printf keeps this safe to pass as a single ssh argument (no heredocs).
    let args = lines
        .iter()
        .map(|l| format!("'{}'", l.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ");
    format!("printf '%s\\n' {args}")
}

/// The directory a conf lives in, relative to the repo — which is also where it
/// lands on the target, since the whole directory is shipped.
fn conf_dir(conf: &str) -> String {
    conf.rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_else(|| ".".into())
}

fn default_site_name(conf: &str) -> String {
    Path::new(conf)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| conf.to_string())
}

fn string_list(value: Option<&Value>) -> Option<Vec<String>> {
    value?.as_sequence().map(|seq| {
        seq.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    })
}

/// Resolve `conf:` (single) or `vhosts:` (list) into specs. `ssl` defaults to
/// true at both levels; a per-vhost value wins.
fn resolve_vhosts(cfg: &Value) -> Result<Vec<VhostSpec>> {
    let ssl_default = cfg_bool(cfg, "ssl", true);
    let single = cfg_str(cfg, "conf");
    let list = cfg.get("vhosts").and_then(|v| v.as_sequence());

    match (&single, list) {
        (Some(_), Some(_)) => {
            bail!("nginx-vhost: set either `conf:` (one vhost) or `vhosts:` (many), not both")
        }
        (None, None) => bail!("nginx-vhost: `conf:` or `vhosts:` is required"),
        (Some(conf), None) => Ok(vec![VhostSpec {
            conf: conf.clone(),
            site_name: cfg_str(cfg, "site_name").unwrap_or_else(|| default_site_name(conf)),
            ssl: ssl_default,
            domains: string_list(cfg.get("domains")),
            cert_name: cfg_str(cfg, "cert_name"),
        }]),
        (None, Some(items)) => {
            let mut specs = Vec::new();
            for (i, item) in items.iter().enumerate() {
                let conf = cfg_str(item, "conf")
                    .with_context(|| format!("nginx-vhost: vhosts[{i}] is missing `conf`"))?;
                specs.push(VhostSpec {
                    site_name: cfg_str(item, "site_name")
                        .unwrap_or_else(|| default_site_name(&conf)),
                    ssl: cfg_bool(item, "ssl", ssl_default),
                    domains: string_list(item.get("domains")),
                    cert_name: cfg_str(item, "cert_name"),
                    conf,
                });
            }
            Ok(specs)
        }
    }
}

pub(crate) fn maintenance_confs(cfg: &Value) -> Result<Vec<String>> {
    resolve_vhosts(cfg)?
        .iter()
        .map(|spec| {
            if spec.site_name.is_empty()
                || !spec
                    .site_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                || spec.site_name == "."
                || spec.site_name == ".."
            {
                bail!("maintenance requires a plain nginx site_name");
            }
            Ok(format!(
                "{}/sites-available/{}",
                nginx_dir(),
                spec.site_name
            ))
        })
        .collect()
}

/// What certs a vhost needs, honoring per-vhost overrides.
///
/// `rendered` is what this deploy will actually install, when a `render:` block
/// produced it. It has to be, rather than the conf on disk: a `server_name`
/// that comes from a placeholder would otherwise have its certbot steps built
/// from the placeholder text, and certbot would be asked to issue a
/// certificate for `__SITE_DOMAIN__`. Let's Encrypt refuses that name, and
/// **failed authorizations are rate-limited** — so a repeated deploy can lock
/// the account out of issuing the real certificate.
fn cert_needs_for(
    spec: &VhostSpec,
    ctx: &PlanContext,
    rendered: Option<&str>,
) -> Result<Vec<CertNeed>> {
    if !spec.ssl {
        return Ok(Vec::new());
    }
    // No `render:` block means the conf ships byte-for-byte, so the file on
    // disk *is* what gets installed.
    let text = match rendered {
        Some(text) => text.to_string(),
        None => {
            let local = ctx.repo_root.join(&spec.conf);
            std::fs::read_to_string(&local).map_err(|source| {
                crate::deployers::MissingInput::io(
                    format!("nginx-vhost: cannot read {}", local.display()),
                    source,
                )
            })?
        }
    };
    let facts = parse_vhost(&text);

    // An explicit cert_name forces provisioning even if the conf pulls its TLS
    // config in from a snippet we can't see.
    if let Some(name) = &spec.cert_name {
        let domains = spec
            .domains
            .clone()
            .unwrap_or_else(|| facts.domains.clone());
        if domains.is_empty() {
            bail!(
                "nginx-vhost: {} sets cert_name but no domains were found",
                spec.conf
            );
        }
        return Ok(vec![CertNeed {
            cert_name: name.clone(),
            domains,
        }]);
    }

    let mut certs = facts.certs;
    if let Some(overridden) = &spec.domains {
        match certs.len() {
            0 => {} // http-only vhost: nothing to provision
            1 => certs[0].domains = overridden.clone(),
            n => bail!(
                "nginx-vhost: {} references {n} certificates, so a `domains` override is \
                 ambiguous — drop it (the server blocks already declare them) or split the \
                 vhost and set `cert_name` per entry",
                spec.conf
            ),
        }
    }
    for cert in &certs {
        if cert.domains.is_empty() {
            bail!(
                "nginx-vhost: {} references cert '{}' but its server block has no server_name; \
                 add one, or set `domains:`",
                spec.conf,
                cert.cert_name
            );
        }
    }
    Ok(certs)
}

/// One-time, idempotent certbot setup: the tool itself, the ACME webroot, a
/// deploy hook that reloads nginx after each renewal, and the renewal timer.
/// Re-running changes nothing.
fn certbot_setup_step(webroot: &str, ctx: &PlanContext) -> PlannedStep {
    let sudo = ctx.sudo_prefix();
    let hook = "/etc/letsencrypt/renewal-hooks/deploy/00-deliver-reload-nginx.sh";
    PlannedStep::ssh(
        "certbot: ensure installed, webroot, renewal hook and timer".to_string(),
        format!(
            "set -e; \
             if ! command -v certbot >/dev/null; then \
               echo 'installing certbot'; \
               if command -v apt-get >/dev/null; then \
                 {sudo}apt-get update -qq && {sudo}DEBIAN_FRONTEND=noninteractive apt-get install -y -qq certbot; \
               else \
                 echo 'certbot missing and no apt-get — install it and re-run' >&2; exit 1; \
               fi; \
             fi; \
             {sudo}mkdir -p {webroot}; \
             {sudo}mkdir -p \"$(dirname {hook})\"; \
             printf '%s\\n' '#!/bin/sh' '# installed by deliver — reload nginx after a renewal' \
               'nginx -t && systemctl reload nginx' | {sudo}tee {hook} >/dev/null; \
             {sudo}chmod 755 {hook}; \
             if systemctl list-unit-files 2>/dev/null | grep -q '^certbot.timer'; then \
               {sudo}systemctl enable --now certbot.timer >/dev/null 2>&1 || true; \
             fi; \
             echo \"certbot $(certbot --version 2>&1 | awk '{{print $2}}') ready · webroot {webroot}\""
        ),
    )
}

/// Issue **or expand** a certificate, idempotently.
///
/// Checking only "does the file exist?" is not enough: if a domain is added to
/// the vhost later, the cert exists but no longer covers everything, and nginx
/// would serve a name the cert doesn't match. So this compares the cert's actual
/// SANs against the wanted domains and only acts when they differ.
///
/// Two paths, because of certbot's chicken-and-egg: with no cert the HTTPS vhost
/// can't load, so the challenge is served from a temporary HTTP-only vhost.
/// When a cert already exists the live vhost is already serving :80, so certbot
/// runs directly.
fn certbot_ensure_step(cert: &CertNeed, cfg: &Value, ctx: &PlanContext) -> PlannedStep {
    let sudo = ctx.sudo_prefix();
    let cert_name = &cert.cert_name;
    let certbot = cfg.get("certbot");
    let webroot = certbot
        .and_then(|c| c.get("webroot"))
        .and_then(|v| v.as_str())
        .unwrap_or("/var/universal/letsencrypt");
    // Renew with room to spare: certbot's own timer starts trying at 30 days, so
    // anything inside that window is already relying on a mechanism that may be
    // failing silently.
    let renew_days = certbot
        .and_then(|c| c.get("renew_before_days"))
        .and_then(|v| v.as_u64())
        .unwrap_or(30);
    let renew_window = renew_days * 86_400;
    let email = certbot
        .and_then(|c| c.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let acme_site = format!("deliver-acme-{cert_name}");
    let d_flags = cert
        .domains
        .iter()
        .map(|d| format!("-d {d}"))
        .collect::<Vec<_>>()
        .join(" ");
    let wanted = {
        let mut sorted = cert.domains.clone();
        sorted.sort();
        sorted.join(" ")
    };

    let temp_vhost = shell_lines(&[
        "server {".into(),
        "    listen 80;".into(),
        "    listen [::]:80;".into(),
        format!("    server_name {};", cert.domains.join(" ")),
        format!("    location /.well-known/acme-challenge/ {{ root {webroot}; }}"),
        "    location / { return 404; }".into(),
        "}".into(),
    ]);

    let script = format!(
        "set -e; \
         LIVE=/etc/letsencrypt/live/{cert_name}/fullchain.pem; \
         RENEWAL=/etc/letsencrypt/renewal/{cert_name}.conf; \
         WANTED='{wanted}'; \
         HAVE=''; \
         if [ -f \"$LIVE\" ]; then \
           HAVE=$({sudo}openssl x509 -in \"$LIVE\" -noout -text 2>/dev/null \
             | tr ',' '\\n' | sed -n 's/.*DNS://p' | tr -d ' ' | sort | tr '\\n' ' ' \
             | sed 's/ $//'); \
         fi; \
         FRESH=0; \
         if [ -f \"$LIVE\" ] && {sudo}openssl x509 -in \"$LIVE\" -noout -checkend {renew_window} >/dev/null 2>&1; then \
           FRESH=1; \
         fi; \
         WEBROOT_OK=1; \
         if [ -f \"$RENEWAL\" ] && ! {sudo}grep -qE '^webroot_path = {webroot},?$' \"$RENEWAL\"; then \
           WEBROOT_OK=0; \
         fi; \
         if [ \"$HAVE\" = \"$WANTED\" ] && [ \"$FRESH\" = 1 ] && [ \"$WEBROOT_OK\" = 1 ]; then \
           echo \"cert {cert_name} already covers: $WANTED\"; exit 0; \
         fi; \
         if [ \"$HAVE\" = \"$WANTED\" ] && [ \"$FRESH\" != 1 ]; then \
           echo \"cert {cert_name} covers the right names but expires within {renew_days}d — renewing\"; \
         fi; \
         if [ \"$WEBROOT_OK\" != 1 ]; then \
           echo \"cert {cert_name} renews from the wrong webroot — reissuing against {webroot}\"; \
           echo \"  (a stale webroot is why a cert renews cleanly in dry runs and still expires:\"; \
           echo \"   certbot writes the challenge where nginx does not serve it)\"; \
         fi; \
         if [ -z \"{email}\" ]; then \
           echo 'nginx-vhost: a certificate must be issued or expanded but certbot.email is not set' >&2; exit 1; \
         fi; \
         if [ -n \"$HAVE\" ]; then \
           echo \"expanding {cert_name}: have [$HAVE] want [$WANTED]\"; \
           {sudo}certbot certonly --webroot -w {webroot} {d_flags} --cert-name {cert_name} \
             --email {email} --agree-tos --non-interactive --expand --keep-until-expiring; \
         else \
           echo 'no cert for {cert_name} — bootstrapping HTTP-01'; \
           {temp_vhost} | {sudo}tee /etc/nginx/sites-available/{acme_site} >/dev/null; \
           {sudo}ln -sf /etc/nginx/sites-available/{acme_site} /etc/nginx/sites-enabled/{acme_site}; \
           {sudo}nginx -t && {sudo}systemctl reload nginx; \
           set +e; \
           {sudo}certbot certonly --webroot -w {webroot} {d_flags} --cert-name {cert_name} \
             --email {email} --agree-tos --non-interactive --keep-until-expiring; \
           RC=$?; \
           set -e; \
           {sudo}rm -f /etc/nginx/sites-enabled/{acme_site} /etc/nginx/sites-available/{acme_site}; \
           {sudo}nginx -t && {sudo}systemctl reload nginx; \
           [ $RC -eq 0 ] || {{ echo 'nginx-vhost: certbot failed to issue {cert_name}' >&2; exit $RC; }}; \
         fi; \
         {sudo}test -f \"$LIVE\"; echo \"cert {cert_name} ready\""
    );

    PlannedStep::ssh(
        format!(
            "certbot: ensure {cert_name} covers [{}]",
            cert.domains.join(", ")
        ),
        with_nginx_lock(&script, sudo, &format!("{} {acme_site}", ctx.target.dir)),
    )
    .issues_cert_for(&cert.domains)
}

/// Where nginx keeps its config on the target. Only the tests point it
/// elsewhere, so the install and undo scripts can run against a scratch tree.
pub(crate) fn nginx_dir() -> String {
    std::env::var("DELIVER_NGINX_DIR").unwrap_or_else(|_| "/etc/nginx".into())
}

/// The host-scoped lock every step that writes, tests or reloads the shared
/// nginx takes. The deploy lock (`lock.rs`) is per app — `<target.dir>.deliver-lock`
/// — so two apps on one box hold two different locks and could still
/// interleave their `sites-available` writes, `nginx -t` and reload, and one
/// app's failed `nginx -t` would roll back while the other's edit sat in the
/// file being tested. Only the tests point it elsewhere.
fn nginx_lock() -> String {
    std::env::var("DELIVER_NGINX_LOCK").unwrap_or_else(|_| "/var/lib/deliver/nginx.lock".into())
}

/// How long a step waits for another app's nginx window before failing, and
/// the age at which a holder that never gave the lock back (a dropped ssh, a
/// killed shell) is treated as gone. The window is one install, test and reload
/// — or a certbot issuance — so both are minutes, not the hour a whole release
/// gets.
const NGINX_LOCK_WAIT_SECS: u64 = 180;
const NGINX_LOCK_STALE_SECS: u64 = 600;

/// Prefix `script` with taking the host nginx lock and release it when the
/// shell exits, on success, on `exit 1` and on a hangup alike. `holder` is
/// written into the lock so a waiting run can say whose window it is in.
///
/// Like the deploy lock, it holds back only on positive evidence: a lock
/// directory that cannot be created at all (no such parent, no permission) is
/// not another app's deploy, so the step says so and runs unserialized.
pub(crate) fn with_nginx_lock(script: &str, sudo: &str, holder: &str) -> String {
    let lock = shell_quote(&nginx_lock());
    let holder = shell_quote(holder);
    format!(
        "L={lock}; {sudo}mkdir -p \"$(dirname \"$L\")\" 2>/dev/null || true; W=0; GOT=0; \
         while :; do \
           if {sudo}mkdir \"$L\" 2>/dev/null; then GOT=1; break; fi; \
           if ! {sudo}test -d \"$L\"; then echo \"nginx host lock unavailable at $L — continuing unserialized\" >&2; break; fi; \
           HELD=$({sudo}cat \"$L/owner\" 2>/dev/null || true); AT=${{HELD%% *}}; \
           case \"$AT\" in ''|*[!0-9]*) AT=;; esac; \
           if [ -n \"$AT\" ] && [ $(( $(date -u +%s) - AT )) -gt {NGINX_LOCK_STALE_SECS} ]; then \
             echo \"breaking stale nginx host lock ($HELD)\" >&2; \
             {sudo}rm -f \"$L/owner\"; {sudo}rmdir \"$L\" 2>/dev/null || true; continue; \
           fi; \
           if [ $W -ge {NGINX_LOCK_WAIT_SECS} ]; then \
             echo \"nginx host lock still held after {NGINX_LOCK_WAIT_SECS}s (${{HELD:-unknown holder}}) — remove $L if no deploy is running\" >&2; exit 1; \
           fi; \
           [ $W -gt 0 ] || echo \"waiting for the nginx host lock (${{HELD:-unknown holder}})\" >&2; \
           W=$((W + 1)); sleep 1; \
         done; \
         if [ $GOT = 1 ]; then \
           trap '{sudo}rm -f \"$L/owner\"; {sudo}rmdir \"$L\" 2>/dev/null || true' EXIT; trap 'exit 130' HUP INT TERM; \
           printf '%s %s\\n' \"$(date -u +%s)\" {holder} | {sudo}tee \"$L/owner\" >/dev/null || true; \
         fi; \
         {script}"
    )
}

/// `content` is what will land at `sites-available/<site>`: the rendered text
/// when the vhost has a `render:` block, otherwise the conf as it sits in the
/// repo. Passed in rather than re-derived so the diff can never disagree with
/// what the step actually installs.
///
/// The vhost it replaces is kept at `.deliver/nginx/<site>.previous` (or
/// marked `.previous.absent` on a first install), so the step's undo can put
/// it back beside the previous release: after a later step fails, on Ctrl-C,
/// and on `deliver rollback`.
fn install_step(
    spec: &VhostSpec,
    ctx: &PlanContext,
    content: Option<&str>,
    cert_names: Vec<String>,
) -> PlannedStep {
    let sudo = ctx.sudo_prefix();
    let root = ctx.target.dir.trim_end_matches('/');
    let site = &spec.site_name;
    let nginx = nginx_dir();
    let available = format!("{nginx}/sites-available/{site}");
    let enabled = format!("{nginx}/sites-enabled/{site}");
    let previous = format!("{root}/.deliver/nginx/{site}.previous");
    let script = format!(
        "set -e; \
         SRC={root}/{}; DEST={available}; LINK={enabled}; P={previous}; \
         {sudo}mkdir -p {root}/.deliver/nginx; {sudo}rm -f \"$P\" \"$P.absent\"; HAD=0; \
         if [ -f \"$DEST\" ]; then {sudo}cp \"$DEST\" \"$P\"; HAD=1; else {sudo}touch \"$P.absent\"; fi; \
         {sudo}cp \"$SRC\" \"$DEST\"; {sudo}ln -sf \"$DEST\" \"$LINK\"; \
         if ! {sudo}nginx -t; then \
           echo 'nginx -t failed — restoring previous vhost' >&2; \
           if [ \"$HAD\" = 1 ]; then {sudo}cp \"$P\" \"$DEST\"; else {sudo}rm -f \"$DEST\" \"$LINK\"; fi; \
           {sudo}nginx -t >/dev/null 2>&1 || true; exit 1; \
         fi; \
         if ! {sudo}systemctl reload nginx; then \
           echo 'nginx reload failed — restoring previous vhost' >&2; \
           if [ \"$HAD\" = 1 ]; then {sudo}cp \"$P\" \"$DEST\"; else {sudo}rm -f \"$DEST\" \"$LINK\"; fi; \
           {sudo}nginx -t && {sudo}systemctl reload nginx || true; \
           exit 1; \
         fi; \
         echo \"installed {site}\"",
        spec.conf
    );
    // Separate commands rather than `nginx -t && reload`: under `set -e` a
    // failure on the left of `&&` does not stop the script, and the undo
    // would report a restore nginx never loaded.
    let undo = format!(
        "set -e; P={previous}; \
         if [ -f \"$P\" ]; then {sudo}cp \"$P\" {available}; {sudo}ln -sf {available} {enabled}; \
         elif [ -e \"$P.absent\" ]; then {sudo}rm -f {available} {enabled}; \
         else echo 'no previous vhost recorded — cannot roll back {site}' >&2; exit 1; fi; \
         {sudo}nginx -t; {sudo}systemctl reload nginx; \
         echo \"restored previous vhost {site}\""
    );
    let manual_undo = format!(
        "if [ -f {prev} ]; then {sudo}cp {prev} {avail} && {sudo}ln -sf {avail} {en}; \
         elif [ -e {prev_abs} ]; then {sudo}rm -f {avail} {en}; fi && \
         {sudo}nginx -t && {sudo}systemctl reload nginx",
        prev = crate::remote::quote_if_needed(&previous),
        prev_abs = crate::remote::quote_if_needed(&format!("{previous}.absent")),
        avail = crate::remote::quote_if_needed(&available),
        en = crate::remote::quote_if_needed(&enabled),
    );
    let holder = format!("{root} {site}");
    let mut step = PlannedStep::ssh(
        format!("install vhost {site} (validate + rollback on failure)"),
        with_nginx_lock(&script, sudo, &holder),
    )
    .with_rollback(with_nginx_lock(&undo, sudo, &holder))
    .with_rollback_hint(manual_undo)
    .needs_remote(&["nginx", "systemctl"]);
    step.ingress_state = Some(IngressState {
        conf_path: available.clone(),
        enabled_path: enabled,
        cert_names,
    });
    match content {
        Some(text) => {
            let facts = parse_vhost(text);
            step.nginx_log_default = facts.nginx_log_default;
            if !facts.log_paths.is_empty() {
                step = step.with_log_source(LogSource::Files {
                    paths: facts.log_paths,
                });
            }
            step.with_live_config(&available, text)
        }
        None => step,
    }
}

pub fn compile(cfg: &Value, ctx: &PlanContext) -> Result<Vec<PlannedStep>> {
    let root = ctx.target.dir.trim_end_matches('/').to_string();
    let sudo = ctx.sudo_prefix();
    let strategy = cfg_str(cfg, "strategy").unwrap_or_else(|| "managed".into());
    let specs = resolve_vhosts(cfg)?;

    // Ship every directory the vhosts live in (usually just one).
    let mut dirs: Vec<String> = Vec::new();
    for spec in &specs {
        let dir = spec
            .conf
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_else(|| ".".into());
        push_unique(&mut dirs, &dir);
    }
    let mut steps: Vec<PlannedStep> = dirs
        .iter()
        .map(|dir| {
            PlannedStep::command(
                format!("ship {dir}/ → {}:{root}/", ctx.dest_label()),
                ctx.copy_dir(dir, &root),
            )
        })
        .collect();

    // --- render placeholders --------------------------------------------------
    // Substituted here rather than on the target: the value never crosses the
    // wire as an argument, and a missing secret fails before anything installs.
    // What each vhost will actually contain once installed, so the install step
    // can carry it for the pre-deploy diff.
    let mut rendered_confs: std::collections::BTreeMap<String, String> = Default::default();
    if let Some(map) = cfg.get("render").and_then(|v| v.as_mapping()) {
        let mut subs = Vec::new();
        for (key, template) in map {
            let key = key
                .as_str()
                .context("nginx-vhost: render keys must be strings")?;
            let template = template
                .as_str()
                .with_context(|| format!("nginx-vhost: render['{key}'] must be a string"))?;
            subs.push((key.to_string(), expand_secrets(template, ctx)?));
        }
        for spec in &specs {
            let local = ctx.repo_root.join(&spec.conf);
            let text = std::fs::read_to_string(&local).map_err(|source| {
                crate::deployers::MissingInput::io(
                    format!("nginx-vhost: cannot read {}", local.display()),
                    source,
                )
            })?;
            let mut rendered = text.clone();
            for (key, value) in &subs {
                // A placeholder that isn't there is a rename or a typo — and it
                // would ship a config that silently lost the value.
                if !rendered.contains(key.as_str()) {
                    bail!("nginx-vhost: {} contains no placeholder '{key}'", spec.conf);
                }
                rendered = rendered.replace(key.as_str(), value);
            }
            let staged = format!("{}/{}", ctx.work_dir(), default_site_name(&spec.conf));
            rendered_confs.insert(spec.conf.clone(), rendered.clone());
            steps.push(PlannedStep::write_file(
                format!("render {} ({} placeholder(s))", spec.conf, subs.len()),
                staged.clone(),
                0o644,
                rendered,
            ));
            steps.push(PlannedStep::command(
                format!("ship rendered {}", spec.conf),
                ctx.copy(&staged, &format!("{root}/{}", conf_dir(&spec.conf))),
            ));
        }
    }

    if let Some(settings) = crate::maintenance::settings(cfg)? {
        let confs = maintenance_confs(cfg)?;
        for (spec, destination) in specs.iter().zip(confs) {
            let text = match rendered_confs.get(&spec.conf) {
                Some(text) => text.clone(),
                None => std::fs::read_to_string(ctx.repo_root.join(&spec.conf))?,
            };
            let page = crate::maintenance::page(&settings, &ctx.repo_root)?;
            let text = crate::maintenance::inject(&text, &destination, &settings, &page)?;
            let staged = format!("{}/{}", ctx.work_dir(), default_site_name(&spec.conf));
            steps.push(PlannedStep::write_file(
                format!("prepare maintenance gate for {}", spec.conf),
                staged.clone(),
                0o644,
                text.clone(),
            ));
            steps.push(PlannedStep::command(
                format!("ship maintenance-ready {}", spec.conf),
                ctx.copy(&staged, &format!("{root}/{}", conf_dir(&spec.conf))),
            ));
            rendered_confs.insert(spec.conf.clone(), text);
        }
    }

    // --- snippets -------------------------------------------------------------
    // Before the vhost install, because a conf that `include`s a missing snippet
    // fails `nginx -t` — which would roll the vhost back for the wrong reason.
    if let Some(list) = cfg.get("snippets").and_then(|v| v.as_sequence()) {
        for (i, snippet) in list.iter().enumerate() {
            let path = cfg_str(snippet, "path")
                .with_context(|| format!("nginx-vhost: snippets[{i}] is missing `path`"))?;
            if !path.starts_with('/') {
                bail!("nginx-vhost: snippets[{i}].path must be absolute (got '{path}')");
            }
            let content = cfg_str(snippet, "content")
                .with_context(|| format!("nginx-vhost: snippets[{i}] is missing `content`"))?;
            let content = expand_secrets(&content, ctx)?;
            let mode = cfg_str(snippet, "mode").unwrap_or_else(|| "0644".into());
            let owner = cfg_str(snippet, "owner").unwrap_or_else(|| "root:root".into());
            let name = path.rsplit('/').next().unwrap_or("snippet").to_string();
            let staged = format!("{}/{name}", ctx.work_dir());
            let landing = format!("{root}/{name}");

            // Written at 0600 locally and shipped with mode preserved, so a
            // token is never briefly world-readable in transit.
            steps.push(PlannedStep::write_file(
                format!("render snippet {name}"),
                staged.clone(),
                0o600,
                format!("{}\n", content.trim_end()),
            ));
            steps.push(PlannedStep::command(
                format!("ship snippet {name}"),
                ctx.copy(&staged, &root),
            ));
            steps.push(PlannedStep::ssh(
                format!("install snippet {path} (mode {mode}, owner {owner})"),
                format!(
                    "set -e; {sudo}install -d -m 755 -o root -g root {}; \
                     {sudo}install -m {mode} -o {} -g {} {landing} {path}; rm -f {landing}",
                    path.rsplit_once('/')
                        .map(|(d, _)| d)
                        .unwrap_or("/etc/nginx/snippets"),
                    owner.split(':').next().unwrap_or("root"),
                    owner.split(':').nth(1).unwrap_or("root"),
                ),
            ));
            steps.push(PlannedStep::command(
                format!("remove local {name}"),
                format!("rm -f {staged}"),
            ));
        }
    }

    if strategy == "script" {
        let script = cfg_str(cfg, "script")
            .context("nginx-vhost: `script` is required for strategy: script")?;
        steps.push(PlannedStep::ssh(
            format!("run {script}"),
            format!("{sudo}{root}/{script}"),
        ));
        return Ok(steps);
    }
    if strategy != "managed" {
        bail!("nginx-vhost: unknown strategy '{strategy}' (managed|script)");
    }

    // Provision certs first — an HTTPS vhost can't pass `nginx -t` without one.
    // Deduped across vhosts so a shared cert is issued once.
    let provider = cfg_str(cfg, "provider").unwrap_or_else(|| "certbot".into());
    let mut certs: Vec<CertNeed> = Vec::new();
    for spec in &specs {
        // The rendered text, so the domains certbot is asked for are the
        // domains nginx will actually serve.
        for need in cert_needs_for(
            spec,
            ctx,
            rendered_confs.get(&spec.conf).map(String::as_str),
        )? {
            match certs.iter_mut().find(|c| c.cert_name == need.cert_name) {
                Some(existing) => {
                    for d in &need.domains {
                        push_unique(&mut existing.domains, d);
                    }
                }
                None => certs.push(need),
            }
        }
    }

    match provider.as_str() {
        "certbot" => {
            if !certs.is_empty() {
                let webroot = cfg
                    .get("certbot")
                    .and_then(|c| c.get("webroot"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("/var/universal/letsencrypt");
                steps.push(certbot_setup_step(webroot, ctx));
                steps.extend(certs.iter().map(|c| certbot_ensure_step(c, cfg, ctx)));
            }
        }
        "none" => {} // caller manages certs out of band
        other => bail!("nginx-vhost: unknown cert provider '{other}' (certbot|none)"),
    }

    for spec in &specs {
        // A conf with no `render:` block ships byte-for-byte from the repo, so
        // reading it here is reading exactly what will be installed. A conf we
        // cannot read is not a new failure: the step still compiles, it just
        // carries nothing to diff (and preflight already reports the missing
        // file).
        let content = match rendered_confs.get(&spec.conf) {
            Some(text) => Some(text.clone()),
            None => std::fs::read_to_string(ctx.repo_root.join(&spec.conf)).ok(),
        };
        let names = cert_needs_for(spec, ctx, content.as_deref())?
            .into_iter()
            .map(|cert| cert.cert_name)
            .collect();
        steps.push(install_step(spec, ctx, content.as_deref(), names));
    }

    // An nginx deploy is only "done" if the config parses and the running nginx
    // has picked it up. That's true of every vhost deploy, so it's implicit —
    // no need to write `verify: [remote_command: nginx -t]` in every config.
    // The reload is a no-op when the installs above already reloaded.
    if cfg_bool(cfg, "verify", true) {
        steps.push(
            PlannedStep::ssh(
                "verify: nginx -t, then reload".to_string(),
                with_nginx_lock(
                    &format!("set -e; {sudo}nginx -t; {sudo}systemctl reload nginx; echo 'nginx config valid and reloaded'"),
                    sudo,
                    &format!("{root} verify"),
                ),
            )
            .needs_remote(&["nginx", "systemctl"]),
        );
    }

    Ok(steps)
}

#[cfg(test)]
mod log_tests {
    use super::*;

    #[test]
    fn install_step_carries_file_sources_and_default_provenance() {
        let support = super::super::http_test_support::Context::new();
        let spec = VhostSpec {
            conf: "nginx/site.conf".into(),
            site_name: "site.conf".into(),
            ssl: false,
            domains: None,
            cert_name: None,
        };
        for (text, expected, default) in [
            ("server {\n access_log /var/log/nginx/x.access.log combined;\n error_log /var/log/nginx/x.error.log warn;\n}", vec!["/var/log/nginx/x.access.log", "/var/log/nginx/x.error.log"], false),
            ("server {}", vec!["/var/log/nginx/access.log", "/var/log/nginx/error.log"], true),
            ("server { access_log off; }", vec!["/var/log/nginx/error.log"], true),
        ] {
            let step = install_step(&spec, &support.ctx, Some(text), vec![]);
            assert_eq!(step.log_source, Some(LogSource::Files { paths: expected.into_iter().map(str::to_string).collect() }));
            assert_eq!(step.nginx_log_default, default);
        }
        assert!(install_step(&spec, &support.ctx, None, vec![])
            .log_source
            .is_none());
    }

    #[test]
    fn explicit_non_file_destinations_do_not_turn_into_defaults() {
        for access in ["off", "syslog:server=unix:/dev/log", "memory:32m"] {
            let facts = parse_vhost(&format!(
                "server {{\n access_log {access};\n error_log stderr warn;\n}}"
            ));
            assert!(facts.log_paths.is_empty());
            assert!(!facts.nginx_log_default);
        }
    }

    #[test]
    fn location_logs_keep_server_defaults_and_quoted_paths() {
        let facts = parse_vhost("server {\n location /api {\n access_log \"/var/log/nginx/api access.log\" combined;\n }\n error_log stderr;\n}\n");
        assert_eq!(
            facts.log_paths,
            vec!["/var/log/nginx/api access.log", "/var/log/nginx/access.log"]
        );
        assert!(facts.nginx_log_default);
    }

    #[test]
    fn rendered_vhosts_combine_paths_without_duplicates() {
        let support = super::super::http_test_support::Context::new();
        let root = &support.ctx.repo_root;
        std::fs::create_dir(root.join("nginx")).unwrap();
        std::fs::write(
            root.join("nginx/site.conf"),
            "server {\n access_log __LOG__/site.log;\n error_log stderr;\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("nginx/api.conf"),
            "server {\n access_log __LOG__/api.log;\n error_log stderr;\n}\n",
        )
        .unwrap();
        let cfg = serde_yaml::from_str("ssl: false\nrender: {__LOG__: /var/log/nginx}\nvhosts: [{conf: nginx/site.conf}, {conf: nginx/api.conf}]\n").unwrap();
        let steps = compile(&cfg, &support.ctx).unwrap();
        let config = serde_yaml::from_str("version: 1\napp: fixture\ntargets: {box: {host: example.com, dir: /fixture}}\nservices: {}\n").unwrap();
        let plan = vec![crate::plan::ServicePlan {
            service: "nginx".into(),
            target: "box".into(),
            host: "example.com".into(),
            steps,
            after_tag: false,
            soak: None,
        }];
        let (requests, unknown) = crate::logs::collect(&config, &plan);
        assert!(unknown.is_empty());
        assert_eq!(
            requests[0].source,
            LogSource::Files {
                paths: vec![
                    "/var/log/nginx/site.log".into(),
                    "/var/log/nginx/api.log".into()
                ]
            }
        );
        assert!(!requests[0].nginx_log_default);
        let facts = parse_vhost("server { access_log /shared.log; error_log /shared.log; }\nserver { access_log off; error_log /shared.log; }");
        assert_eq!(facts.log_paths, vec!["/shared.log"]);
    }
}
