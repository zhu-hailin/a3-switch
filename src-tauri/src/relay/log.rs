//! Minimal append-only relay log.
//!
//! Transport failures and upstream rejections used to surface only as a client
//! side "disconnected", with nothing recorded on the relay to explain it. This
//! writes one line per request outcome to a file the user can hand over.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Point the logger at `dir/relay.log`. Safe to call once at startup.
pub fn init(dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = LOG_PATH.set(dir.join("relay.log"));
}

/// Record one event. Failures here must never break a request.
pub fn write(line: &str) {
    let stamp = chrono::Local::now().format("%H:%M:%S%.3f");
    let entry = format!("[{stamp}] {line}\n");
    eprintln!("{entry}");
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(entry.as_bytes());
    }
}

/// Record a request outcome with the facts needed to explain it later.
pub fn outcome(route: &str, status: u16, started: std::time::Instant, note: &str) {
    write(&format!(
        "{route} -> {status} in {}ms {note}",
        started.elapsed().as_millis()
    ));
}
