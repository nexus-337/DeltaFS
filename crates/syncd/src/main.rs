//! `syncd` daemon entrypoint.
//!
//! ## Startup sequence
//!
//! 1. Parse CLI flags (`--config`, `--log-level`).
//! 2. Load and validate `~/.config/syncd/config.toml`.
//! 3. Initialise rotating JSON logger.
//! 4. Open and migrate the SQLite WAL database.
//! 5. Build the shared event channel (watchers → debouncer).
//! 6. Start the [`Supervisor`] (opens storage backends, starts watchers).
//! 7. Start the [`Debouncer`] actor task.
//! 8. Start the IPC server task.
//! 9. Start the `/proc/self/mountinfo` watcher task.
//! 10. Send `READY=1` to systemd via `$NOTIFY_SOCKET`.
//! 11. Wait for SIGTERM / SIGINT / SIGHUP / IPC shutdown.
//! 12. Graceful shutdown: cancel token propagates to all tasks.

pub mod db;
pub mod debouncer;
pub mod ipc_server;
pub mod logging;
pub mod offload;
pub mod reconcile;
pub mod safety;
pub mod storage;
pub mod supervisor;
pub mod watcher;

use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use sync_common::config::GlobalConfig;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{error, info};

use crate::{
    debouncer::Debouncer,
    ipc_server::spawn_ipc_server,
    safety::spawn_mountinfo_watcher,
    supervisor::Supervisor,
};

// ─────────────────────────────────────────────
// CLI
// ─────────────────────────────────────────────

/// syncd — real-time cloud sync & offload daemon
#[derive(Debug, Parser)]
#[command(name = "syncd", version, about)]
struct Cli {
    /// Path to the TOML config file.
    /// Default: $XDG_CONFIG_HOME/syncd/config.toml
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,

    /// Override log level (trace, debug, info, warn, error).
    /// Takes precedence over RUST_LOG.
    #[arg(long, short = 'l')]
    log_level: Option<String>,
}

// ─────────────────────────────────────────────
// systemd sd_notify
// ─────────────────────────────────────────────

/// Send a datagram to `$NOTIFY_SOCKET` (systemd sd_notify protocol).
/// Best-effort: silently ignored if not running under systemd.
fn sd_notify(message: &str) {
    let Ok(socket_path) = std::env::var("NOTIFY_SOCKET") else {
        return;
    };
    let path = if socket_path.starts_with('@') {
        // Abstract socket — not supported via UnixDatagram path, skip
        return;
    } else {
        socket_path
    };
    if let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() {
        let _ = sock.send_to(message.as_bytes(), &path);
    }
}

// ─────────────────────────────────────────────
// Config loading
// ─────────────────────────────────────────────

fn default_config_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
            PathBuf::from(home).join(".config")
        });
    base.join("syncd").join("config.toml")
}

fn load_config(path: &PathBuf) -> anyhow::Result<GlobalConfig> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading config file {}", path.display()))?;
    let cfg: GlobalConfig =
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    // validate_config returns Vec<ValidationResult>; bail on any error entries
    let results = sync_common::config::validate_config(&cfg);
    let errors: Vec<_> = results
        .iter()
        .filter(|r| matches!(r, sync_common::config::ValidationResult::Error(_)))
        .collect();
    if !errors.is_empty() {
        anyhow::bail!("config validation errors: {:?}", errors);
    }
    Ok(cfg)
}

// ─────────────────────────────────────────────
// Main
// ─────────────────────────────────────────────

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // ── Override RUST_LOG if --log-level was passed ──────────────────────────
    if let Some(ref level) = cli.log_level {
        std::env::set_var("RUST_LOG", level);
    }

    // ── Load config ──────────────────────────────────────────────────────────
    let config_path = cli.config.unwrap_or_else(default_config_path);
    let cfg = match load_config(&config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("syncd: fatal config error: {:#}", e);
            std::process::exit(1);
        }
    };

    // ── Logging ──────────────────────────────────────────────────────────────
    let log_dir = cfg.resolved_log_dir();
    if let Err(e) = logging::init_logging(&log_dir, cfg.log_max_size_bytes, cfg.log_max_archives) {
        eprintln!("syncd: failed to initialise logging: {:#}", e);
        std::process::exit(1);
    }

    info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %config_path.display(),
        "syncd starting"
    );

    // ── Database ─────────────────────────────────────────────────────────────
    let state_dir = cfg.resolved_state_dir();
    tokio::fs::create_dir_all(&state_dir)
        .await
        .with_context(|| format!("creating state dir {}", state_dir.display()))?;
    let db_path = state_dir.join("syncd.db");
    let pool = db::open_and_migrate(&db_path)
        .await
        .context("opening SQLite database")?;
    info!(path = %db_path.display(), "database opened");

    // ── Shared event channel (watchers → debouncer) ──────────────────────────
    let (event_tx, event_rx) = mpsc::unbounded_channel();

    // ── Cancellation token ───────────────────────────────────────────────────
    let cancel = CancellationToken::new();

    // ── Supervisor ───────────────────────────────────────────────────────────
    let (supervisor, telemetry_tx) =
        Supervisor::new(cfg.clone(), pool.clone(), event_tx, cancel.clone())
            .await
            .context("building supervisor")?;

    // ── Debouncer ────────────────────────────────────────────────────────────
    let debouncer = Debouncer::new(
        event_rx,
        pool.clone(),
        cfg.debounce_quiet_ms,
        cfg.debounce_max_wait_ms,
    );
    let debouncer_cancel = cancel.clone();
    let _debouncer_handle = tokio::spawn(async move {
        debouncer.run(debouncer_cancel).await;
    });

    // ── Signal & Reload channel ─────────────────────────────────────────────
    let (hup_tx, hup_rx) = mpsc::channel::<()>(1);
    let (bw_limit_tx, bw_limit_rx) = tokio::sync::watch::channel(cfg.default_bandwidth_limit_bps);
    let (flush_tx, flush_rx) = mpsc::channel::<tokio::sync::oneshot::Sender<String>>(10);

    // ── IPC server ───────────────────────────────────────────────────────────
    let socket_path = cfg.resolved_socket_path();
    if let Some(parent) = socket_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("creating socket dir {}", parent.display()))?;
    }
    let _ipc_handle = spawn_ipc_server(
        socket_path.clone(),
        pool.clone(),
        telemetry_tx,
        hup_tx.clone(),
        bw_limit_tx,
        flush_tx,
        cancel.clone(),
    );
    info!(path = %socket_path.display(), "IPC server started");

    // ── Mountinfo watcher ────────────────────────────────────────────────────
    let mount_rx = spawn_mountinfo_watcher(cancel.clone());

    // ── Signal handling ──────────────────────────────────────────────────────

    let signal_cancel = cancel.clone();
    tokio::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};

        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(e) => {
                error!("SIGTERM handler failed: {}", e);
                return;
            }
        };
        let mut sighup = match signal(SignalKind::hangup()) {
            Ok(s) => s,
            Err(e) => {
                error!("SIGHUP handler failed: {}", e);
                return;
            }
        };

        loop {
            tokio::select! {
                biased;
                _ = tokio::signal::ctrl_c() => {
                    info!("SIGINT received — initiating shutdown");
                    signal_cancel.cancel();
                    break;
                }
                _ = sigterm.recv() => {
                    info!("SIGTERM received — initiating shutdown");
                    signal_cancel.cancel();
                    break;
                }
                _ = sighup.recv() => {
                    info!("SIGHUP received — queuing config reload");
                    // Best-effort — supervisor picks it up on next loop iteration
                    let _ = hup_tx.try_send(());
                }
            }
        }
    });

    // ── systemd READY ────────────────────────────────────────────────────────
    sd_notify("READY=1\nSTATUS=syncd running\n");
    info!("systemd READY=1 sent");

    // ── Supervisor main loop ─────────────────────────────────────────────────
    if let Err(e) = supervisor.run(mount_rx, hup_rx, bw_limit_rx, flush_rx).await {
        error!("supervisor error: {:#}", e);
    }

    // ── Graceful shutdown ─────────────────────────────────────────────────────
    cancel.cancel(); // ensure all tasks see cancellation

    // Give tasks a brief window to drain
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    // Notify systemd we are stopping
    sd_notify("STOPPING=1\n");

    info!("syncd stopped cleanly");
    Ok(())
}
