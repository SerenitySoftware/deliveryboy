//! Two different identities, deliberately separate:
//!
//! * **deploy version** — Delivery Boy's own id for *this deploy*, e.g.
//!   `20260730T151230Z-1a2b3c4`. Sortable, human-readable, offline-computable,
//!   and tied to the commit. It names the release directory on the target, so
//!   `readlink web` answers "what's live?".
//!
//! * **release** — what the *app* calls this version: the git tag when HEAD is
//!   tagged (e.g. `v0.3.2`), otherwise the short sha. This is the number users
//!   and Sparkle see; Delivery Boy never invents it.
//!
//! Both are reported before and after a run.

use serde::Serialize;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct GitInfo {
    pub sha: String,
    pub short_sha: String,
    pub tag: Option<String>,
    pub branch: Option<String>,
    pub commit_count: u64,
    pub dirty: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeployVersion {
    /// Delivery Boy's id for this deploy (also the release directory name).
    pub id: String,
    /// What the app calls this version — the git tag. `None` when HEAD isn't
    /// tagged: an untagged commit has no release number, and inventing one
    /// (a sha, a counter) produces a "version" nothing else agrees with.
    pub release: Option<String>,
    /// Where `release` came from: "tag" | "commit" | "commit-count", "argument"
    /// (`--version` or the prompt), or "live" (`verify`, read from the target).
    pub release_source: &'static str,
    pub git: GitInfo,
}

impl DeployVersion {
    /// The release number, or an explanation of why there isn't one.
    pub fn release_display(&self) -> String {
        self.release
            .clone()
            .unwrap_or_else(|| "untagged".to_string())
    }

    /// Use the bare semantic version for user-facing artifacts. Git tags often
    /// carry a `v` prefix, while CFBundleShortVersionString and filenames do not.
    pub fn marketing_version(&self) -> String {
        self.release_display().trim_start_matches('v').to_string()
    }

    pub fn with_release(mut self, release: String, source: &'static str) -> Self {
        self.release = Some(release);
        self.release_source = source;
        self
    }

    /// One-line summary for logs.
    pub fn describe(&self) -> String {
        match &self.release {
            Some(r) => format!(
                "release {r} ({}) · sha {}{}",
                self.release_source,
                self.git.short_sha,
                if self.git.dirty { " · DIRTY" } else { "" }
            ),
            None => format!(
                "no release — HEAD is not tagged · sha {}{}",
                self.git.short_sha,
                if self.git.dirty { " · DIRTY" } else { "" }
            ),
        }
    }
}

/// Build a `git` command targeting `root` with `core.fsmonitor=false` so
/// repositories configured with `core.fsmonitor=true` (or an fsmonitor hook)
/// cannot hang Delivery Boy's read-only and worktree subprocesses.
pub(crate) fn git_command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(root).args(["-c", "core.fsmonitor=false"]);
    cmd
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = git_command(root).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub fn git_info(root: &Path) -> GitInfo {
    let short_sha =
        git(root, &["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
    GitInfo {
        sha: git(root, &["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".into()),
        short_sha,
        tag: git(root, &["describe", "--tags", "--exact-match"]),
        branch: git(root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        commit_count: git(root, &["rev-list", "--count", "HEAD"])
            .and_then(|c| c.parse().ok())
            .unwrap_or(0),
        // `--porcelain` prints nothing for a clean tree.
        dirty: git(root, &["status", "--porcelain"]).is_some(),
    }
}

/// What git says about one commit, for a release built from a clean copy of
/// it (`source::Export`) rather than from the working tree. `dirty` is false:
/// nothing outside the commit is in the copy. `branch` stays the checkout's,
/// which is what `describe` and the release gate report it as.
pub fn git_info_at(root: &Path, commit: &str) -> GitInfo {
    GitInfo {
        sha: git(
            root,
            &["rev-parse", "--verify", &format!("{commit}^{{commit}}")],
        )
        .unwrap_or_else(|| "unknown".into()),
        short_sha: git(root, &["rev-parse", "--short", commit]).unwrap_or_else(|| "unknown".into()),
        tag: git(root, &["describe", "--tags", "--exact-match", commit]),
        branch: git(root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        commit_count: git(root, &["rev-list", "--count", commit])
            .and_then(|c| c.parse().ok())
            .unwrap_or(0),
        dirty: false,
    }
}

/// HEAD's commit, when there is one.
pub fn head_commit(root: &Path) -> Option<String> {
    git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
}

/// Whether git answers yes (exit 0) — for the questions it answers with an
/// exit status and no output, like `merge-base --is-ancestor`.
fn git_yes(root: &Path, args: &[&str]) -> bool {
    git_command(root)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The versioning rules (`require_clean`, `branch`, `require_pushed`).
///
/// `in_place` is a deploy that builds from the working tree — `versioning.from:
/// commit` or `commit-count` — and there the rules are about the checkout: it
/// must be clean, on the branch, and level with its upstream. A tagged
/// release is built from a clean copy of `commit` instead (see `source`), so
/// the checkout's state cannot reach the target and the rules are about the
/// commit: it must be on the release branch, and pushed. `require_clean` is
/// met by construction.
pub fn release_gate(
    root: &Path,
    cfg: Option<&crate::config::VersioningConfig>,
    commit: &str,
    in_place: bool,
) -> Result<(), String> {
    let Some(cfg) = cfg else { return Ok(()) };
    if !in_place {
        return commit_gate(root, cfg, commit);
    }
    let info = git_info(root);
    if cfg.require_clean && info.dirty {
        return Err("working tree is dirty — commit or stash before releasing".into());
    }
    if let Some(required) = &cfg.branch {
        if info.branch.as_deref() != Some(required.as_str()) {
            return Err(format!(
                "release branch is {} — expected {required}",
                info.branch.as_deref().unwrap_or("detached")
            ));
        }
    }
    if cfg.require_pushed {
        let upstream = git(root, &["rev-parse", "@{upstream}"])
            .ok_or_else(|| "release branch has no upstream".to_string())?;
        if info.sha != upstream {
            return Err(format!(
                "HEAD {} does not match its upstream {} — push and pull before releasing",
                info.short_sha,
                &upstream[..upstream.len().min(8)]
            ));
        }
    }
    Ok(())
}

/// The versioning rules for a release built from `commit`: wherever the
/// checkout stands, the commit must be on the release branch and, with
/// `require_pushed`, on what the remote has of it.
fn commit_gate(
    root: &Path,
    cfg: &crate::config::VersioningConfig,
    commit: &str,
) -> Result<(), String> {
    let short = short(commit);
    let on = |tip: &str| git_yes(root, &["merge-base", "--is-ancestor", commit, tip]);
    let remote = cfg
        .tag
        .as_ref()
        .and_then(|t| t.remote.clone())
        .unwrap_or_else(|| "origin".into());
    if let Some(branch) = &cfg.branch {
        let local = format!("refs/heads/{branch}");
        let tracking = format!("refs/remotes/{remote}/{branch}");
        let known = [&local, &tracking]
            .iter()
            .any(|r| git_yes(root, &["rev-parse", "--verify", "--quiet", r.as_str()]));
        if !known {
            return Err(format!(
                "release branch {branch} is not in this clone — fetch it before releasing"
            ));
        }
        if !on(&local) && !on(&tracking) {
            return Err(format!(
                "release commit {short} is not on {branch} — release a commit that is"
            ));
        }
    }
    if cfg.require_pushed {
        match &cfg.branch {
            Some(branch) => {
                // The branch's own upstream when it has one, else the remote's
                // copy of it.
                let upstream = git(
                    root,
                    &[
                        "rev-parse",
                        "--symbolic-full-name",
                        &format!("refs/heads/{branch}@{{upstream}}"),
                    ],
                )
                .unwrap_or_else(|| format!("refs/remotes/{remote}/{branch}"));
                if !on(&upstream) {
                    return Err(format!(
                        "release commit {short} is not on {} — push it before releasing",
                        upstream.trim_start_matches("refs/remotes/")
                    ));
                }
            }
            None => {
                let pushed = git(
                    root,
                    &[
                        "for-each-ref",
                        "--count=1",
                        "--contains",
                        commit,
                        "refs/remotes",
                    ],
                )
                .is_some();
                if !pushed {
                    return Err(format!(
                        "release commit {short} is not on any pushed branch — push it before releasing"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Civil date from a unix timestamp (Howard Hinnant's algorithm) so we can build
/// a readable UTC stamp without pulling in a date crate.
fn utc_stamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Compute both identities. `release_from` comes from config (`release.version_from`).
pub fn resolve(root: &Path, release_from: Option<&str>) -> DeployVersion {
    identify(git_info(root), release_from)
}

/// Both identities for a release built from `commit` rather than HEAD.
pub fn resolve_at(root: &Path, release_from: Option<&str>, commit: &str) -> DeployVersion {
    identify(git_info_at(root, commit), release_from)
}

/// Whether an explicit `--sha` argument is a valid 7- to 64-character hex
/// commit SHA.
pub fn valid_explicit_sha(sha: &str) -> bool {
    (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Both identities when the caller supplies the source commit SHA explicitly
/// (`--sha`), without requiring a local git checkout.
pub fn resolve_explicit_sha(release_from: Option<&str>, sha: &str) -> DeployVersion {
    let short_sha = sha[..7.min(sha.len())].to_string();
    let git = GitInfo {
        sha: sha.to_string(),
        short_sha,
        tag: None,
        branch: None,
        commit_count: 0,
        dirty: false,
    };
    identify(git, Some(release_from.unwrap_or("commit")))
}

fn identify(git: GitInfo, release_from: Option<&str>) -> DeployVersion {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let (release, release_source) = match release_from.unwrap_or("tag") {
        "commit-count" => (Some(git.commit_count.to_string()), "commit-count"),
        "commit" => (Some(git.short_sha.clone()), "commit"),
        // Default: the tag. No tag means no release — deliberately not faked.
        _ => (git.tag.clone(), "tag"),
    };

    let id = format!("{}-{}", utc_stamp(now), git.short_sha);
    DeployVersion {
        id,
        release,
        release_source,
        git,
    }
}

#[cfg(test)]
mod tests {
    use super::utc_stamp;

    #[test]
    fn stamp_formats_known_epochs() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        // 2026-07-30T15:12:30Z
        assert_eq!(utc_stamp(1_785_424_350), "20260730T151230Z");
    }
}

/// Scratch space for an app's build artifacts: `<temp>/deliver/<app>`.
/// Per-run subdirectories keep concurrent deploys apart.
pub fn scratch_root(app: &str) -> std::path::PathBuf {
    std::env::temp_dir().join("deliver").join(app)
}

pub fn run_scratch(app: &str, deploy_id: &str) -> std::path::PathBuf {
    scratch_root(app).join(deploy_id)
}

/// Outcome of tagging a successful deploy.
pub struct TagResult {
    pub name: String,
    pub created: bool,
    pub pushed: bool,
    pub note: Option<String>,
}

/// Tag the commit that shipped — `version.git.sha`, named explicitly, since a
/// release built from a clean copy of a commit need not be HEAD's. Idempotent:
/// an existing tag on the same commit is reported, not recreated; on a
/// *different* commit it's an error rather than a silent move, since tags are
/// how you answer "what shipped?".
pub fn tag_release(
    root: &Path,
    version: &DeployVersion,
    cfg: &crate::config::TagConfig,
) -> Result<TagResult, String> {
    if version.git.dirty {
        return Err(
            "working tree is dirty — refusing to tag a commit that isn't what shipped".into(),
        );
    }
    let name = tag_name(version, Some(cfg));

    // Already tagged? Checked up front by `check_tag`, before anything ships;
    // this is the last line, for a tag created while the release was running.
    if let Some(existing) = git(root, &["rev-list", "-n", "1", &name]) {
        if existing != version.git.sha {
            return Err(format!(
                "tag {name} already exists on a different commit ({}) — pick another name",
                &existing[..7.min(existing.len())]
            ));
        }
        let mut pushed = false;
        let mut note = Some("already tagged".into());
        if cfg.push {
            let remote = cfg.remote.clone().unwrap_or_else(|| "origin".into());
            let out = git_command(root)
                .args(["push", &remote, &name])
                .output()
                .map_err(|e| format!("git push failed: {e}"))?;
            if out.status.success() {
                pushed = true;
                note = Some("existing local tag pushed".into());
            } else {
                note = Some(format!(
                    "tag exists locally but push failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        return Ok(TagResult {
            name,
            created: false,
            pushed,
            note,
        });
    }

    let mut args: Vec<String> = vec!["tag".into()];
    if cfg.annotate {
        args.push("-a".into());
        args.push(name.clone());
        args.push("-m".into());
        args.push(format!(
            "{} (deploy {})",
            version.release_display(),
            version.id
        ));
    } else {
        args.push(name.clone());
    }
    args.push(version.git.sha.clone());
    let out = git_command(root)
        .args(&args)
        .output()
        .map_err(|e| format!("git tag failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git tag failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let mut pushed = false;
    let mut note = None;
    if cfg.push {
        let remote = cfg.remote.clone().unwrap_or_else(|| "origin".into());
        let out = git_command(root)
            .args(["push", &remote, &name])
            .output()
            .map_err(|e| format!("git push failed: {e}"))?;
        if out.status.success() {
            pushed = true;
        } else {
            // The deploy already succeeded; a failed push isn't fatal.
            note = Some(format!(
                "tag created locally but push failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(TagResult {
        name,
        created: true,
        pushed,
        note,
    })
}

/// The tag a release gets, rendered exactly as `tag_release` renders it:
/// the `tag.name` template (default `{release}`) over this release.
pub fn tag_name(version: &DeployVersion, cfg: Option<&crate::config::TagConfig>) -> String {
    cfg.and_then(|c| c.name.clone())
        .unwrap_or_else(|| "{release}".to_string())
        .replace("{version}", &version.marketing_version())
        .replace("{release}", &version.release_display())
        .replace("{deploy}", &version.id)
        .replace("{sha}", &version.git.short_sha)
}

/// The commit a local tag points at, if the tag exists.
pub fn tag_commit(root: &Path, name: &str) -> Option<String> {
    git(root, &["rev-list", "-n", "1", &format!("refs/tags/{name}")])
}

fn short(sha: &str) -> &str {
    &sha[..7.min(sha.len())]
}

/// Where a tag of this name already sits, when that is not HEAD.
#[derive(Debug, Clone, PartialEq)]
pub enum TagClash {
    /// In this clone, on another commit.
    Local { commit: String },
    /// On the configured remote, on another commit, and not fetched.
    Remote { remote: String, commit: String },
}

impl TagClash {
    /// Why the release number cannot be used, and what to do instead.
    pub fn refusal(&self, name: &str) -> String {
        match self {
            TagClash::Local { commit } => {
                format!(
                    "tag {name} already exists on {} — pick another version",
                    short(commit)
                )
            }
            // `deploy --version` releases the commit a tag names, but only a
            // tag this clone has: what the remote's copy names is not here.
            TagClash::Remote { remote, commit } => format!(
                "tag {name} already exists on {remote} ({}) — run git fetch --tags to release \
                 that commit, or pick another version",
                short(commit)
            ),
        }
    }
}

/// What asking git about a release's tag found.
#[derive(Debug, Default)]
pub struct TagCheck {
    pub clash: Option<TagClash>,
    /// The remote could not be asked; the run goes on without that answer.
    pub warning: Option<String>,
}

/// Ask, before anything ships, whether `name` is free to tag `head` with. A
/// tag already on `head` is fine (`tag_release` reports it rather than
/// recreating it). When `tag.push` is set the remote is asked once as well,
/// since a tag a colleague pushed is invisible here until a fetch; a remote
/// that does not answer is a warning, not a refusal.
pub fn check_tag(
    root: &Path,
    name: &str,
    head: &str,
    cfg: Option<&crate::config::TagConfig>,
) -> TagCheck {
    if let Some(commit) = tag_commit(root, name) {
        if commit != head {
            return TagCheck {
                clash: Some(TagClash::Local { commit }),
                warning: None,
            };
        }
    }
    let Some(cfg) = cfg.filter(|c| c.push) else {
        return TagCheck::default();
    };
    let remote = cfg.remote.clone().unwrap_or_else(|| "origin".into());
    let out = git_command(root)
        .args(["ls-remote", "--tags", &remote])
        // Both spellings: the tag itself, and the commit an annotated tag
        // names (`^{}`), which a pattern on the bare name does not match.
        .arg(format!("refs/tags/{name}"))
        .arg(format!("refs/tags/{name}^{{}}"))
        .output();
    let out = match out {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            let why = String::from_utf8_lossy(&out.stderr);
            return TagCheck {
                clash: None,
                warning: Some(format!(
                    "could not ask {remote} whether tag {name} exists: {}",
                    why.lines().next().unwrap_or("git ls-remote failed").trim()
                )),
            };
        }
        Err(e) => {
            return TagCheck {
                clash: None,
                warning: Some(format!(
                    "could not ask {remote} whether tag {name} exists: {e}"
                )),
            }
        }
    };
    // An annotated tag lists twice: the tag object, then the commit it names
    // (`refs/tags/<name>^{}`). The commit is what a release is.
    let listing = String::from_utf8_lossy(&out.stdout);
    let mut tag_object = None;
    let mut peeled = None;
    for line in listing.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sha), Some(r)) = (parts.next(), parts.next()) else {
            continue;
        };
        if r == format!("refs/tags/{name}^{{}}") {
            peeled = Some(sha.to_string());
        } else if r == format!("refs/tags/{name}") {
            tag_object = Some(sha.to_string());
        }
    }
    match peeled.or(tag_object) {
        Some(commit) if commit != head => TagCheck {
            clash: Some(TagClash::Remote { remote, commit }),
            warning: None,
        },
        _ => TagCheck::default(),
    }
}

/// One version the prompt offers: the bump kind, the bare number, and — when
/// the first candidate of that kind was taken — why this is the one offered.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub kind: &'static str,
    pub version: String,
    pub note: Option<String>,
}

/// Patch, minor and major bumps off `previous`, each advanced past any number
/// whose tag already exists. `taken` answers for a bare version with the tag
/// name and the commit it is on.
pub fn offer_bumps(
    previous: &SemVer,
    taken: &dyn Fn(&str) -> Option<(String, String)>,
) -> Vec<Offer> {
    [
        ("patch", Bump::Patch),
        ("minor", Bump::Minor),
        ("major", Bump::Major),
    ]
    .into_iter()
    .map(|(kind, bump)| {
        let mut candidate = previous.bump(bump);
        let mut skipped: Vec<(String, String)> = Vec::new();
        // Bounded: a project with a hundred consecutive taken numbers of one
        // kind gets the custom option, not a hang.
        while skipped.len() < 100 {
            let Some(hit) = taken(&candidate) else { break };
            skipped.push(hit);
            // The next number of the same kind.
            candidate = match SemVer::parse(&format!("{}{candidate}", previous.prefix)) {
                Some(next) => next.bump(bump),
                None => break,
            };
        }
        let note = match skipped.as_slice() {
            [] => None,
            [(name, commit)] => Some(format!("{name} is already on {}", short(commit))),
            [(first, _), .., (last, _)] => Some(format!("{first} … {last} are already tagged")),
        };
        Offer {
            kind,
            version: candidate,
            note,
        }
    })
    .collect()
}

/// The most recent tag reachable from HEAD (the previous release), if any.
pub fn previous_tag(root: &Path) -> Option<String> {
    git(root, &["describe", "--tags", "--abbrev=0"])
}

/// A semantic version parsed out of a tag, keeping any prefix (`v`) so new tags
/// match the repo's existing convention.
#[derive(Debug, Clone, PartialEq)]
pub struct SemVer {
    pub prefix: String,
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub fn parse(tag: &str) -> Option<Self> {
        let (prefix, rest) = match tag.strip_prefix('v') {
            Some(rest) => ("v".to_string(), rest),
            None => (String::new(), tag),
        };
        // Ignore any pre-release/build suffix when bumping.
        let core = rest.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().unwrap_or("0").parse().ok()?;
        let patch = parts.next().unwrap_or("0").parse().ok()?;
        Some(Self {
            prefix,
            major,
            minor,
            patch,
        })
    }

    /// The bare version (no prefix) — the tag name template adds that back.
    pub fn bump(&self, kind: Bump) -> String {
        match kind {
            Bump::Major => format!("{}.0.0", self.major + 1),
            Bump::Minor => format!("{}.{}.0", self.major, self.minor + 1),
            Bump::Patch => format!("{}.{}.{}", self.major, self.minor, self.patch + 1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bump {
    Major,
    Minor,
    Patch,
}

#[cfg(test)]
mod version_choice_tests {
    use super::{Bump, SemVer};

    #[test]
    fn parses_and_bumps() {
        let v = SemVer::parse("v1.4.9").unwrap();
        assert_eq!(v.prefix, "v");
        assert_eq!(v.bump(Bump::Patch), "1.4.10");
        assert_eq!(v.bump(Bump::Minor), "1.5.0");
        assert_eq!(v.bump(Bump::Major), "2.0.0");
    }

    #[test]
    fn keeps_an_unprefixed_convention() {
        let v = SemVer::parse("0.2.0").unwrap();
        assert_eq!(v.prefix, "");
        assert_eq!(v.bump(Bump::Minor), "0.3.0");
    }

    #[test]
    fn tolerates_prerelease_suffixes_and_short_forms() {
        assert_eq!(
            SemVer::parse("v2.1.0-rc.1").unwrap().bump(Bump::Patch),
            "2.1.1"
        );
        assert_eq!(SemVer::parse("v3").unwrap().bump(Bump::Minor), "3.1.0");
    }

    #[test]
    fn rejects_non_versions() {
        assert!(SemVer::parse("nightly").is_none());
    }
}

#[cfg(test)]
mod tag_check_tests {
    use super::{check_tag, offer_bumps, tag_commit, tag_name, SemVer, TagClash};
    use crate::config::TagConfig;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn git(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Two commits: the first tagged `v1.0.0`; HEAD on the second, untagged.
    fn repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deliver-tagcheck-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        git(&dir, &["config", "user.email", "t@example.com"]);
        git(&dir, &["config", "user.name", "T"]);
        std::fs::write(dir.join("a"), "a").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "one"]);
        git(&dir, &["tag", "v1.0.0"]);
        std::fs::write(dir.join("b"), "b").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "two"]);
        dir
    }

    fn head(dir: &Path) -> String {
        git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn a_tag_on_another_commit_is_a_local_clash_and_one_on_head_is_not() {
        let dir = repo("local");
        let first = git(&dir, &["rev-parse", "HEAD~1"]);
        let check = check_tag(&dir, "v1.0.0", &head(&dir), None);
        assert_eq!(check.clash, Some(TagClash::Local { commit: first }));
        assert!(check.warning.is_none());
        git(&dir, &["tag", "v1.0.1"]);
        let check = check_tag(&dir, "v1.0.1", &head(&dir), None);
        assert_eq!(check.clash, None);
        let check = check_tag(&dir, "v9.9.9", &head(&dir), None);
        assert_eq!(check.clash, None);
        assert_eq!(tag_commit(&dir, "v9.9.9"), None);
    }

    #[test]
    fn a_tag_held_only_by_origin_is_a_remote_clash_when_pushing() {
        let dir = repo("remote");
        let origin = std::env::temp_dir().join("deliver-tagcheck-remote-origin");
        let _ = std::fs::remove_dir_all(&origin);
        git(&dir, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(&dir, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&dir, &["push", "-q", "origin", "HEAD"]);
        let first = git(&dir, &["rev-parse", "HEAD~1"]);
        // An annotated tag, so ls-remote lists the tag object and the peeled commit.
        git(&dir, &["tag", "-a", "v1.0.1", "-m", "v1.0.1", &first]);
        git(&dir, &["push", "-q", "origin", "v1.0.1"]);
        git(&dir, &["tag", "-d", "v1.0.1"]);

        let push = TagConfig {
            enabled: true,
            push: true,
            ..TagConfig::default()
        };
        let check = check_tag(&dir, "v1.0.1", &head(&dir), Some(&push));
        assert_eq!(
            check.clash,
            Some(TagClash::Remote {
                remote: "origin".into(),
                commit: first.clone()
            })
        );
        assert!(check.clash.unwrap().refusal("v1.0.1").starts_with(&format!(
            "tag v1.0.1 already exists on origin ({})",
            &first[..7]
        )));

        // Without `push`, origin is not asked.
        let local_only = TagConfig {
            enabled: true,
            ..TagConfig::default()
        };
        assert_eq!(
            check_tag(&dir, "v1.0.1", &head(&dir), Some(&local_only)).clash,
            None
        );

        // A remote that does not answer is a warning, and the run goes on.
        let elsewhere = TagConfig {
            enabled: true,
            push: true,
            remote: Some("nowhere".into()),
            ..TagConfig::default()
        };
        let check = check_tag(&dir, "v1.0.1", &head(&dir), Some(&elsewhere));
        assert_eq!(check.clash, None);
        assert!(check.warning.unwrap().contains("could not ask nowhere"));
    }

    #[test]
    fn the_name_checked_is_the_templated_one() {
        let dir = repo("template");
        let v = super::DeployVersion {
            id: "20260101T000000Z-abc1234".into(),
            release: Some("v1.0.1".into()),
            release_source: "argument",
            git: super::git_info(&dir),
        };
        let cfg = TagConfig {
            enabled: true,
            name: Some("release-{version}".into()),
            ..TagConfig::default()
        };
        assert_eq!(tag_name(&v, Some(&cfg)), "release-1.0.1");
        assert_eq!(tag_name(&v, None), "v1.0.1");
    }

    #[test]
    fn a_release_commit_must_be_on_the_branch_and_pushed_wherever_head_is() {
        use super::release_gate;
        use crate::config::VersioningConfig;
        let dir = repo("gate");
        git(&dir, &["branch", "-M", "main"]);
        let origin = std::env::temp_dir().join("deliver-tagcheck-gate-origin");
        let _ = std::fs::remove_dir_all(&origin);
        git(&dir, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(&dir, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&dir, &["push", "-q", "-u", "origin", "main"]);
        let pushed = head(&dir);
        // An unpushed commit on main, then a feature branch with a dirty tree.
        std::fs::write(dir.join("c"), "c").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "three"]);
        let unpushed = head(&dir);
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("d"), "d").unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-qm", "four"]);
        let feature = head(&dir);
        std::fs::write(dir.join("a"), "dirty").unwrap();

        let rules = VersioningConfig {
            require_clean: true,
            require_pushed: true,
            branch: Some("main".into()),
            ..VersioningConfig::default()
        };
        assert_eq!(release_gate(&dir, Some(&rules), &pushed, false), Ok(()));
        assert!(release_gate(&dir, Some(&rules), &unpushed, false)
            .unwrap_err()
            .contains("is not on origin/main — push it"));
        assert!(release_gate(&dir, Some(&rules), &feature, false)
            .unwrap_err()
            .contains("is not on main"));
        // Building in place, the rules are still about the checkout.
        assert!(release_gate(&dir, Some(&rules), &pushed, true)
            .unwrap_err()
            .contains("working tree is dirty"));

        let anywhere = VersioningConfig {
            require_pushed: true,
            ..VersioningConfig::default()
        };
        assert_eq!(release_gate(&dir, Some(&anywhere), &pushed, false), Ok(()));
        assert!(release_gate(&dir, Some(&anywhere), &feature, false)
            .unwrap_err()
            .contains("not on any pushed branch"));
    }

    #[test]
    fn offers_skip_taken_numbers_and_say_why() {
        let previous = SemVer::parse("v1.0.0").unwrap();
        let taken = |bare: &str| match bare {
            "1.0.1" => Some(("v1.0.1".to_string(), "d67382e0000".to_string())),
            "1.1.0" => Some(("v1.1.0".to_string(), "aaaaaaa0000".to_string())),
            "1.2.0" => Some(("v1.2.0".to_string(), "bbbbbbb0000".to_string())),
            _ => None,
        };
        let offers = offer_bumps(&previous, &taken);
        assert_eq!(offers[0].version, "1.0.2");
        assert_eq!(
            offers[0].note.as_deref(),
            Some("v1.0.1 is already on d67382e")
        );
        assert_eq!(offers[1].version, "1.3.0");
        assert_eq!(
            offers[1].note.as_deref(),
            Some("v1.1.0 … v1.2.0 are already tagged")
        );
        assert_eq!(offers[2].version, "2.0.0");
        assert_eq!(offers[2].note, None);
    }

    #[test]
    fn git_command_disables_fsmonitor() {
        let root = Path::new("/tmp/deliver-fsmonitor-unit");
        let cmd = super::git_command(root);
        assert_eq!(cmd.get_program(), "git");
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec![
                std::ffi::OsStr::new("-C"),
                root.as_os_str(),
                std::ffi::OsStr::new("-c"),
                std::ffi::OsStr::new("core.fsmonitor=false"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_helpers_disable_core_fsmonitor_on_repos_with_fsmonitor_configured() {
        use std::os::unix::fs::PermissionsExt;

        let dir = repo("fsmonitor-helpers");
        let first = git(&dir, &["rev-parse", "HEAD~1"]);
        let current = head(&dir);

        // Configure a local core.fsmonitor hook that records any invocation.
        let sentinel = dir.join(".fsmonitor-invoked");
        let hook = dir.join(".git/fsmonitor-hook.sh");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\necho invoked > '{}'\nexit 1\n",
                sentinel.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&dir, &["config", "core.fsmonitor", hook.to_str().unwrap()]);

        // Also create an ignored dotenv file so Resolver::file_hygiene exercises git ls-files + check-ignore.
        std::fs::write(dir.join(".gitignore"), ".env.local\n").unwrap();
        std::fs::write(dir.join(".env.local"), "SECRET=1\n").unwrap();

        // 1. version helpers
        let info = super::git_info(&dir);
        assert_eq!(info.sha, current);
        assert!(info.dirty);
        assert_eq!(super::head_commit(&dir).as_deref(), Some(current.as_str()));
        assert_eq!(tag_commit(&dir, "v1.0.0").as_deref(), Some(first.as_str()));
        let check = check_tag(&dir, "v1.0.0", &current, None);
        assert_eq!(
            check.clash,
            Some(TagClash::Local {
                commit: first.clone()
            })
        );

        // 2. source helpers (repo_prefix, worktree Export create/drop, prune)
        assert_eq!(crate::source::repo_prefix(&dir).as_deref(), Some(""));
        let export_dir = std::env::temp_dir().join("deliver-fsmonitor-export");
        {
            let export = crate::source::Export::create(&dir, &current, &export_dir).unwrap();
            assert!(export.root.join("b").exists());
        }
        crate::source::prune(&dir);

        // 3. shipping helper
        match crate::shipping::range(&dir, &first, &current) {
            crate::shipping::Range::Known { ahead, behind } => {
                assert_eq!(ahead.len(), 1);
                assert_eq!(behind, 0);
            }
            other => panic!("expected known shipping range, got {other:?}"),
        }

        // 4. secrets::resolve::Resolver::file_hygiene
        let resolver = crate::secrets::resolve::Resolver::new(
            vec![crate::secrets::resolve::Provider::File {
                path: ".env.local".into(),
            }],
            &dir,
        );
        assert!(resolver.file_hygiene().is_empty());

        assert!(
            !sentinel.exists(),
            "core.fsmonitor hook should never be invoked by Delivery Boy git helpers"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&export_dir);
    }
}
