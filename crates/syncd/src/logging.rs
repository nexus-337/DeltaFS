//! Logging initialisation: rotating JSON file logger + D-Bus desktop alerts.
//!
//! ## Log format
//!
//! All log records are written as newline-delimited JSON using
//! `tracing_subscriber`'s `fmt::Layer` with `json()` formatting.  This makes
//! logs machine-parseable (e.g. with `jq`) while remaining human-readable
//! with `jq . < syncd.log`.
//!
//! ## Rotation
//!
//! [`file_rotate::FileRotate`] rotates when the active log file exceeds
//! `max_size_bytes`, keeps up to `max_archives` old files, and gzip-compresses
//! every rotated archive immediately (`Compression::OnRotate`).
//!
//! ## Desktop notifications
//!
//! [`desktop_alert`] fires a non-blocking `notify-rust` notification via D-Bus.
//! It is always best-effort: failures are silently discarded so they never
//! affect the daemon's main path.

use anyhow::Context;
use file_rotate::{
    compression::Compression,
    suffix::{AppendTimestamp, FileLimit},
    ContentLimit, FileRotate,
};
use std::{
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};
use tracing_subscriber::{
    fmt::{self, MakeWriter},
    layer::SubscriberExt,
    util::SubscriberInitExt,
    EnvFilter,
};

// ─────────────────────────────────────────────
// Rotating file writer (MakeWriter impl)
// ─────────────────────────────────────────────

/// Thread-safe wrapper around `FileRotate` that implements
/// `tracing_subscriber::fmt::MakeWriter`.
#[derive(Clone)]
pub struct RotatingFileWriter {
    inner: Arc<Mutex<FileRotate<AppendTimestamp>>>,
}

impl RotatingFileWriter {
    fn new(
        log_path: impl AsRef<Path>,
        max_size_bytes: u64,
        max_archives: usize,
    ) -> anyhow::Result<Self> {
        let rotator = FileRotate::new(
            log_path.as_ref(),
            AppendTimestamp::default(FileLimit::MaxFiles(max_archives)),
            ContentLimit::BytesSurpassed(max_size_bytes as usize),
            // Compress every rotated archive with gzip immediately.
            // `OnRotate(0)` means "compress all old files, keep 0 uncompressed".
            Compression::OnRotate(0),
            #[cfg(unix)]
            None,
        );
        Ok(Self {
            inner: Arc::new(Mutex::new(rotator)),
        })
    }
}

/// A locked guard that implements `std::io::Write` for a single log line.
pub struct LockedRotatingFile<'a>(std::sync::MutexGuard<'a, FileRotate<AppendTimestamp>>);

impl Write for LockedRotatingFile<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl<'a> MakeWriter<'a> for RotatingFileWriter {
    type Writer = LockedRotatingFile<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        LockedRotatingFile(self.inner.lock().expect("log writer mutex poisoned"))
    }
}

// ─────────────────────────────────────────────
// Public API
// ─────────────────────────────────────────────

/// Initialise the global `tracing` subscriber.
///
/// Installs two layers:
/// 1. **Rotating JSON file** at `{log_dir}/syncd.log` — machine-parseable,
///    gzip-compressed archives.
/// 2. **Stderr** — human-readable, respects `RUST_LOG` env var.
///
/// Must be called once at daemon startup before any `tracing` macros fire.
pub fn init_logging(
    log_dir: &Path,
    max_size_bytes: u64,
    max_archives: usize,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(log_dir)
        .with_context(|| format!("creating log dir {}", log_dir.display()))?;

    let log_path = log_dir.join("syncd.log");

    let file_writer =
        RotatingFileWriter::new(&log_path, max_size_bytes, max_archives)
            .context("creating rotating log writer")?;

    // File layer — JSON, all events regardless of level
    let file_layer = fmt::layer()
        .json()
        .with_writer(file_writer)
        .with_ansi(false);

    // Stderr layer — pretty, filtered by RUST_LOG (default: info)
    let stderr_layer = fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(true);

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .init();

    tracing::info!(
        log_path = %log_path.display(),
        max_size_bytes,
        max_archives,
        "logging initialised"
    );
    Ok(())
}

/// Fire a D-Bus desktop notification asynchronously (best-effort).
///
/// Spawns a `tokio::task::spawn_blocking` task so the caller is never blocked.
/// Any error (D-Bus unavailable, Wayland sandbox, etc.) is silently discarded.
///
/// `critical` → `Urgency::Critical` with no timeout;
/// `!critical` → `Urgency::Normal` with 8 s timeout.
pub fn desktop_alert(summary: impl Into<String>, body: impl Into<String>, critical: bool) {
    let summary = summary.into();
    let body = body.into();

    tokio::task::spawn_blocking(move || {
        let mut n = notify_rust::Notification::new();
        n.summary(&summary).body(&body).appname("syncd");

        if critical {
            n.urgency(notify_rust::Urgency::Critical)
                .timeout(notify_rust::Timeout::Never);
        } else {
            n.urgency(notify_rust::Urgency::Normal)
                .timeout(notify_rust::Timeout::Milliseconds(8_000));
        }

        if let Err(e) = n.show() {
            // Best-effort only — don't crash if D-Bus is unavailable
            tracing::debug!("desktop notification failed (non-fatal): {}", e);
        }
    });
}
