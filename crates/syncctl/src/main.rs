//! `syncctl` — CLI control & live telemetry dashboard for `syncd`.
//!
//! Communicates with the background daemon over a length-delimited JSON IPC
//! Unix domain socket (`$XDG_RUNTIME_DIR/syncd.sock`).

pub mod tui;

use std::{
    io::Write,
    path::PathBuf,
};

use anyhow::{bail, Context};
use clap::{Parser, Subcommand};
use comfy_table::{
    modifiers::UTF8_ROUND_CORNERS,
    presets::UTF8_FULL,
    Attribute, Cell, CellAlignment, Color, ContentArrangement, Table,
};
use futures::{SinkExt, StreamExt};
use sync_common::{
    ipc::{client_framed_split, IpcRequest, IpcResponse},
    state::{format_bytes, FolderState, FolderStatusReport, TelemetrySnapshot},
};
use tokio::net::UnixStream;
use uuid::Uuid;

// ─────────────────────────────────────────────
// CLI definitions
// ─────────────────────────────────────────────

/// syncctl — CLI control & live telemetry client for syncd
#[derive(Parser, Debug)]
#[command(
    name = "syncctl",
    version,
    about = "Control and monitor the syncd cloud synchronisation daemon"
)]
struct Cli {
    /// Path to syncd IPC socket.
    /// Default: $XDG_RUNTIME_DIR/syncd.sock
    #[arg(long, short = 's', global = true)]
    socket: Option<PathBuf>,

    /// Path to syncd config file.
    /// Default: $XDG_CONFIG_HOME/syncd/config.toml
    #[arg(long, short = 'c', global = true)]
    config: Option<PathBuf>,

    /// Command to execute (defaults to interactive TUI if omitted)
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Interactive full-screen Terminal User Interface (TUI) [default]
    Tui,

    /// Show current status and metrics across all managed folders
    Status {
        /// Output raw JSON instead of the formatted table
        #[arg(long)]
        json: bool,
    },

    /// Live telemetry streaming dashboard
    Watch,

    /// Pause synchronisation for a specific folder or all folders
    Pause {
        /// Folder UUID (pauses all folders if omitted)
        #[arg(long, short = 'f')]
        folder: Option<Uuid>,

        /// Timed pause duration (e.g. "30s", "15m", "2h", "1d"). Indefinite if omitted.
        #[arg(long, short = 'd')]
        duration: Option<String>,
    },

    /// Resume synchronisation for a specific folder or all folders
    Resume {
        /// Folder UUID (resumes all folders if omitted)
        #[arg(long, short = 'f')]
        folder: Option<Uuid>,
    },

    /// Set the global upload bandwidth limit (e.g. "10MB/s", "500KB/s", "0" for unlimited)
    Limit {
        /// Target rate (0 or 'unlimited' removes the cap)
        rate: String,
    },

    /// Trigger an immediate reconciliation walk for one or all folders
    Scan {
        /// Folder UUID (scans all folders if omitted)
        #[arg(long, short = 'f')]
        folder: Option<Uuid>,
    },

    /// Flush all in-flight and queued transfers, reset the queue, and rescan folders from disk
    Flush,

    /// View or update the default remote folder used when adding new sync folders
    DefaultRemote {
        /// Target remote folder (e.g. 'gdrive:Backups' or 's3:mybucket/backups').
        /// If omitted, prints the currently configured default remote folder.
        target: Option<String>,
    },
}

// ─────────────────────────────────────────────
// Socket path resolution
// ─────────────────────────────────────────────

fn default_socket_path() -> PathBuf {
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| {
        let uid = unsafe { libc::getuid() };
        format!("/run/user/{}", uid)
    });
    PathBuf::from(runtime).join("syncd.sock")
}

// ─────────────────────────────────────────────
// Parsing helpers
// ─────────────────────────────────────────────

/// Parse human-readable duration strings like "30s", "15m", "2h", "1d" into seconds.
fn parse_duration_to_secs(input: &str) -> anyhow::Result<u64> {
    let s = input.trim();
    if s.is_empty() {
        bail!("empty duration string");
    }

    if let Ok(secs) = s.parse::<u64>() {
        return Ok(secs);
    }

    let (val_str, unit) = s.split_at(
        s.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(s.len()),
    );
    let val: u64 = val_str
        .parse()
        .with_context(|| format!("invalid numeric value in duration: '{}'", val_str))?;

    let multiplier = match unit.trim().to_lowercase().as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86400,
        other => bail!("unknown duration unit '{}'. Use s, m, h, or d", other),
    };

    Ok(val * multiplier)
}

/// Parse bandwidth limit strings like "10MB/s", "500KB", "1000000", "unlimited", "0".
pub fn parse_bandwidth_bps(input: &str) -> anyhow::Result<u64> {
    let s = input.trim().to_lowercase();
    if s == "0" || s == "unlimited" || s == "none" || s == "off" {
        return Ok(0);
    }

    let clean = s.trim_end_matches("/s").trim_end_matches("ps").trim();
    let split_pos = clean.find(|c: char| !c.is_ascii_digit() && c != '.');

    let (val_str, unit_str) = match split_pos {
        Some(pos) => clean.split_at(pos),
        None => (clean, ""),
    };

    let val: f64 = val_str
        .parse()
        .with_context(|| format!("invalid number in bandwidth string: '{}'", val_str))?;

    let unit = unit_str.trim();
    let multiplier: f64 = match unit {
        "" => {
            // If user enters a bare number (e.g. 10 or 500), treat as KB/s if < 10000, else B/s
            if val < 10_000.0 && val > 0.0 {
                1024.0
            } else {
                1.0
            }
        }
        "b" => 1.0,
        "k" | "kb" => 1_000.0,
        "kib" => 1024.0,
        "m" | "mb" => 1_000_000.0,
        "mib" => 1024.0 * 1024.0,
        "g" | "gb" => 1_000_000_000.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        other => bail!(
            "unknown bandwidth unit '{}'. Supported: B, KB, KiB, MB, MiB, GB, GiB",
            other
        ),
    };

    Ok((val * multiplier).round() as u64)
}

// ─────────────────────────────────────────────
// Connection helper
// ─────────────────────────────────────────────

async fn connect_to_daemon(
    socket_path: &PathBuf,
) -> anyhow::Result<(
    tokio_util::codec::FramedRead<tokio::net::unix::OwnedReadHalf, sync_common::ipc::IpcResponseCodec>,
    tokio_util::codec::FramedWrite<tokio::net::unix::OwnedWriteHalf, sync_common::ipc::IpcRequestCodec>,
)> {
    let stream = UnixStream::connect(socket_path).await.with_context(|| {
        format!(
            "could not connect to syncd at '{}'. Is the daemon running? \
             (Check with: systemctl --user status syncd)",
            socket_path.display()
        )
    })?;
    Ok(client_framed_split(stream))
}

// ─────────────────────────────────────────────
// Rendering helpers
// ─────────────────────────────────────────────

fn colorize_state(state: &FolderState) -> Cell {
    match state {
        FolderState::Watching => Cell::new("Watching")
            .fg(Color::Green)
            .add_attribute(Attribute::Bold),
        FolderState::Debouncing => Cell::new("Debouncing")
            .fg(Color::Blue),
        FolderState::Syncing => Cell::new("Syncing")
            .fg(Color::Cyan)
            .add_attribute(Attribute::Bold),
        FolderState::Paused { until: None } => Cell::new("Paused")
            .fg(Color::Yellow),
        FolderState::Paused { until: Some(until_dt) } => {
            let now = chrono::Utc::now();
            let rem_secs = (*until_dt - now).num_seconds().max(0);
            Cell::new(format!("Paused ({}s rem)", rem_secs))
                .fg(Color::Yellow)
        }
        FolderState::DriveDisconnected => Cell::new("Disconnected")
            .fg(Color::Red)
            .add_attribute(Attribute::Bold),
        FolderState::Error { reason } => Cell::new(format!("Error: {}", reason))
            .fg(Color::Red),
        FolderState::Reconciling => Cell::new("Reconciling")
            .fg(Color::Magenta),
    }
}

fn build_folder_table(folders: &[FolderStatusReport]) -> Table {
    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL)
        .apply_modifier(UTF8_ROUND_CORNERS)
        .set_content_arrangement(ContentArrangement::Dynamic)
        .set_header(vec![
            Cell::new("Name").add_attribute(Attribute::Bold),
            Cell::new("State").add_attribute(Attribute::Bold),
            Cell::new("Pending").add_attribute(Attribute::Bold),
            Cell::new("Baseline").add_attribute(Attribute::Bold),
            Cell::new("Uploaded").add_attribute(Attribute::Bold),
            Cell::new("Freed").add_attribute(Attribute::Bold),
            Cell::new("Lock").add_attribute(Attribute::Bold),
            Cell::new("Local Path").add_attribute(Attribute::Bold),
            Cell::new("Remote Target").add_attribute(Attribute::Bold),
        ]);

    for f in folders {
        let lock_cell = if f.safety_lock_armed {
            Cell::new("ARMED").fg(Color::Red).add_attribute(Attribute::Bold)
        } else {
            Cell::new("OK").fg(Color::DarkGrey)
        };

        table.add_row(vec![
            Cell::new(&f.name).add_attribute(Attribute::Bold),
            colorize_state(&f.state),
            Cell::new(f.pending_tasks.to_string()).set_alignment(CellAlignment::Right),
            Cell::new(f.baseline_file_count.to_string()).set_alignment(CellAlignment::Right),
            Cell::new(format_bytes(f.session_bytes_uploaded)).set_alignment(CellAlignment::Right),
            Cell::new(format_bytes(f.session_bytes_freed)).set_alignment(CellAlignment::Right),
            lock_cell.set_alignment(CellAlignment::Center),
            Cell::new(&f.local_path),
            Cell::new(&f.remote_target),
        ]);
    }

    table
}

fn draw_progress_bar(pct: f64, width: usize) -> String {
    let filled_len = ((pct / 100.0) * width as f64).round() as usize;
    let filled_len = filled_len.min(width);
    let empty_len = width.saturating_sub(filled_len);
    format!(
        "\x1B[32m{}\x1B[0m\x1B[90m{}\x1B[0m",
        "█".repeat(filled_len),
        "░".repeat(empty_len)
    )
}

fn render_telemetry_dashboard(snap: &TelemetrySnapshot) {
    // Clear terminal screen and reset cursor to (1, 1)
    print!("\x1B[2J\x1B[1;1H");

    let bw_limit_str = if snap.configured_bw_limit_bps == 0 {
        "Unlimited".to_string()
    } else {
        format!("{}/s", format_bytes(snap.configured_bw_limit_bps))
    };

    println!(
        "\x1B[1m─── syncd Live Telemetry ──────────────────────────────────────────\x1B[0m"
    );
    println!(
        " Sampled: {} UTC   │   Overall Speed: \x1B[32;1m{}/s\x1B[0m   │   Bandwidth Cap: {}",
        snap.sampled_at.format("%Y-%m-%d %H:%M:%S"),
        format_bytes(snap.global_upload_bps),
        bw_limit_str
    );
    println!(
        " Parallel Uploads In-Flight: \x1B[33;1m{}\x1B[0m   │   Managed Folders: {}",
        snap.active_transfers.len(),
        snap.folders.len()
    );
    println!();

    if !snap.active_transfers.is_empty() {
        println!("\x1B[1;4mActive In-Flight Transfers:\x1B[0m");
        for t in &snap.active_transfers {
            let pct = t.fraction() * 100.0;
            let bar = draw_progress_bar(pct, 20);
            let speed = format!("{}/s", format_bytes(t.upload_bps_ewma as u64));
            let eta = t
                .eta_secs
                .map(|s| format!(" ETA: {:.0}s", s))
                .unwrap_or_else(|| " ETA: --".to_string());
            println!(
                " • [{:>3}] {:<7} [{}] {:>5.1}% ({}/{} @ \x1B[36m{}\x1B[0m{})  {}",
                t.task_id,
                t.op_type,
                bar,
                pct,
                format_bytes(t.bytes_transferred),
                format_bytes(t.total_bytes),
                speed,
                eta,
                t.rel_path
            );
        }
        println!();
    }

    let table = build_folder_table(&snap.folders);
    println!("{}", table);
    println!("\x1B[2mPress Ctrl+C to stop watching.\x1B[0m");
    let _ = std::io::stdout().flush();
}

// ─────────────────────────────────────────────
// Command handlers
// ─────────────────────────────────────────────

async fn handle_status(socket_path: PathBuf, json: bool) -> anyhow::Result<()> {
    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::GetStatus).await?;

    let response = stream
        .next()
        .await
        .context("no response received from daemon")??;

    match response {
        IpcResponse::StatusSnapshot(snap) => {
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                if snap.folders.is_empty() {
                    println!("No folders currently managed by syncd.");
                    return Ok(());
                }
                let table = build_folder_table(&snap.folders);
                println!("{}", table);

                if !snap.active_transfers.is_empty() {
                    println!("\n\x1B[1;4mActive In-Flight Transfers:\x1B[0m");
                    for t in &snap.active_transfers {
                        let pct = t.fraction() * 100.0;
                        let bar = draw_progress_bar(pct, 20);
                        let speed = format!("{}/s", format_bytes(t.upload_bps_ewma as u64));
                        let eta = t
                            .eta_secs
                            .map(|s| format!(" ETA: {:.0}s", s))
                            .unwrap_or_else(|| " ETA: --".to_string());
                        println!(
                            " • [{:>3}] {:<7} [{}] {:>5.1}% ({}/{} @ \x1B[36m{}\x1B[0m{})  {}",
                            t.task_id,
                            t.op_type,
                            bar,
                            pct,
                            format_bytes(t.bytes_transferred),
                            format_bytes(t.total_bytes),
                            speed,
                            eta,
                            t.rel_path
                        );
                    }
                }
            }
        }
        IpcResponse::Error { code, message } => {
            eprintln!("Error ({:?}): {}", code, message);
            std::process::exit(1);
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }

    Ok(())
}

async fn handle_watch(socket_path: PathBuf) -> anyhow::Result<()> {
    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::SubscribeTelemetry).await?;

    while let Some(frame) = stream.next().await {
        match frame? {
            IpcResponse::TelemetryUpdate(snap) => {
                render_telemetry_dashboard(&snap);
            }
            IpcResponse::ServerShuttingDown => {
                println!("\n\x1B[33msyncd daemon is shutting down. Disconnecting.\x1B[0m");
                break;
            }
            IpcResponse::Error { code, message } => {
                eprintln!("\nError from daemon ({:?}): {}", code, message);
                break;
            }
            _ => {}
        }
    }

    Ok(())
}

async fn handle_pause(
    socket_path: PathBuf,
    folder: Option<Uuid>,
    duration: Option<String>,
) -> anyhow::Result<()> {
    let duration_secs = match duration {
        Some(d) => Some(parse_duration_to_secs(&d)?),
        None => None,
    };

    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::Pause {
        folder_id: folder,
        duration_secs,
    })
    .await?;

    let response = stream
        .next()
        .await
        .context("no response received from daemon")??;

    match response {
        IpcResponse::Ok { message } => {
            let dur_msg = duration_secs
                .map(|s| format!(" for {}s", s))
                .unwrap_or_else(|| " indefinitely".to_string());
            let target_msg = folder
                .map(|f| format!("folder {}", f))
                .unwrap_or_else(|| "all folders".to_string());
            println!("✓ Paused {} ({}) [{}]", target_msg, dur_msg, message);
        }
        IpcResponse::Error { code, message } => {
            eprintln!("✗ Error ({:?}): {}", code, message);
            std::process::exit(1);
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }

    Ok(())
}

async fn handle_resume(socket_path: PathBuf, folder: Option<Uuid>) -> anyhow::Result<()> {
    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::Resume { folder_id: folder })
        .await?;

    let response = stream
        .next()
        .await
        .context("no response received from daemon")??;

    match response {
        IpcResponse::Ok { message } => {
            let target_msg = folder
                .map(|f| format!("folder {}", f))
                .unwrap_or_else(|| "all folders".to_string());
            println!("✓ Resumed {} [{}]", target_msg, message);
        }
        IpcResponse::Error { code, message } => {
            eprintln!("✗ Error ({:?}): {}", code, message);
            std::process::exit(1);
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }

    Ok(())
}

async fn handle_limit(socket_path: PathBuf, rate_str: String) -> anyhow::Result<()> {
    let bytes_per_sec = parse_bandwidth_bps(&rate_str)?;

    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::SetBandwidthLimit { bytes_per_sec })
        .await?;

    let response = stream
        .next()
        .await
        .context("no response received from daemon")??;

    match response {
        IpcResponse::Ok { message } => {
            let limit_disp = if bytes_per_sec == 0 {
                "Unlimited".to_string()
            } else {
                format!("{}/s", format_bytes(bytes_per_sec))
            };
            println!("✓ Global bandwidth limit set to {} [{}]", limit_disp, message);
        }
        IpcResponse::Error { code, message } => {
            eprintln!("✗ Error ({:?}): {}", code, message);
            std::process::exit(1);
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }

    Ok(())
}

async fn handle_scan(socket_path: PathBuf, folder: Option<Uuid>) -> anyhow::Result<()> {
    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::TriggerScan { folder_id: folder })
        .await?;

    let response = stream
        .next()
        .await
        .context("no response received from daemon")??;

    match response {
        IpcResponse::Ok { message } => {
            let target_msg = folder
                .map(|f| format!("folder {}", f))
                .unwrap_or_else(|| "all folders".to_string());
            println!("✓ Reconciliation scan initiated for {} [{}]", target_msg, message);
        }
        IpcResponse::Error { code, message } => {
            eprintln!("✗ Error ({:?}): {}", code, message);
            std::process::exit(1);
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }

    Ok(())
}

async fn handle_flush(socket_path: PathBuf) -> anyhow::Result<()> {
    let (mut stream, mut sink) = connect_to_daemon(&socket_path).await?;
    sink.send(IpcRequest::FlushTransfers).await?;

    let response = stream
        .next()
        .await
        .context("no response received from daemon")??;

    match response {
        IpcResponse::Ok { message } => {
            println!("✓ {}", message);
        }
        IpcResponse::Error { code, message } => {
            eprintln!("✗ Error ({:?}): {}", code, message);
            std::process::exit(1);
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }

    Ok(())
}

fn handle_default_remote(config_path: PathBuf, target: Option<String>) -> anyhow::Result<()> {
    let cfg = tui::config_manager::load_config(&config_path)?;
    match target {
        None => {
            println!("Default remote folder: {}", cfg.default_remote_target);
        }
        Some(t) => {
            let trimmed = t.trim().to_string();
            if trimmed.is_empty() {
                bail!("default remote folder cannot be empty");
            }
            tui::config_manager::update_global_settings(
                &config_path,
                None,
                None,
                None,
                None,
                Some(trimmed.clone()),
            )?;
            println!("✓ Default remote folder updated to '{}'", trimmed);
        }
    }
    Ok(())
}

// ─────────────────────────────────────────────
// Main
// ─────────────────────────────────────────────

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let socket_path = cli.socket.unwrap_or_else(default_socket_path);
    let config_path = cli
        .config
        .unwrap_or_else(tui::config_manager::default_config_path);

    match cli.command.unwrap_or(Commands::Tui) {
        Commands::Tui => tui::run_tui(socket_path, config_path).await?,
        Commands::Status { json } => handle_status(socket_path, json).await?,
        Commands::Watch => handle_watch(socket_path).await?,
        Commands::Pause { folder, duration } => handle_pause(socket_path, folder, duration).await?,
        Commands::Resume { folder } => handle_resume(socket_path, folder).await?,
        Commands::Limit { rate } => handle_limit(socket_path, rate).await?,
        Commands::Scan { folder } => handle_scan(socket_path, folder).await?,
        Commands::Flush => handle_flush(socket_path).await?,
        Commands::DefaultRemote { target } => handle_default_remote(config_path, target)?,
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_duration_parsing() {
        assert_eq!(parse_duration_to_secs("45s").unwrap(), 45);
        assert_eq!(parse_duration_to_secs("10m").unwrap(), 600);
        assert_eq!(parse_duration_to_secs("2h").unwrap(), 7200);
        assert_eq!(parse_duration_to_secs("1d").unwrap(), 86400);
        assert_eq!(parse_duration_to_secs("300").unwrap(), 300);
        assert!(parse_duration_to_secs("invalid").is_err());
    }

    #[test]
    fn test_bandwidth_parsing() {
        assert_eq!(parse_bandwidth_bps("0").unwrap(), 0);
        assert_eq!(parse_bandwidth_bps("unlimited").unwrap(), 0);
        assert_eq!(parse_bandwidth_bps("off").unwrap(), 0);
        assert_eq!(parse_bandwidth_bps("500").unwrap(), 500 * 1024);
        assert_eq!(parse_bandwidth_bps("500B").unwrap(), 500);
        assert_eq!(parse_bandwidth_bps("10").unwrap(), 10 * 1024);
        assert_eq!(parse_bandwidth_bps("1KB/s").unwrap(), 1_000);
        assert_eq!(parse_bandwidth_bps("1KiB/s").unwrap(), 1024);
        assert_eq!(parse_bandwidth_bps("10MB/s").unwrap(), 10_000_000);
        assert_eq!(parse_bandwidth_bps("10MiB/s").unwrap(), 10 * 1024 * 1024);
        assert_eq!(parse_bandwidth_bps("2GB/s").unwrap(), 2_000_000_000);
        assert!(parse_bandwidth_bps("foo_bar").is_err());
    }

    #[test]
    fn test_draw_progress_bar() {
        let bar_0 = draw_progress_bar(0.0, 10);
        assert!(bar_0.contains("░░░░░░░░░░"));

        let bar_50 = draw_progress_bar(50.0, 10);
        assert!(bar_50.contains("█████"));
        assert!(bar_50.contains("░░░░░"));

        let bar_100 = draw_progress_bar(100.0, 10);
        assert!(bar_100.contains("██████████"));
    }
}
