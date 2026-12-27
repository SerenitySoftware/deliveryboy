//! A release is built from its commit, not from the folder `deliver` runs in.
//!
//! `deliver deploy --version 1.2.3` ships exactly the commit the release's tag
//! names — or HEAD's commit, which it tags once the release is live. The
//! checkout it was run from may have uncommitted or untracked files, sit on
//! another branch, or have a detached HEAD: none of that reaches the target,
//! because every step runs in a clean copy of that one commit, made with
//! `git worktree add --detach` in Delivery Boy's own scratch directory and
//! removed when the run ends.
//!
//! A worktree rather than `git archive`: it is a real checkout of the commit,
//! so steps that ask git about it (`git rev-parse HEAD`, `git describe`,
//! `cargo publish`) get the release's answers, and it shares the checkout's
//! tags, so an `after_tag` step sees the tag the release just made.
//!
//! What the commit does not hold is read from the checkout instead: secrets
//! providers such as a gitignored `.env.deploy`, a relative ssh key, and git
//! itself (tags are made there).

use anyhow::{bail, Context, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Temporarily appends `core.fsmonitor=false` to Git's `GIT_CONFIG_*`
/// environment variables so any `git` invocation inside an ephemeral scratch
/// worktree (including build/guard steps) does not inherit `core.fsmonitor=true`
/// from the main repository config and spin up or wait on an fsmonitor daemon.
struct FsmonitorEnvGuard {
    prev_count: Option<OsString>,
    key_var: String,
    prev_key: Option<OsString>,
    val_var: String,
    prev_val: Option<OsString>,
}

impl FsmonitorEnvGuard {
    fn disable() -> Option<Self> {
        let prev_count = std::env::var_os("GIT_CONFIG_COUNT");
        let n = match &prev_count {
            None => 0,
            Some(v) => v.to_str()?.parse::<usize>().ok()?,
        };
        let key_var = format!("GIT_CONFIG_KEY_{n}");
        let val_var = format!("GIT_CONFIG_VALUE_{n}");
        let prev_key = std::env::var_os(&key_var);
        let prev_val = std::env::var_os(&val_var);
        std::env::set_var(&key_var, "core.fsmonitor");
        std::env::set_var(&val_var, "false");
        std::env::set_var("GIT_CONFIG_COUNT", (n + 1).to_string());
        Some(Self {
            prev_count,
            key_var,
            prev_key,
            val_var,
            prev_val,
        })
    }
}

impl Drop for FsmonitorEnvGuard {
    fn drop(&mut self) {
        fn restore(name: &str, prev: Option<&OsString>) {
            match prev {
                Some(val) => std::env::set_var(name, val),
                None => std::env::remove_var(name),
            }
        }
        restore("GIT_CONFIG_COUNT", self.prev_count.as_ref());
        restore(&self.key_var, self.prev_key.as_ref());
        restore(&self.val_var, self.prev_val.as_ref());
    }
}

/// Where `root` sits inside its git repository, as git spells it: `""` at the
/// top, `"services/api/"` below it. `None` when `root` is not in a work tree.
pub fn repo_prefix(root: &Path) -> Option<String> {
    let out = crate::version::git_command(root)
        .args(["rev-parse", "--show-prefix"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A clean copy of one commit, checked out for this run only.
///
/// Dropping it puts the process back in the directory it was entered from and
/// removes the copy and its worktree registration.
pub struct Export {
    /// The checkout the worktree belongs to.
    checkout: PathBuf,
    /// The worktree itself: the repository's top level at the commit.
    dir: PathBuf,
    /// The checkout root's counterpart in the copy, where the run works.
    pub root: PathBuf,
    entered_from: Option<PathBuf>,
    fsmonitor_guard: Option<FsmonitorEnvGuard>,
}

impl Export {
    /// Check out `commit` at `dir`. `checkout` is the directory holding the
    /// config; its place in the repository is kept, so a config in a
    /// subdirectory works from the same subdirectory of the copy.
    pub fn create(checkout: &Path, commit: &str, dir: &Path) -> Result<Self> {
        let prefix = repo_prefix(checkout)
            .with_context(|| format!("{} is not in a git work tree", checkout.display()))?;
        if dir.exists() {
            std::fs::remove_dir_all(dir)
                .with_context(|| format!("could not clear {}", dir.display()))?;
        }
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        let out = crate::version::git_command(checkout)
            // The committed bytes, not this machine's rendering of them: with
            // `core.autocrlf` (Windows' default) a checkout turns LF into CRLF,
            // and a shell script shipped that way to a Linux target breaks. A
            // `.gitattributes` `eol` rule is the repo's own, and still applies.
            .args(["-c", "core.autocrlf=false"])
            .args(["worktree", "add", "--detach", "--quiet"])
            .arg(dir)
            .arg(commit)
            .stdin(Stdio::null())
            .output()
            .context("could not run git worktree add")?;
        if !out.status.success() {
            bail!(
                "could not check out {} for the release: {}",
                &commit[..7.min(commit.len())],
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(Self {
            checkout: checkout.to_path_buf(),
            dir: dir.to_path_buf(),
            root: if prefix.is_empty() {
                dir.to_path_buf()
            } else {
                dir.join(prefix)
            },
            entered_from: None,
            fsmonitor_guard: None,
        })
    }

    /// Make the copy the process's working directory. Every local step runs
    /// with relative paths (`docker build … src`, `./scripts/release.sh`), so
    /// this is what points them at the commit instead of the checkout.
    ///
    /// Also disables `core.fsmonitor` via Git's `GIT_CONFIG_*` environment
    /// variables for the lifetime of the entered worktree so short-lived
    /// checkouts do not spin up or wait on fsmonitor daemons inherited from the
    /// main repo config.
    pub fn enter(&mut self) -> Result<()> {
        let here = std::env::current_dir().ok();
        std::env::set_current_dir(&self.root)
            .with_context(|| format!("could not enter {}", self.root.display()))?;
        self.entered_from = here;
        if self.fsmonitor_guard.is_none() {
            self.fsmonitor_guard = FsmonitorEnvGuard::disable();
        }
        Ok(())
    }
}

impl Drop for Export {
    fn drop(&mut self) {
        self.fsmonitor_guard.take();
        if let Some(previous) = self.entered_from.take() {
            let _ = std::env::set_current_dir(previous);
        }
        let removed = crate::version::git_command(&self.checkout)
            .args(["worktree", "remove", "--force"])
            .arg(&self.dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !removed {
            // A step left something git will not remove (a read-only file, a
            // nested repository): take the directory, then the registration.
            let _ = std::fs::remove_dir_all(&self.dir);
            prune(&self.checkout);
        }
    }
}

/// Forget worktrees whose directories are gone — the copies of runs that were
/// killed before they could clean up after themselves.
pub fn prune(checkout: &Path) {
    let _ = crate::version::git_command(checkout)
        .args(["worktree", "prune"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
