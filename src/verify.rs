//! Verification checks compiled to steps. A failed check fails the deploy.

use crate::deployers::{PlanContext, PlannedStep, StepKind};
use crate::remote::shell_quote;
use anyhow::{bail, Result};
use serde_yaml::Value;

pub fn compile(check: &Value, ctx: &PlanContext) -> Result<PlannedStep> {
    if let Some(http) = check.get("http") {
        let url = http
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("verify http: 'url' is required"))?;
        return Ok(PlannedStep {
            label: format!("verify http {url}"),
            kind: StepKind::Http {
                url,
                expect_status: http
                    .get("expect_status")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(200) as u16,
                retries: http.get("retries").and_then(|v| v.as_u64()).unwrap_or(1) as u32,
                interval: http.get("interval").and_then(|v| v.as_u64()).unwrap_or(5),
                follow_redirects: http
                    .get("follow_redirects")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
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
        });
    }
    if let Some(cmd) = check.get("remote_command").and_then(|v| v.as_str()) {
        return Ok(PlannedStep::ssh(format!("verify: {cmd}"), cmd));
    }
    if let Some(file) = check.get("remote_file").and_then(|v| v.as_str()) {
        let dest = format!("{}/{}", ctx.target.dir.trim_end_matches('/'), file);
        return Ok(PlannedStep::ssh(
            format!("verify file {file}"),
            format!("test -s {}", shell_quote(&dest)),
        ));
    }
    if let Some(c) = check.get("contains") {
        let file = c
            .get("remote_file")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("verify contains: 'remote_file' is required"))?;
        let text = c
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("verify contains: 'text' is required"))?;
        let dest = format!("{}/{}", ctx.target.dir.trim_end_matches('/'), file);
        return Ok(PlannedStep::ssh(
            format!("verify {file} contains {text:?}"),
            // `-e`, so text that starts with `-` is the pattern and not a flag.
            format!("grep -qF -e {} {}", shell_quote(text), shell_quote(&dest)),
        ));
    }
    bail!("unknown verify check: {check:?}")
}

#[cfg(test)]
mod http_verification_tests {
    use super::*;

    #[test]
    fn http_verification_verify_compilation_defaults_and_opt_in() {
        let fixture = crate::deployers::http_test_support::Context::new();
        for (option, expected) in [
            ("", false),
            (", follow_redirects: false", false),
            (", follow_redirects: true", true),
            (", follow_redirects: invalid", false),
        ] {
            let check = serde_yaml::from_str(&format!(
                "http: {{url: https://example.com/health{option}}}"
            ))
            .unwrap();
            let step = compile(&check, &fixture.ctx).unwrap();
            assert!(matches!(step.kind, StepKind::Http {
                follow_redirects, expect_status: 200, retries: 1, interval: 5, ..
            } if follow_redirects == expected));
        }
    }
}
