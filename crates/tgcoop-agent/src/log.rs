//! Agent log: one line per event, to the file named by `TGCOOP_LOG`, else to stderr.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOG_ENV: &str = "TGCOOP_LOG";

static SINK: OnceLock<Option<Mutex<File>>> = OnceLock::new();

fn sink() -> &'static Option<Mutex<File>> {
    SINK.get_or_init(|| {
        let path = std::env::var_os(LOG_ENV)?;
        OpenOptions::new().create(true).append(true).open(path).ok().map(Mutex::new)
    })
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

pub fn line(msg: &str) {
    let text = format!("{} tgcoop[{}] {msg}\n", now_ms(), std::process::id());
    match sink() {
        Some(file) => {
            if let Ok(mut f) = file.lock() {
                let _ = f.write_all(text.as_bytes());
            }
        }
        None => eprint!("{text}"),
    }
}
