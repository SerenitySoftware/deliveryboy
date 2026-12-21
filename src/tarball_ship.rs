//! Resumable tarball uploads over SSH (`transport: tarball`).
//!
//! Large image tarballs sent over slow or flaky links used to fail with `scp`:
//! any dropped connection threw away everything sent so far and restarted from
//! byte zero. This module ships the tarball to a `<dest>.part` temporary path
//! using `rsync --partial --inplace -p` (with no extra compression, since the
//! archive is already gzipped), retries transient drops with exponential
//! backoff, and atomically renames `<dest>.part` to `<dest>` only after the
//! full verified transfer finishes.
//!
//! The flags `--partial --inplace -p` work identically on macOS `openrsync`
//! (protocol 29) and Linux GNU `rsync` 3.x: both keep the partial file on
//! disconnect, resume via block-checksum delta transfer without re-sending
//! already-arrived bytes, and verify the whole-file checksum before exiting 0.
//! macOS `openrsync` exits with code `16` on socket drops (in addition to the
//! GNU codes `10/11/12/14/23/24/30/35/255`); all are treated as retryable so
//! the `.part` file survives and the next attempt resumes from it.

use crate::config::Target;
use crate::exec::{forward_scrubbed_lines, ssh_args_for_run};
use crate::interrupt;
use crate::remote::shell_quote;
use crate::secrets::redact::scrub;
use anyhow::{Context, Result};
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::Duration;

const DEFAULT_MAX_ATTEMPTS: u32 = 5;
const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(2);

/// Temporary remote/local path used while the tarball is in flight.
///
/// Lives beside the final path so the closing `mv -f` is an atomic same-
/// filesystem rename and so a re-run after an aborted deploy finds the same
/// partial file and resumes from it.
pub(crate) fn part_path(dest: &str) -> String {
    format!("{dest}.part")
}

/// Ship a pre-compressed tarball from `src` to `dest` on `target`.
pub(crate) fn ship_tarball(
    target: &Target,
    host: &str,
    src: &str,
    dest: &str,
    non_interactive: bool,
    json_mode: bool,
) -> Result<bool> {
    if target.is_local() {
        return ship_tarball_local(src, dest);
    }
    ship_tarball_remote_with(
        "rsync",
        "ssh",
        target,
        host,
        src,
        dest,
        non_interactive,
        json_mode,
        DEFAULT_MAX_ATTEMPTS,
        DEFAULT_BASE_BACKOFF,
    )
}

fn ship_tarball_local(src: &str, dest: &str) -> Result<bool> {
    let part = part_path(dest);
    if let Some(parent) = Path::new(dest).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create directory {}", parent.display()))?;
        }
    }
    std::fs::copy(src, &part)
        .with_context(|| format!("failed to copy {src} to temporary path {part}"))?;
    std::fs::rename(&part, dest).with_context(|| format!("failed to rename {part} to {dest}"))?;
    Ok(true)
}

fn is_shell_safe_bare(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'.' | b'/' | b':' | b'=' | b',' | b'-' | b'@' | b'+'
                )
        })
}

fn quote_if_needed(s: &str) -> String {
    if is_shell_safe_bare(s) {
        s.to_string()
    } else {
        shell_quote(s)
    }
}

/// Format the `-e` remote shell command passed to `rsync`.
///
/// Honors all target SSH settings (port, key, known_hosts, jump host,
/// keepalives, and `BatchMode=yes` when non-interactive) without adding `-C`.
pub(crate) fn format_ssh_command(target: &Target, non_interactive: bool) -> String {
    let mut parts = Vec::with_capacity(16);
    parts.push("ssh".to_string());
    for arg in ssh_args_for_run(target, non_interactive) {
        parts.push(quote_if_needed(&arg));
    }
    parts.join(" ")
}

/// Build the `rsync` argument vector for a resumable, uncompressed upload to
/// `part_dest`.
pub(crate) fn build_rsync_args(
    target: &Target,
    host: &str,
    src: &str,
    part_dest: &str,
    non_interactive: bool,
) -> Vec<String> {
    let ssh_cmd = format_ssh_command(target, non_interactive);
    let remote_part = format!("{}{}", target.dest_prefix(host), quote_if_needed(part_dest));
    vec![
        "--partial".to_string(),
        "--inplace".to_string(),
        "-p".to_string(),
        "-e".to_string(),
        ssh_cmd,
        src.to_string(),
        remote_part,
    ]
}

/// Exit codes from `rsync` that indicate a transient transport or partial
/// transfer error worth retrying (as opposed to usage errors or missing
/// binaries).
pub(crate) fn is_retryable_rsync_exit(code: Option<i32>) -> bool {
    match code {
        None => true,
        Some(10 | 11 | 12 | 14 | 16 | 23 | 24 | 30 | 35 | 255) => true,
        Some(_) => false,
    }
}

/// Exit codes from `ssh` that indicate a transient transport drop.
pub(crate) fn is_retryable_ssh_exit(code: Option<i32>) -> bool {
    matches!(code, None | Some(255))
}

/// Exponential backoff delay for a failed 1-based `attempt`.
pub(crate) fn backoff_delay(base: Duration, attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(16);
    base.saturating_mul(1u32 << shift)
}

fn format_delay(delay: Duration) -> String {
    if delay.as_secs() > 0 && delay.subsec_millis() == 0 {
        format!("{}s", delay.as_secs())
    } else if delay.as_secs() > 0 {
        format!("{:.1}s", delay.as_secs_f64())
    } else {
        format!("{}ms", delay.as_millis())
    }
}

fn format_exit_reason(code: Option<i32>) -> String {
    match code {
        Some(c) => format!("exit {c}"),
        None => "terminated by signal".to_string(),
    }
}

fn run_command_with_mode(cmd: &mut Command, json_mode: bool) -> Result<ExitStatus> {
    if json_mode {
        let out = cmd.output()?;
        forward_scrubbed_lines(&out.stdout, true);
        forward_scrubbed_lines(&out.stderr, true);
        return Ok(out.status);
    }
    Ok(cmd.status()?)
}

#[allow(clippy::too_many_arguments)]
fn ship_tarball_remote_with(
    rsync_bin: &str,
    ssh_bin: &str,
    target: &Target,
    host: &str,
    src: &str,
    dest: &str,
    non_interactive: bool,
    json_mode: bool,
    max_attempts: u32,
    base_backoff: Duration,
) -> Result<bool> {
    let attempts = max_attempts.max(1);
    let part = part_path(dest);
    let rsync_args = build_rsync_args(target, host, src, &part, non_interactive);
    let interrupts_before = interrupt::count();

    let mut uploaded = false;
    for attempt in 1..=attempts {
        let mut cmd = Command::new(rsync_bin);
        cmd.args(&rsync_args);
        let status = run_command_with_mode(&mut cmd, json_mode)
            .with_context(|| format!("failed to invoke `{rsync_bin}`"))?;
        if status.success() {
            uploaded = true;
            break;
        }
        if interrupt::count() > interrupts_before {
            return Ok(false);
        }
        let code = status.code();
        if !is_retryable_rsync_exit(code) || attempt == attempts {
            return Ok(false);
        }
        let delay = backoff_delay(base_backoff, attempt);
        eprintln!(
            "     upload interrupted ({}), retrying in {} (attempt {}/{attempts})…",
            scrub(&format_exit_reason(code)),
            format_delay(delay),
            attempt + 1
        );
        if !interrupt::nap(delay, || interrupt::count() > interrupts_before) {
            return Ok(false);
        }
    }

    if !uploaded {
        return Ok(false);
    }

    let rename_cmd = format!("mv -f {} {}", shell_quote(&part), shell_quote(dest));
    let ssh_args = ssh_args_for_run(target, non_interactive);
    let remote_host = format!("{}@{host}", target.ssh.user);

    for attempt in 1..=attempts {
        let mut cmd = Command::new(ssh_bin);
        cmd.args(&ssh_args).arg(&remote_host).arg(&rename_cmd);
        let status = run_command_with_mode(&mut cmd, json_mode)
            .with_context(|| format!("failed to invoke `{ssh_bin}` to finalize tarball"))?;
        if status.success() {
            return Ok(true);
        }
        if interrupt::count() > interrupts_before {
            return Ok(false);
        }
        let code = status.code();
        if !is_retryable_ssh_exit(code) || attempt == attempts {
            return Ok(false);
        }
        let delay = backoff_delay(base_backoff, attempt);
        eprintln!(
            "     rename interrupted ({}), retrying in {} (attempt {}/{attempts})…",
            scrub(&format_exit_reason(code)),
            format_delay(delay),
            attempt + 1
        );
        if !interrupt::nap(delay, || interrupt::count() > interrupts_before) {
            return Ok(false);
        }
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Target;
    use std::fs;
    use std::path::PathBuf;

    fn sample_ssh_target() -> Target {
        serde_yaml::from_str(
            r#"
method: ssh
host: app.example.com
dir: /srv/demo
sudo: true
ssh:
  user: deploy
  port: 2222
  key: "/tmp/my keys/id_ed25519"
  agent: false
"#,
        )
        .unwrap()
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "deliver-tarball-ship-{label}-{}-{}",
                std::process::id(),
                N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rsync_args_are_resumable_uncompressed_and_target_part_file() {
        let target = sample_ssh_target();
        let args = build_rsync_args(
            &target,
            "app.example.com",
            "/tmp/deliver-1/demo-image.tar.gz",
            "/srv/demo/demo-image.tar.gz.part",
            true,
        );
        assert!(args.contains(&"--partial".to_string()), "{args:?}");
        assert!(args.contains(&"--inplace".to_string()), "{args:?}");
        assert!(args.contains(&"-p".to_string()), "{args:?}");
        assert!(!args.contains(&"-z".to_string()), "{args:?}");
        assert!(!args.contains(&"--compress".to_string()), "{args:?}");
        assert!(!args.contains(&"-C".to_string()), "{args:?}");

        let e_pos = args.iter().position(|a| a == "-e").expect("missing -e");
        let ssh_cmd = &args[e_pos + 1];
        assert!(ssh_cmd.starts_with("ssh "), "{ssh_cmd}");
        assert!(ssh_cmd.contains("BatchMode=yes"), "{ssh_cmd}");
        assert!(ssh_cmd.contains("-p 2222"), "{ssh_cmd}");
        assert!(
            ssh_cmd.contains("'/tmp/my keys/id_ed25519'"),
            "key path with spaces must be shell-quoted: {ssh_cmd}"
        );
        assert!(!ssh_cmd.contains(" -C"), "{ssh_cmd}");

        assert_eq!(
            args.last().unwrap(),
            "deploy@app.example.com:/srv/demo/demo-image.tar.gz.part"
        );
    }

    #[test]
    fn retry_classification_and_backoff_schedule() {
        for code in [
            Some(10),
            Some(11),
            Some(12),
            Some(14),
            Some(16),
            Some(23),
            Some(24),
            Some(30),
            Some(35),
            Some(255),
            None,
        ] {
            assert!(
                is_retryable_rsync_exit(code),
                "expected retryable: {code:?}"
            );
        }
        for code in [Some(1), Some(2), Some(3), Some(5), Some(127)] {
            assert!(
                !is_retryable_rsync_exit(code),
                "expected non-retryable: {code:?}"
            );
        }
        assert!(is_retryable_ssh_exit(Some(255)));
        assert!(is_retryable_ssh_exit(None));
        assert!(!is_retryable_ssh_exit(Some(1)));

        let base = Duration::from_secs(2);
        assert_eq!(backoff_delay(base, 1), Duration::from_secs(2));
        assert_eq!(backoff_delay(base, 2), Duration::from_secs(4));
        assert_eq!(backoff_delay(base, 3), Duration::from_secs(8));
        assert_eq!(backoff_delay(base, 4), Duration::from_secs(16));
    }

    #[test]
    fn local_tarball_ship_writes_part_and_renames_atomically() {
        let tmp = TempDir::new("local");
        let src = tmp.0.join("src-image.tar.gz");
        let dest_dir = tmp.0.join("target");
        let dest = dest_dir.join("demo-image.tar.gz");
        let payload = b"pretend-gzipped-image-tarball-payload";
        fs::write(&src, payload).unwrap();

        let target: Target = serde_yaml::from_str(&format!(
            "method: local\nhost: localhost\ndir: {:?}\nsudo: false\n",
            dest_dir.to_string_lossy()
        ))
        .unwrap();
        let ok = ship_tarball(
            &target,
            "localhost",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
        )
        .unwrap();
        assert!(ok);
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(
            !Path::new(&part_path(dest.to_str().unwrap())).exists(),
            ".part file must be renamed away after completion"
        );
    }

    #[cfg(unix)]
    #[test]
    fn retries_dropped_connection_resumes_from_part_and_renames_only_at_end() {
        use std::os::unix::fs::PermissionsExt;
        let _serial = interrupt::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _armed = interrupt::arm();

        let tmp = TempDir::new("retry-resume");
        let src = tmp.0.join("demo-image.tar.gz");
        let remote_dir = tmp.0.join("remote");
        fs::create_dir_all(&remote_dir).unwrap();
        let dest = remote_dir.join("demo-image.tar.gz");
        let part = PathBuf::from(part_path(dest.to_str().unwrap()));

        // 256 KB deterministic payload so partial progress is measurable.
        let payload: Vec<u8> = (0..(256 * 1024))
            .map(|i| ((i * 31 + 7) % 251) as u8)
            .collect();
        fs::write(&src, &payload).unwrap();

        let attempts_file = tmp.0.join("rsync-attempts");
        let log_file = tmp.0.join("transfer.log");

        // Fake rsync that simulates a mid-upload drop on attempt 1 (writing the
        // first 64 KB to <dest>.part and exiting 255), then on attempt 2 verifies
        // the partial file already holds those 64 KB and resumes with real rsync.
        let fake_rsync = tmp.0.join("fake-rsync");
        let fake_rsync_script = format!(
            r#"#!/bin/sh
set -e
ATTEMPTS_FILE="{attempts}"
LOG_FILE="{log}"
PART_FILE="{part}"
FINAL_FILE="{dest}"

n=0
if [ -f "$ATTEMPTS_FILE" ]; then
    n=$(cat "$ATTEMPTS_FILE")
fi
n=$((n + 1))
echo "$n" > "$ATTEMPTS_FILE"

# Grab the source argument (second-to-last) and assert no compression flags.
for arg in "$@"; do
    if [ "$arg" = "-z" ] || [ "$arg" = "--compress" ] || [ "$arg" = "-C" ]; then
        echo "unexpected compression flag: $arg" >&2
        exit 99
    fi
done

if [ "$n" -eq 1 ]; then
    # Final file must not exist yet.
    if [ -e "$FINAL_FILE" ]; then
        echo "final file existed during attempt 1" >&2
        exit 98
    fi
    # Simulate 64 KB arriving before connection drops.
    dd if="{src}" of="$PART_FILE" bs=1024 count=64 2>/dev/null
    echo "attempt=1 partial=$(wc -c < "$PART_FILE" | tr -d ' ')" >> "$LOG_FILE"
    echo "Connection closed by remote host" >&2
    exit 255
fi

# Attempt 2: verify the partial file survived from attempt 1 and final file is
# still absent, then resume using the system rsync in delta mode.
prev_size=$(wc -c < "$PART_FILE" | tr -d ' ')
if [ "$prev_size" -ne 65536 ]; then
    echo "expected 65536 byte partial file, got $prev_size" >&2
    exit 97
fi
if [ -e "$FINAL_FILE" ]; then
    echo "final file existed before upload finished" >&2
    exit 96
fi
echo "attempt=$n resuming_from=$prev_size" >> "$LOG_FILE"
rsync --partial --inplace --no-whole-file -p "{src}" "$PART_FILE"
"#,
            attempts = attempts_file.display(),
            log = log_file.display(),
            part = part.display(),
            dest = dest.display(),
            src = src.display(),
        );
        fs::write(&fake_rsync, fake_rsync_script).unwrap();
        fs::set_permissions(&fake_rsync, fs::Permissions::from_mode(0o755)).unwrap();

        // Fake ssh that executes the remote command (the final `mv -f`) locally.
        let fake_ssh = tmp.0.join("fake-ssh");
        let fake_ssh_script = r#"#!/bin/sh
set -e
cmd=""
for arg in "$@"; do
    cmd="$arg"
done
exec sh -c "$cmd"
"#;
        fs::write(&fake_ssh, fake_ssh_script).unwrap();
        fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();

        let target = sample_ssh_target();
        let ok = ship_tarball_remote_with(
            fake_rsync.to_str().unwrap(),
            fake_ssh.to_str().unwrap(),
            &target,
            "app.example.com",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
            4,
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(ok, "expected resumable upload to succeed on retry");
        assert_eq!(fs::read_to_string(&attempts_file).unwrap().trim(), "2");
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!part.exists(), ".part file must be renamed to final path");

        let log = fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("attempt=1 partial=65536"), "{log}");
        assert!(log.contains("attempt=2 resuming_from=65536"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn retries_openrsync_exit_16_and_resumes_from_part() {
        use std::os::unix::fs::PermissionsExt;
        let _serial = interrupt::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _armed = interrupt::arm();

        let tmp = TempDir::new("openrsync-16");
        let src = tmp.0.join("demo-image.tar.gz");
        let remote_dir = tmp.0.join("remote");
        fs::create_dir_all(&remote_dir).unwrap();
        let dest = remote_dir.join("demo-image.tar.gz");
        let part = PathBuf::from(part_path(dest.to_str().unwrap()));

        let payload: Vec<u8> = (0..(128 * 1024))
            .map(|i| ((i * 19 + 5) % 251) as u8)
            .collect();
        fs::write(&src, &payload).unwrap();

        let attempts_file = tmp.0.join("rsync-attempts");
        let log_file = tmp.0.join("transfer.log");

        // Stock macOS openrsync exits 16 ("unexpected end of file") when SSH
        // drops mid-upload. Attempt 1 writes a partial file and exits 16;
        // attempt 2 must see that .part survived and finish the transfer.
        let fake_rsync = tmp.0.join("fake-rsync");
        let fake_rsync_script = format!(
            r#"#!/bin/sh
set -e
ATTEMPTS_FILE="{attempts}"
LOG_FILE="{log}"
PART_FILE="{part}"
FINAL_FILE="{dest}"

n=0
if [ -f "$ATTEMPTS_FILE" ]; then
    n=$(cat "$ATTEMPTS_FILE")
fi
n=$((n + 1))
echo "$n" > "$ATTEMPTS_FILE"

if [ "$n" -eq 1 ]; then
    if [ -e "$FINAL_FILE" ]; then
        echo "final file existed during attempt 1" >&2
        exit 98
    fi
    dd if="{src}" of="$PART_FILE" bs=1024 count=32 2>/dev/null
    echo "attempt=1 partial=$(wc -c < "$PART_FILE" | tr -d ' ')" >> "$LOG_FILE"
    echo "rsync: error: unexpected end of file" >&2
    exit 16
fi

prev_size=$(wc -c < "$PART_FILE" | tr -d ' ')
if [ "$prev_size" -ne 32768 ]; then
    echo "expected 32768 byte partial file, got $prev_size" >&2
    exit 97
fi
if [ -e "$FINAL_FILE" ]; then
    echo "final file existed before upload finished" >&2
    exit 96
fi
echo "attempt=$n resuming_from=$prev_size" >> "$LOG_FILE"
rsync --partial --inplace --no-whole-file -p "{src}" "$PART_FILE"
"#,
            attempts = attempts_file.display(),
            log = log_file.display(),
            part = part.display(),
            dest = dest.display(),
            src = src.display(),
        );
        fs::write(&fake_rsync, fake_rsync_script).unwrap();
        fs::set_permissions(&fake_rsync, fs::Permissions::from_mode(0o755)).unwrap();

        let fake_ssh = tmp.0.join("fake-ssh");
        fs::write(
            &fake_ssh,
            "#!/bin/sh\nset -e\ncmd=\"\"\nfor arg in \"$@\"; do cmd=\"$arg\"; done\nexec sh -c \"$cmd\"\n",
        )
        .unwrap();
        fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();

        let target = sample_ssh_target();
        let ok = ship_tarball_remote_with(
            fake_rsync.to_str().unwrap(),
            fake_ssh.to_str().unwrap(),
            &target,
            "app.example.com",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
            4,
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(ok, "expected openrsync exit 16 to retry and succeed");
        assert_eq!(fs::read_to_string(&attempts_file).unwrap().trim(), "2");
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!part.exists(), ".part file must be renamed to final path");

        let log = fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("attempt=1 partial=32768"), "{log}");
        assert!(log.contains("attempt=2 resuming_from=32768"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn non_retryable_rsync_failure_stops_immediately_and_leaves_final_absent() {
        use std::os::unix::fs::PermissionsExt;
        let _serial = interrupt::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _armed = interrupt::arm();

        let tmp = TempDir::new("non-retryable");
        let src = tmp.0.join("demo-image.tar.gz");
        fs::write(&src, b"payload").unwrap();
        let dest = tmp.0.join("remote-image.tar.gz");
        let attempts_file = tmp.0.join("attempts");

        let fake_rsync = tmp.0.join("fake-rsync");
        fs::write(
            &fake_rsync,
            format!(
                "#!/bin/sh\nn=0\n[ -f \"{a}\" ] && n=$(cat \"{a}\")\necho $((n + 1)) > \"{a}\"\nexit 127\n",
                a = attempts_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_rsync, fs::Permissions::from_mode(0o755)).unwrap();

        let target = sample_ssh_target();
        let ok = ship_tarball_remote_with(
            fake_rsync.to_str().unwrap(),
            "false",
            &target,
            "app.example.com",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
            5,
            Duration::from_millis(10),
        )
        .unwrap();

        assert!(!ok);
        assert_eq!(
            fs::read_to_string(&attempts_file).unwrap().trim(),
            "1",
            "exit 127 must fail fast without retrying"
        );
        assert!(!dest.exists());
    }

    #[cfg(unix)]
    #[test]
    fn exhausted_retries_keep_part_file_for_rerun_and_never_expose_final_file() {
        use std::os::unix::fs::PermissionsExt;
        let _serial = interrupt::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _armed = interrupt::arm();

        let tmp = TempDir::new("exhausted");
        let src = tmp.0.join("demo-image.tar.gz");
        fs::write(&src, b"0123456789abcdef").unwrap();
        let dest = tmp.0.join("demo-image.tar.gz.final");
        let part = PathBuf::from(part_path(dest.to_str().unwrap()));
        let attempts_file = tmp.0.join("attempts");

        let fake_rsync = tmp.0.join("fake-rsync");
        fs::write(
            &fake_rsync,
            format!(
                "#!/bin/sh\nn=0\n[ -f \"{a}\" ] && n=$(cat \"{a}\")\necho $((n + 1)) > \"{a}\"\nprintf '01234567' > \"{p}\"\nexit 12\n",
                a = attempts_file.display(),
                p = part.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_rsync, fs::Permissions::from_mode(0o755)).unwrap();

        let target = sample_ssh_target();
        let ok = ship_tarball_remote_with(
            fake_rsync.to_str().unwrap(),
            "false",
            &target,
            "app.example.com",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
            3,
            Duration::from_millis(5),
        )
        .unwrap();

        assert!(!ok);
        assert_eq!(fs::read_to_string(&attempts_file).unwrap().trim(), "3");
        assert!(
            part.exists(),
            ".part file must remain for a subsequent deploy to resume"
        );
        assert!(
            !dest.exists(),
            "final file must never exist after a failed upload"
        );
    }

    #[cfg(unix)]
    #[test]
    fn rerun_after_aborted_upload_resumes_from_existing_part_file() {
        use std::os::unix::fs::PermissionsExt;
        let _serial = interrupt::SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _armed = interrupt::arm();

        let tmp = TempDir::new("rerun-resume");
        let src = tmp.0.join("demo-image.tar.gz");
        let remote_dir = tmp.0.join("remote");
        fs::create_dir_all(&remote_dir).unwrap();
        let dest = remote_dir.join("demo-image.tar.gz");
        let part = PathBuf::from(part_path(dest.to_str().unwrap()));

        let payload: Vec<u8> = (0..(192 * 1024))
            .map(|i| ((i * 17 + 13) % 251) as u8)
            .collect();
        fs::write(&src, &payload).unwrap();

        // Run 1: connection drops after 96 KB and exhausts retries.
        let drop_rsync = tmp.0.join("drop-rsync");
        fs::write(
            &drop_rsync,
            format!(
                "#!/bin/sh\nset -e\ndd if=\"{src}\" of=\"{part}\" bs=1024 count=96 2>/dev/null\nexit 255\n",
                src = src.display(),
                part = part.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&drop_rsync, fs::Permissions::from_mode(0o755)).unwrap();

        let target = sample_ssh_target();
        let run1 = ship_tarball_remote_with(
            drop_rsync.to_str().unwrap(),
            "false",
            &target,
            "app.example.com",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
            1,
            Duration::from_millis(5),
        )
        .unwrap();
        assert!(!run1);
        assert_eq!(fs::metadata(&part).unwrap().len(), 96 * 1024);
        assert!(!dest.exists());

        // Run 2: a fresh deploy invocation resumes from the surviving 96 KB `.part`
        // file using real rsync and renames to the final path.
        let resume_log = tmp.0.join("resume.log");
        let resume_rsync = tmp.0.join("resume-rsync");
        fs::write(
            &resume_rsync,
            format!(
                r#"#!/bin/sh
set -e
prev=$(wc -c < "{part}" | tr -d ' ')
echo "resuming_from=$prev" > "{log}"
rsync --partial --inplace --no-whole-file -p "{src}" "{part}"
"#,
                part = part.display(),
                log = resume_log.display(),
                src = src.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&resume_rsync, fs::Permissions::from_mode(0o755)).unwrap();

        let fake_ssh = tmp.0.join("fake-ssh");
        fs::write(
            &fake_ssh,
            "#!/bin/sh\nset -e\ncmd=\"\"\nfor arg in \"$@\"; do cmd=\"$arg\"; done\nexec sh -c \"$cmd\"\n",
        )
        .unwrap();
        fs::set_permissions(&fake_ssh, fs::Permissions::from_mode(0o755)).unwrap();

        let run2 = ship_tarball_remote_with(
            resume_rsync.to_str().unwrap(),
            fake_ssh.to_str().unwrap(),
            &target,
            "app.example.com",
            src.to_str().unwrap(),
            dest.to_str().unwrap(),
            true,
            true,
            2,
            Duration::from_millis(5),
        )
        .unwrap();
        assert!(run2);
        assert_eq!(
            fs::read_to_string(&resume_log).unwrap().trim(),
            "resuming_from=98304"
        );
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(!part.exists());
    }
}
