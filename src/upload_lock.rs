//! A machine-local upload queue so concurrent `deliver deploy` runs do not
//! saturate the same uplink simultaneously.
//!
//! Each target already has its own remote deploy lock (`<target.dir>.deliver-lock`),
//! which serializes deploys to the *same* app. When several different apps deploy
//! from one workstation at the same time, their target locks do not overlap, so
//! every image upload competes for the same outbound link at once.
//!
//! This module serializes only the heavy upload steps (shipping an image tarball,
//! streaming layers over SSH, or pushing to a registry) using an atomic lock
//! directory under the system temp dir:
//!
//! * **No daemon, no extra crate.** `mkdir` is atomic on every OS `deliver`
//!   targets, and a dead lock holder is detected by PID and reclaimed
//!   automatically.
//! * **Interruptible.** Waiting uses [`crate::interrupt::nap`], so Ctrl-C exits
//!   immediately instead of hanging behind another deploy.
//! * **Advisory on local FS errors.** If the temp directory cannot be written,
//!   we carry on rather than blocking a deploy.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const POLL_INTERVAL: Duration = Duration::from_millis(200);
const MISSING_OWNER_GRACE: Duration = Duration::from_secs(5);

/// RAII guard for the local upload queue lock. Releases on drop only if the
/// lock directory still belongs to this guard.
pub struct UploadGuard {
    lock_dir: PathBuf,
    token: String,
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        let owner_path = self.lock_dir.join("owner");
        if let Ok(text) = std::fs::read_to_string(&owner_path) {
            if text
                .lines()
                .any(|line| line == format!("token={}", self.token))
            {
                let _ = std::fs::remove_dir_all(&self.lock_dir);
            }
        }
    }
}

fn queue_disabled() -> bool {
    matches!(
        std::env::var("DELIVER_NO_UPLOAD_QUEUE")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("1" | "true" | "yes")
    )
}

fn default_lock_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("DELIVER_UPLOAD_LOCK_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    std::env::temp_dir().join("deliver-upload-queue.lock")
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unique_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

#[derive(Debug, Default)]
struct LocalHolder {
    pid: Option<u32>,
    label: String,
}

impl LocalHolder {
    fn parse(text: &str) -> Self {
        let mut holder = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "pid" => holder.pid = value.trim().parse().ok(),
                "label" => holder.label = value.trim().to_string(),
                _ => {}
            }
        }
        holder
    }

    fn describe(&self) -> String {
        match (self.label.as_str(), self.pid) {
            ("", Some(pid)) => format!("pid {pid}"),
            (label, Some(pid)) => format!("{label}, pid {pid}"),
            (label, None) if !label.is_empty() => label.to_string(),
            _ => "another deliver process".to_string(),
        }
    }
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    // `kill -0 <pid>` exits 0 if the process exists and we can signal it, or
    // non-zero with EPERM if it exists under another user. Only ESRCH ("No such
    // process") proves it is gone.
    match std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
    {
        Ok(out) => {
            if out.status.success() {
                return true;
            }
            let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            // If permission was denied, the process still exists.
            stderr.contains("not permitted") || stderr.contains("permission")
        }
        // If `kill` cannot run at all, assume alive so we don't steal a live lock.
        Err(_) => true,
    }
}

#[cfg(not(unix))]
fn pid_is_alive(_pid: u32) -> bool {
    true
}

fn is_stale_lock(lock_dir: &Path) -> Option<LocalHolder> {
    let owner_path = lock_dir.join("owner");
    if let Ok(text) = std::fs::read_to_string(&owner_path) {
        let holder = LocalHolder::parse(&text);
        if let Some(pid) = holder.pid {
            if !pid_is_alive(pid) {
                return None;
            }
        }
        return Some(holder);
    }
    // Owner file not written yet (or crashed between mkdir and write). Give a
    // fresh lock a short grace window before treating it as stale.
    let stale_empty = std::fs::metadata(lock_dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= MISSING_OWNER_GRACE);
    if stale_empty {
        None
    } else {
        Some(LocalHolder::default())
    }
}

/// Acquire the local upload queue lock, waiting politely if another `deliver`
/// process on this machine is currently uploading.
pub fn acquire(label: &str, json_mode: bool) -> Option<UploadGuard> {
    if queue_disabled() {
        return None;
    }
    acquire_at(&default_lock_dir(), label, json_mode)
}

pub(crate) fn acquire_at(lock_dir: &Path, label: &str, json_mode: bool) -> Option<UploadGuard> {
    let mut announced = false;
    let interrupts_before = crate::interrupt::count();
    loop {
        if crate::interrupt::count() > interrupts_before {
            return None;
        }
        match std::fs::create_dir(lock_dir) {
            Ok(()) => {
                let token = unique_token();
                let owner = format!(
                    "pid={}\ntoken={token}\nlabel={}\nstarted_epoch={}\n",
                    std::process::id(),
                    label.replace('\n', " "),
                    now_epoch_secs(),
                );
                let _ = std::fs::write(lock_dir.join("owner"), owner);
                return Some(UploadGuard {
                    lock_dir: lock_dir.to_path_buf(),
                    token,
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                match is_stale_lock(lock_dir) {
                    None => {
                        let _ = std::fs::remove_dir_all(lock_dir);
                        continue;
                    }
                    Some(holder) => {
                        if !announced {
                            let msg = format!(
                                "     waiting for another deploy upload to finish ({})…",
                                holder.describe()
                            );
                            if json_mode {
                                eprintln!("{msg}");
                            } else {
                                println!("{msg}");
                            }
                            announced = true;
                        }
                        if !crate::interrupt::nap(POLL_INTERVAL, || {
                            crate::interrupt::count() > interrupts_before
                        }) {
                            return None;
                        }
                    }
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    fn temp_lock(name: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "deliver-upload-lock-test-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ))
    }

    #[test]
    fn acquires_and_releases_on_drop() {
        let path = temp_lock("basic");
        let _ = std::fs::remove_dir_all(&path);
        {
            let guard = acquire_at(&path, "ship image", true).expect("lock acquired");
            assert!(path.is_dir());
            let owner = std::fs::read_to_string(path.join("owner")).unwrap();
            assert!(owner.contains(&format!("pid={}", std::process::id())));
            assert!(owner.contains("label=ship image"));
            drop(guard);
        }
        assert!(!path.exists());
    }

    #[test]
    fn second_waiter_blocks_until_first_releases() {
        // Waiting treats a process-wide Ctrl-C count as an abort. Other tests
        // raise that count; take the same turn they do so this wait is not
        // cancelled by a neighbour.
        let _turn = crate::interrupt::SERIAL
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let path = temp_lock("serial");
        let _ = std::fs::remove_dir_all(&path);

        let first = acquire_at(&path, "first", true).expect("first lock");
        let started = Arc::new(Barrier::new(2));
        let started_bg = Arc::clone(&started);
        let path_bg = path.clone();

        let handle = std::thread::spawn(move || {
            started_bg.wait();
            let t0 = std::time::Instant::now();
            let second = acquire_at(&path_bg, "second", true).expect("second lock");
            let waited = t0.elapsed();
            drop(second);
            waited
        });

        started.wait();
        std::thread::sleep(Duration::from_millis(350));
        drop(first);

        let waited = handle.join().unwrap();
        assert!(
            waited >= Duration::from_millis(250),
            "second uploader did not wait for first: {waited:?}"
        );
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn reclaims_lock_from_dead_pid() {
        let path = temp_lock("stale");
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        // PID 999_999_999 cannot exist on Unix; acquire_at must reclaim it.
        std::fs::write(
            path.join("owner"),
            "pid=999999999\ntoken=dead\nlabel=old\nstarted_epoch=1\n",
        )
        .unwrap();

        let guard = acquire_at(&path, "fresh", true).expect("reclaimed lock");
        let owner = std::fs::read_to_string(path.join("owner")).unwrap();
        assert!(owner.contains("label=fresh"), "{owner}");
        drop(guard);
        assert!(!path.exists());
    }
}
