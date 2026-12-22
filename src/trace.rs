//! Timing spans for finding repeated work (docs/shared-context-plan.md,
//! Phase 1). Off unless `MEDIA_FERRY_TRACE` is set (to anything but `0`);
//! then each span appends one tab-separated line to
//! `<data>/.sony-sync/trace.log` (or the path in `MEDIA_FERRY_TRACE_FILE`):
//!
//! ```text
//! unix_ms  thread  name  ms  rows
//! ```
//!
//! `mark` writes a line with `ms` = `-` to separate user actions. When off, a
//! span costs one atomic load.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

struct Sink {
    file: Mutex<Option<File>>,
}

fn sink() -> Option<&'static Sink> {
    static SINK: OnceLock<Option<Sink>> = OnceLock::new();
    SINK.get_or_init(|| {
        let on = std::env::var("MEDIA_FERRY_TRACE")
            .map(|v| !v.is_empty() && v != "0")
            .unwrap_or(false);
        if !on {
            return None;
        }
        let path = std::env::var_os("MEDIA_FERRY_TRACE_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                crate::paths::data_root()
                    .join(".sony-sync")
                    .join("trace.log")
            });
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let file = OpenOptions::new().create(true).append(true).open(path).ok();
        Some(Sink {
            file: Mutex::new(file),
        })
    })
    .as_ref()
}

pub fn enabled() -> bool {
    sink().is_some()
}

fn write(name: &str, ms: Option<f64>, rows: Option<u64>) {
    let Some(sink) = sink() else { return };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("worker");
    let ms = ms.map(|m| format!("{m:.2}")).unwrap_or_else(|| "-".into());
    let rows = rows.map(|r| r.to_string()).unwrap_or_default();
    let line = format!("{now}\t{thread}\t{name}\t{ms}\t{rows}\n");
    if let Ok(mut file) = sink.file.lock() {
        if let Some(f) = file.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// A boundary in the log: the user action or task that the spans after it
/// belong to.
pub fn mark(name: &str) {
    if enabled() {
        write(name, None, None);
    }
}

/// Times from creation to drop. Set `rows` for how much it read.
#[must_use = "a span times until it is dropped"]
pub struct Span {
    inner: Option<(&'static str, Instant, Option<u64>, f64)>,
}

/// A span named `name`.
pub fn span(name: &'static str) -> Span {
    span_over(name, 0.0)
}

/// A span written only when it took at least `min_ms` (for work run every
/// frame).
pub fn span_over(name: &'static str, min_ms: f64) -> Span {
    Span {
        inner: enabled().then(|| (name, Instant::now(), None, min_ms)),
    }
}

impl Span {
    pub fn rows(&mut self, n: usize) {
        if let Some(inner) = self.inner.as_mut() {
            inner.2 = Some(n as u64);
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some((name, start, rows, min_ms)) = self.inner.take() {
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            if ms >= min_ms {
                write(name, Some(ms), rows);
            }
        }
    }
}
