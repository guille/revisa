//! Startup timeline (`revisa diff --timeline`, dev-tools only): when the
//! startup threads hand over to each other and when each file's diff lands.
//! It only observes; without dev-tools, or until [`start`], nothing is
//! printed. See BENCH.md.

use std::fmt::Write;
use std::sync::Mutex;

#[cfg(feature = "dev-tools")]
static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Turn the timeline on, counting from `t0`.
#[cfg(feature = "dev-tools")]
pub fn start(t0: std::time::Instant) {
    let _ = START.set(t0);
}

/// Milliseconds since the start, if the timeline is on.
#[cfg(feature = "dev-tools")]
fn elapsed_ms() -> Option<f64> {
    START.get().map(|t0| t0.elapsed().as_secs_f64() * 1000.0)
}

#[cfg(not(feature = "dev-tools"))]
fn elapsed_ms() -> Option<f64> {
    None
}

/// A point the run passes once.
pub fn mark(name: &str) {
    if let Some(ms) = elapsed_ms() {
        eprintln!("T {ms:.2} {name}");
    }
}

/// A point passed on every frame; only the first pass is marked.
pub fn mark_once(name: &'static str) {
    if elapsed_ms().is_none() {
        return;
    }
    let first = SEEN.lock().is_ok_and(|mut seen| {
        let new = !seen.contains(&name);
        if new {
            seen.push(name);
        }
        new
    });
    if first {
        mark(name);
    }
}

/// The diff of `file` reached the UI.
pub fn landed(file: usize) {
    if let Some(ms) = elapsed_ms() {
        eprintln!("T {ms:.2} L {file}");
    }
}

/// The files in sidebar order.
pub fn order(files: impl Iterator<Item = usize>) {
    if let Some(ms) = elapsed_ms() {
        let list = files.fold(String::new(), |mut list, file| {
            let _ = write!(list, " {file}");
            list
        });
        eprintln!("T {ms:.2} order{list}");
    }
}
