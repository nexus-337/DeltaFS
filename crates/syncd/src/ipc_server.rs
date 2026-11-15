//! Unix-domain-socket IPC server.
//!
//! Listens on the configured `socket_path`, accepts connections from
//! `syncctl`, and dispatches [`IpcRequest`]s to the daemon state.
//!
//! ## Protocol
//!
//! Each message is framed with a 4-byte big-endian length prefix followed by
//! a JSON body (see `sync_common::ipc` for codec details).
//!
//! ## `SubscribeTelemetry`
//!
//! When a client sends `IpcRequest::SubscribeTelemetry`, the connection is kept
//! alive and the handler sends `IpcResponse::TelemetryUpdate` whenever the
//! supervisor publishes a new [`TelemetrySnapshot`] through the shared
//! [`watch::Sender`].  The stream ends when the client disconnects or the
//! daemon shuts down (`IpcResponse::ServerShuttingDown` is sent first).

use std::sync::Arc;
use std::path::PathBuf;

use futures::{SinkExt, StreamExt};
use sync_common::{
    ipc::{framed_split, IpcErrorCode, IpcRequest, IpcResponse},
    state::TelemetrySnapshot,
};
use tokio::{net::UnixListener, sync::mpsc, sync::watch};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::db;
use sqlx::SqlitePool;

// ─────────────────────────────────────────────
// Typed aliases for the framed halves
// ─────────────────────────────────────────────

type ServerSink = tokio_util::codec::FramedWrite<
    tokio::net::unix::OwnedWriteHalf,
    sync_common::ipc::IpcResponseCodec,
>;
type ServerStream = tokio_util::codec::FramedRead<
    tokio::net::unix::OwnedReadHalf,
    sync_common::ipc::IpcRequestCodec,
>;

// ─────────────────────────────────────────────
// Server entrypoint
// ─────────────────────────────────────────────

/// Spawn the IPC server task.
///
/// - `socket_path`   — where to bind the `UnixListener`.
/// - `pool`          — SQLite pool for handling pause/resume mutations.
/// - `telemetry_tx`  — supervisor publishes snapshots here; clients subscribe.
/// - `cancel`        — cancels the listener and all active handlers.
pub fn spawn_ipc_server(
    socket_path: PathBuf,
    pool: SqlitePool,
    telemetry_tx: Arc<watch::Sender<TelemetrySnapshot>>,
    hup_tx: mpsc::Sender<()>,
    bw_limit_tx: watch::Sender<u64>,
    flush_tx: mpsc::Sender<tokio::sync::oneshot::Sender<String>>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Remove stale socket from a previous (crashed) run
        let _ = tokio::fs::remove_file(&socket_path).await;

        let listener = match UnixListener::bind(&socket_path) {
            Ok(l) => {
                info!(path = %socket_path.display(), "IPC server listening");
                l
            }
            Err(e) => {
                error!(path = %socket_path.display(), "failed to bind IPC socket: {}", e);
                return;
            }
        };

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    info!("IPC server shutting down");
                    break;
                }
                result = listener.accept() => {
                    match result {
                        Ok((stream, _addr)) => {
                            let pool = pool.clone();
                            let tx = Arc::clone(&telemetry_tx);
                            let hup = hup_tx.clone();
                            let bw_tx = bw_limit_tx.clone();
                            let fl_tx = flush_tx.clone();
                            let cancel = cancel.clone();
                            tokio::spawn(async move {
                                if let Err(e) =
                                    handle_connection(stream, pool, tx, hup, bw_tx, fl_tx, cancel).await
                                {
                                    debug!("IPC connection closed: {}", e);
                                }
                            });
                        }
                        Err(e) => {
                            warn!("IPC accept error: {}", e);
                        }
                    }
                }
            }
        }

        // Clean up socket file on graceful exit
        let _ = tokio::fs::remove_file(&socket_path).await;
    })
}

// ─────────────────────────────────────────────
// Per-connection handler
// ─────────────────────────────────────────────

async fn handle_connection(
    stream: tokio::net::UnixStream,
    pool: SqlitePool,
    telemetry_tx: Arc<watch::Sender<TelemetrySnapshot>>,
    hup_tx: mpsc::Sender<()>,
    bw_limit_tx: watch::Sender<u64>,
    flush_tx: mpsc::Sender<tokio::sync::oneshot::Sender<String>>,
    cancel: CancellationToken,
) -> anyhow::Result<()> {
    let (mut req_stream, mut sink): (ServerStream, ServerSink) = framed_split(stream);

    while let Some(frame) = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            // Best-effort: tell the client we're going away
            let _ = sink.send(IpcResponse::ServerShuttingDown).await;
            return Ok(());
        }
        frame = req_stream.next() => frame,
    } {
        let request: IpcRequest = match frame {
            Err(e) => {
                debug!("IPC frame decode error: {}", e);
                break;
            }
            Ok(r) => r,
        };

        debug!(?request, "IPC request received");

        match request {
            // ── GetStatus ───────────────────────────────────────────────────
            IpcRequest::GetStatus => {
                let snap = telemetry_tx.borrow().clone();
                sink.send(IpcResponse::StatusSnapshot(snap)).await?;
            }

            // ── SubscribeTelemetry ──────────────────────────────────────────
            IpcRequest::SubscribeTelemetry => {
                stream_telemetry_loop(&mut sink, &telemetry_tx, &cancel).await?;
                return Ok(()); // stream ended — close connection
            }

            // ── Pause ───────────────────────────────────────────────────────
            IpcRequest::Pause { folder_id, duration_secs } => {
                let duration = duration_secs.map(std::time::Duration::from_secs);
                let result = match folder_id {
                    Some(uid) => db::pause_folder(&pool, uid, duration).await,
                    None => {
                        // Pause all folders — load IDs from DB
                        match db::load_all_folders(&pool).await {
                            Err(e) => Err(e),
                            Ok(records) => {
                                let mut last_err = None;
                                for r in records {
                                    if let Err(e) =
                                        db::pause_folder(&pool, r.folder_id, duration).await
                                    {
                                        last_err = Some(e);
                                    }
                                }
                                last_err.map_or(Ok(()), Err)
                            }
                        }
                    }
                };
                match result {
                    Ok(()) => {
                        sink.send(IpcResponse::Ok {
                            message: "paused".to_owned(),
                        })
                        .await?
                    }
                    Err(e) => {
                        sink.send(IpcResponse::Error {
                            code: IpcErrorCode::InternalError,
                            message: e.to_string(),
                        })
                        .await?
                    }
                }
            }

            // ── Resume ──────────────────────────────────────────────────────
            IpcRequest::Resume { folder_id } => {
                let result = match folder_id {
                    Some(uid) => db::resume_folder(&pool, uid).await,
                    None => match db::load_all_folders(&pool).await {
                        Err(e) => Err(e),
                        Ok(records) => {
                            let mut last_err = None;
                            for r in records {
                                if let Err(e) = db::resume_folder(&pool, r.folder_id).await {
                                    last_err = Some(e);
                                }
                            }
                            last_err.map_or(Ok(()), Err)
                        }
                    },
                };
                match result {
                    Ok(()) => {
                        sink.send(IpcResponse::Ok {
                            message: "resumed".to_owned(),
                        })
                        .await?
                    }
                    Err(e) => {
                        sink.send(IpcResponse::Error {
                            code: IpcErrorCode::InternalError,
                            message: e.to_string(),
                        })
                        .await?
                    }
                }
            }

            // ── SetBandwidthLimit ───────────────────────────────────────────
            IpcRequest::SetBandwidthLimit { bytes_per_sec } => {
                info!(bytes_per_sec, "bandwidth limit update requested via IPC");
                let _ = bw_limit_tx.send(bytes_per_sec);
                sink.send(IpcResponse::Ok {
                    message: format!("bandwidth limit set to {} bps", bytes_per_sec),
                })
                .await?
            }

            // ── FlushTransfers ──────────────────────────────────────────────
            IpcRequest::FlushTransfers => {
                info!("transfer flush requested via IPC");
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                if flush_tx.send(reply_tx).await.is_ok() {
                    match reply_rx.await {
                        Ok(msg) => {
                            sink.send(IpcResponse::Ok { message: msg }).await?;
                        }
                        Err(_) => {
                            sink.send(IpcResponse::Error {
                                code: IpcErrorCode::InternalError,
                                message: "flush channel closed before response".to_string(),
                            })
                            .await?;
                        }
                    }
                } else {
                    sink.send(IpcResponse::Error {
                        code: IpcErrorCode::DaemonNotReady,
                        message: "daemon supervisor not accepting flush requests".to_string(),
                    })
                    .await?;
                }
            }

            // ── TriggerScan ─────────────────────────────────────────────────
            IpcRequest::TriggerScan { folder_id } => {
                info!(?folder_id, "reconciliation scan requested via IPC");

                // Wake up supervisor to reload config in case a folder was just added
                let _ = hup_tx.try_send(());

                // Read current config to get folder configs (including exclude patterns)
                let cfg_path = {
                    let base = std::env::var("XDG_CONFIG_HOME")
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|_| {
                            let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
                            std::path::PathBuf::from(home).join(".config")
                        });
                    base.join("syncd").join("config.toml")
                };

                let folders: Vec<sync_common::config::FolderConfig> =
                    if let Ok(raw) = tokio::fs::read_to_string(&cfg_path).await {
                        toml::from_str::<sync_common::config::GlobalConfig>(&raw)
                            .map(|c| c.folders)
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };

                let mut total_enqueued = 0;
                let mut matched = false;
                for fcfg in &folders {
                    if folder_id.is_none() || folder_id == Some(fcfg.id) {
                        matched = true;
                        match crate::reconcile::reconcile_folder(&pool, fcfg).await {
                            Ok(cnt) => total_enqueued += cnt,
                            Err(e) => warn!(folder_id = %fcfg.id, "reconcile error: {}", e),
                        }
                    }
                }

                if !matched && folder_id.is_some() {
                    // Fallback to DB if folder not found in config.toml yet
                    if let Ok(rec) = crate::db::load_folder(&pool, folder_id.unwrap()).await {
                        let fcfg = sync_common::config::FolderConfig {
                            id: rec.folder_id,
                            name: rec.name,
                            local_path: std::path::PathBuf::from(rec.local_path),
                            remote_target: rec.remote_target,
                            mode: rec.mode,
                            exclude_patterns: vec![],
                            empty_folder_protection: true,
                        };
                        if let Ok(cnt) = crate::reconcile::reconcile_folder(&pool, &fcfg).await {
                            total_enqueued += cnt;
                        }
                    }
                }

                sink.send(IpcResponse::Ok {
                    message: format!("Scan complete: queued {} file(s) for sync", total_enqueued),
                })
                .await?
            }
        }
    }

    Ok(())
}

// ─────────────────────────────────────────────
// Telemetry streaming
// ─────────────────────────────────────────────

/// Keep sending `TelemetryUpdate` frames until the client disconnects
/// or `cancel` fires.
async fn stream_telemetry_loop(
    sink: &mut ServerSink,
    telemetry_tx: &watch::Sender<TelemetrySnapshot>,
    cancel: &CancellationToken,
) -> anyhow::Result<()> {
    let mut rx = telemetry_tx.subscribe();

    // Send the current snapshot immediately so the client doesn't have to wait
    {
        let snap = rx.borrow_and_update().clone();
        sink.send(IpcResponse::TelemetryUpdate(snap)).await?;
    }

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = sink.send(IpcResponse::ServerShuttingDown).await;
                break;
            }
            result = rx.changed() => {
                match result {
                    Err(_) => break, // telemetry_tx dropped
                    Ok(()) => {
                        let snap = rx.borrow_and_update().clone();
                        sink.send(IpcResponse::TelemetryUpdate(snap)).await?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sync_common::ipc::client_framed_split;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_ipc_get_status_roundtrip() {
        let dir = tempdir().unwrap();
        let sock_path = dir.path().join("test.sock");
        let pool = crate::db::open_and_migrate(&dir.path().join("test.db")).await.unwrap();

        let (telemetry_tx, _) = watch::channel(TelemetrySnapshot {
            sampled_at: chrono::Utc::now(),
            global_upload_bps: 0,
            configured_bw_limit_bps: 0,
            folders: vec![],
            active_transfers: vec![],
            queued_transfers: vec![],
        });
        let telemetry_tx = Arc::new(telemetry_tx);
        let cancel = CancellationToken::new();

        let (hup_tx, _hup_rx) = mpsc::channel(1);
        let (bw_limit_tx, _bw_limit_rx) = watch::channel(0);
        let (flush_tx, _flush_rx) = mpsc::channel(1);
        let _handle = spawn_ipc_server(sock_path.clone(), pool, telemetry_tx, hup_tx, bw_limit_tx, flush_tx, cancel.clone());

        // Wait briefly for server to bind
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let stream = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
        let (mut resp_stream, mut req_sink) = client_framed_split(stream);

        req_sink.send(IpcRequest::GetStatus).await.unwrap();

        let resp = resp_stream.next().await.unwrap().unwrap();
        assert!(matches!(resp, IpcResponse::StatusSnapshot(_)));

        cancel.cancel();
    }
}
