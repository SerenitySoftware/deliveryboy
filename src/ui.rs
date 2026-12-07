//! Console output: a banner, then one announced phase per stage of the run.
//!
//! Phases mirror docs/deploy-lifecycle.md, so what you see maps onto the
//! documented process: load → compile → preflight → execute → verify → done.
//!
//! Everything here writes to **stderr** except step/plan content, so `--json`
//! output on stdout stays machine-readable.
//!
//! Every message goes through [`crate::secrets::redact::scrub`] on the way out:
//! this is the console boundary, so a resolved secret that reached a message by
//! any route stops here rather than at each caller's discretion.

use crate::secrets::redact::scrub;
use std::time::{Duration, Instant};

/// Once per process, not once per call: a `fleet` run drives the same per-repo
/// commands in a loop, and repeating the version line between repos would push
/// the thing the operator is reading further apart for no information.
pub fn banner() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        eprintln!("Delivery Boy CLI v{}", env!("CARGO_PKG_VERSION"));
    });
}

/// Announce what happens next.
pub fn phase(name: &str) {
    eprintln!("\n▸ {}", scrub(name));
}

/// A fact under the current phase.
pub fn detail(msg: impl AsRef<str>) {
    eprintln!("    {}", scrub(msg.as_ref()));
}

pub fn ok(msg: impl AsRef<str>) {
    eprintln!("    ✓ {}", scrub(msg.as_ref()));
}

pub fn fail(msg: impl AsRef<str>) {
    eprintln!("    ✗ {}", scrub(msg.as_ref()));
}

/// A finding that does not stop the run.
pub fn warn(msg: impl AsRef<str>) {
    eprintln!("    ! {}", scrub(msg.as_ref()));
}

pub fn note(msg: impl AsRef<str>) {
    eprintln!("  {}", scrub(msg.as_ref()));
}

/// Format a wall-clock duration the same way across steps and run summaries.
pub fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        format!("{}m{:02}s", (secs / 60.0) as u64, (secs % 60.0) as u64)
    }
}

/// Wall-clock for a step or the whole run.
pub struct Timer(Instant);

impl Timer {
    pub fn start() -> Self {
        Self(Instant::now())
    }

    pub fn elapsed_duration(&self) -> Duration {
        self.0.elapsed()
    }

    pub fn elapsed(&self) -> String {
        format_duration(self.elapsed_duration())
    }
}
