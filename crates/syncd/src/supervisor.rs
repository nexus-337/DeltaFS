//! Supervisor — the central actor that orchestrates all daemon subsystems.
//!
//! ## Responsibilities
//!
//! | Concern | Implementation |
//! |---|---|
//! | Folder lifecycle | Start/stop inotify watchers, enforce config validation |
//! | Live config reload | Diff old vs. new `GlobalConfig`, add/remove/update folders |
//! | Transfer workers | Semaphore-bounded tokio tasks; pull from `transfer_queue` |
//! | Pause management | Tick every second, resume folders whose timer has expired |
//! | Drive disconnect | React to `mountinfo_rx` changes, check `st_dev` per folder |
//! | Telemetry | Publish `TelemetrySnapshot` to IPC clients via `watch::Sender` |
//!
//! ## Concurrency model
//!
//! ```text
//! supervisor::run()          ← tokio::select! event loop
//!   ├─ FolderWatcher[n]     ← one notify thread + bridge per folder
//!   ├─ Debouncer task       ← single tokio task, 250 ms ticker
//!   ├─ Worker tasks         ← up to max_concurrent_transfers parallel
//!   ├─ IPC server task      ← UnixListener + per-connection handlers
//!   └─ MountWatcher task    ← spawn_blocking poll(2) on /proc/self/mountinfo
//! ```

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::Context;
use chrono::Utc;
use sqlx::SqlitePool;
use sync_common::{
    config::{FolderConfig, GlobalConfig, SyncMode},
    state::{FolderState, FolderStatusReport, OpType, TelemetrySnapshot, TransferProgress},
};
use tokio::{
    sync::{mpsc, watch, Semaphore},
    time::{interval, MissedTickBehavior},
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::{
    db,
    logging::desktop_alert,
    offload::{self, TaskContext},
    safety,
    storage::{rclone::RcloneBackend, BandwidthLimiter, CloudStorage},
    watcher::{self, FolderWatcher, WatchEvent},
};

// ─────────────────────────────────────────────
// Per-folder runtime state
// ─────────────────────────────────────────────

struct FolderRuntime {
    cfg: Arc<FolderConfig>,
    /// Dropping this removes all inotify watches for the folder.
    _watcher: FolderWatcher,
    /// Cloud storage backend, built once per folder.
    storage: Arc<dyn CloudStorage>,
    /// Tracks recorded st_dev (None if not yet recorded).
    expected_st_dev: Option<u64>,
    /// Current logical state.
    state: FolderState,
}

// ─────────────────────────────────────────────
// Supervisor
// ─────────────────────────────────────────────

pub struct Supervisor {
    cfg: GlobalConfig,
    pool: SqlitePool,
    folders: HashMap<Uuid, FolderRuntime>,
    /// Shared sender: all folder watchers → single debouncer.
    event_tx: mpsc::UnboundedSender<WatchEvent>,
    /// Controls worker concurrency.
    semaphore: Arc<Semaphore>,
    /// In-flight transfers tracked for live progress and speed telemetry.
    active_transfers: Arc<RwLock<HashMap<i64, TransferProgress>>>,
    /// Cancellation tokens for active worker tasks, keyed by task_id -> (folder_id, token).
    active_task_cancels: Arc<RwLock<HashMap<i64, (Uuid, CancellationToken)>>>,
    /// Active transfer remote control sockets for dynamic bandwidth rebalancing, keyed by task_id -> socket_path.
    active_rc_sockets: Arc<RwLock<HashMap<i64, PathBuf>>>,
    /// Live shared bandwidth limit in bytes/sec.
    current_bandwidth_limit: Arc<std::sync::atomic::AtomicU64>,
    /// IPC clients subscribe to this for live telemetry.
    telemetry_tx: Arc<watch::Sender<TelemetrySnapshot>>,
    /// Keep one receiver alive so the watch channel is never closed.
    _telemetry_rx: watch::Receiver<TelemetrySnapshot>,
    /// Token that cancels the entire daemon.
    cancel: CancellationToken,
}

impl Supervisor {
    /// Build and validate the supervisor from a loaded `GlobalConfig`.
    ///
    /// - Validates config (remote naming collision checks).
    /// - Opens all storage backends.
    /// - Starts folder watchers.
    /// - Runs safety checks (anchor, st_dev).
    pub async fn new(
        cfg: GlobalConfig,
        pool: SqlitePool,
        event_tx: mpsc::UnboundedSender<WatchEvent>,
        cancel: CancellationToken,
    ) -> anyhow::Result<(Self, Arc<watch::Sender<TelemetrySnapshot>>)> {
        let max_transfers = cfg.max_concurrent_transfers.max(1);
        let semaphore = Arc::new(Semaphore::new(max_transfers));
        let active_transfers = Arc::new(RwLock::new(HashMap::new()));
        let active_task_cancels = Arc::new(RwLock::new(HashMap::new()));
        let active_rc_sockets = Arc::new(RwLock::new(HashMap::new()));
        let current_bandwidth_limit = Arc::new(std::sync::atomic::AtomicU64::new(cfg.default_bandwidth_limit_bps));

        let (telemetry_tx, telemetry_rx) = watch::channel(TelemetrySnapshot {
            sampled_at: Utc::now(),
            global_upload_bps: 0,
            configured_bw_limit_bps: 0,
            folders: vec![],
            active_transfers: vec![],
            queued_transfers: vec![],
        });
        let telemetry_tx = Arc::new(telemetry_tx);

        let mut sup = Self {
            cfg,
            pool,
            folders: HashMap::new(),
            event_tx,
            semaphore,
            active_transfers,
            active_task_cancels,
            active_rc_sockets,
            current_bandwidth_limit,
            telemetry_tx: Arc::clone(&telemetry_tx),
            _telemetry_rx: telemetry_rx,
            cancel,
        };

        // Start each configured folder
        let folder_cfgs: Vec<_> = sup.cfg.folders.clone();
        for fcfg in folder_cfgs {
            if let Err(e) = sup.start_folder(Arc::new(fcfg)).await {
                warn!("failed to start folder: {}", e);
            }
        }

        // Check kernel inotify watch limit
        let total_dirs: usize = sup
            .folders
            .values()
            .map(|r| watcher::count_watched_dirs(&r.cfg.local_path))
            .sum();
        watcher::check_inotify_watch_limit(total_dirs);

        sup.publish_telemetry().await;
        Ok((sup, telemetry_tx))
    }
}

/// Send an HTTP POST to rclone's RC unix socket to update its bandwidth limit live.
pub async fn set_rclone_bwlimit(sock_path: &Path, rate_str: &str) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // If socket doesn't exist yet, wait briefly (up to 200ms) for rclone to bind it
    if !sock_path.exists() {
        let mut ready = false;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if sock_path.exists() {
                ready = true;
                break;
            }
        }
        if !ready {
            // Task has not started rclone or has already finished
            return Ok(());
        }
    }

    let mut stream = None;
    for _ in 0..5 {
        match tokio::net::UnixStream::connect(sock_path).await {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused
                || e.kind() == std::io::ErrorKind::NotFound => {
                // rclone process already finished and exited
                return Ok(());
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    let mut stream = match stream {
        Some(s) => s,
        None => return Ok(()),
    };

    let body = format!(r#"{{"rate":"{}"}}"#, rate_str);
    let request = format!(
        "POST /core/bwlimit HTTP/1.1\r\n\
         Host: localhost\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {}",
        body.len(),
        body
    );

    if let Err(e) = stream.write_all(request.as_bytes()).await {
        debug!(sock = %sock_path.display(), error = %e, "rclone RC write skipped");
        return Ok(());
    }

    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp).await;
    debug!(
        sock = %sock_path.display(),
        rate = rate_str,
        "rclone RC bwlimit updated successfully"
    );
    Ok(())
}

/// Dynamically divide the global bandwidth limit among all currently active transfer sockets.
pub async fn rebalance_sockets(
    active_rc_sockets: &Arc<RwLock<HashMap<i64, PathBuf>>>,
    global_limit_bps: u64,
) {
    let sockets: Vec<PathBuf> = if let Ok(map) = active_rc_sockets.read() {
        map.values().cloned().collect()
    } else {
        return;
    };

    let n = sockets.len();
    if n == 0 {
        return;
    }

    let rate_str = if global_limit_bps > 0 {
        let per_worker = (global_limit_bps / n as u64).max(256);
        format!("{}B", per_worker)
    } else {
        "off".to_string()
    };

    info!(
        sockets_count = n,
        global_limit_bps,
        per_worker_rate = %rate_str,
        "rebalancing rclone bandwidth limit across active transfers"
    );

    for sock in sockets {
        let s = sock.clone();
        let r = rate_str.clone();
        tokio::spawn(async move {
            let _ = set_rclone_bwlimit(&s, &r).await;
        });
    }
}

impl Supervisor {
    /// Dynamically rebalance bandwidth across all active rclone processes.
    pub async fn rebalance_bandwidth(&self) {
        let limit = self.current_bandwidth_limit.load(std::sync::atomic::Ordering::Relaxed);
        rebalance_sockets(&self.active_rc_sockets, limit).await;
    }

    // ── Main event loop ──────────────────────────────────────────────────────

    /// Run until `self.cancel` fires.
    pub async fn run(
        mut self,
        mut mount_rx: watch::Receiver<u64>,
        mut hup_rx: tokio::sync::mpsc::Receiver<()>,
        mut bw_limit_rx: watch::Receiver<u64>,
        mut flush_rx: tokio::sync::mpsc::Receiver<tokio::sync::oneshot::Sender<String>>,
    ) -> anyhow::Result<()> {
        // Pause expiry ticker — 1 second
        let mut pause_tick = interval(Duration::from_secs(1));
        pause_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

        // Worker dispatch ticker — 250 ms
        let mut work_tick = interval(Duration::from_millis(250));
        work_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

        info!("supervisor running ({} folders)", self.folders.len());

        loop {
            tokio::select! {
                biased;

                _ = self.cancel.cancelled() => {
                    info!("supervisor: shutdown signal received");
                    break;
                }

                Some(reply_tx) = flush_rx.recv() => {
                    let (folders_cnt, queued_cnt) = self.flush_and_rescan().await;
                    let msg = format!("Flushed active transfers; rescanned {} folder(s) and queued {} task(s)", folders_cnt, queued_cnt);
                    let _ = reply_tx.send(msg);
                }

                _ = hup_rx.recv() => {
                    info!("supervisor: SIGHUP — reloading config");
                    if let Err(e) = self.reload_config().await {
                        warn!("config reload failed: {}", e);
                    }
                }

                _ = bw_limit_rx.changed() => {
                    let new_limit = *bw_limit_rx.borrow_and_update();
                    info!(new_limit, "bandwidth limit updated via IPC");
                    self.current_bandwidth_limit.store(new_limit, std::sync::atomic::Ordering::Relaxed);
                    self.cfg.default_bandwidth_limit_bps = new_limit;
                    self.rebalance_bandwidth().await;
                    self.publish_telemetry().await;
                }

                _ = mount_rx.changed() => {
                    self.on_mount_change().await;
                }

                _ = pause_tick.tick() => {
                    self.check_expired_pauses().await;
                    self.publish_telemetry().await;
                }

                _ = work_tick.tick() => {
                    self.dispatch_workers().await;
                    self.publish_telemetry().await;
                }
            }
        }

        info!("supervisor: event loop exited");
        Ok(())
    }

    // ── Folder lifecycle ─────────────────────────────────────────────────────

    /// Start watching a folder: build storage backend, run safety checks,
    /// spawn inotify watcher, record st_dev.
    async fn start_folder(&mut self, cfg: Arc<FolderConfig>) -> anyhow::Result<()> {
        let folder_id = cfg.id;
        let local_path = cfg.local_path.clone();

        info!(folder_id = %folder_id, path = ?local_path, "starting folder");

        // Build storage backend
        let storage: Arc<dyn CloudStorage> =
            Arc::new(RcloneBackend::from_remote_target(&cfg.remote_target)?);

        // Ensure local path exists
        tokio::fs::create_dir_all(&local_path)
            .await
            .with_context(|| format!("creating local path {}", local_path.display()))?;

        // Safety: ensure/validate anchor file
        if let Err(e) = safety::ensure_anchor(&local_path, folder_id).await {
            warn!(folder_id = %folder_id, "anchor error: {}", e);
            // Record error state in DB and continue (don't block other folders)
            let _ = db::set_folder_state(
                &self.pool,
                folder_id,
                &FolderState::Error { reason: e.to_string() },
            )
            .await;
        }

        // Record st_dev
        let st_dev = match safety::read_st_dev(&local_path).await {
            Ok(d) => {
                let _ = db::set_expected_st_dev(&self.pool, folder_id, d).await;
                Some(d)
            }
            Err(e) => {
                warn!(folder_id = %folder_id, "st_dev read failed: {}", e);
                None
            }
        };

        // Upsert folder record in DB
        db::upsert_folder(&self.pool, &cfg).await?;

        // Check empty-folder safety lock (ContinuousBackup only)
        if cfg.mode == SyncMode::ContinuousBackup {
            let baseline = db::count_synced_files(&self.pool, folder_id).await?;
            if let Err(e) =
                safety::check_empty_folder_lock(&local_path, folder_id, baseline).await
            {
                error!(folder_id = %folder_id, "empty folder lock triggered: {}", e);
                let _ = db::set_folder_state(
                    &self.pool,
                    folder_id,
                    &FolderState::Error { reason: e.to_string() },
                )
                .await;
                desktop_alert(
                    "syncd: Empty Folder Safety Lock",
                    format!("Folder {} halted: {}", local_path.display(), e),
                    true,
                );
                // Don't start the watcher for this folder
                return Ok(());
            }
        }

        // Spawn inotify watcher
        let cancel_child = self.cancel.child_token();
        let (_fw, event_rx) = watcher::spawn_folder_watcher(&cfg, cancel_child)?;

        // Forward events from this folder's receiver to the shared debouncer tx
        let event_tx = self.event_tx.clone();
        tokio::spawn(async move {
            let mut rx = event_rx;
            while let Some(ev) = rx.recv().await {
                let _ = event_tx.send(ev);
            }
        });

        self.folders.insert(
            folder_id,
            FolderRuntime {
                cfg: Arc::clone(&cfg),
                _watcher: _fw,
                storage,
                expected_st_dev: st_dev,
                state: FolderState::Watching,
            },
        );

        // Reconcile existing files on disk against the database baseline immediately
        let pool = self.pool.clone();
        let fcfg = Arc::clone(&cfg);
        tokio::spawn(async move {
            if let Err(e) = crate::reconcile::reconcile_folder(&pool, &fcfg).await {
                warn!(folder_id = %fcfg.id, "initial reconciliation error: {}", e);
            }
        });

        info!(folder_id = %folder_id, "folder started");
        Ok(())
    }

    /// Stop watching a folder and clean up its runtime state, in-flight tasks, and database records.
    async fn stop_folder(&mut self, folder_id: Uuid) {
        // 1. Cancel and abort all active worker tasks for this folder
        let to_cancel: Vec<i64> = if let Ok(mut cancels) = self.active_task_cancels.write() {
            let tc: Vec<i64> = cancels
                .iter()
                .filter(|(_, (fid, _))| *fid == folder_id)
                .map(|(tid, _)| *tid)
                .collect();
            for tid in &tc {
                if let Some((_, token)) = cancels.remove(tid) {
                    token.cancel();
                }
            }
            tc
        } else {
            Vec::new()
        };

        // Clean up RC sockets for this folder
        if let Ok(mut rc_map) = self.active_rc_sockets.write() {
            for tid in &to_cancel {
                if let Some(sock) = rc_map.remove(tid) {
                    let _ = tokio::fs::remove_file(sock).await;
                }
            }
        }
        self.rebalance_bandwidth().await;

        // 2. Remove all active transfers for this folder from in-memory tracking
        if let Ok(mut map) = self.active_transfers.write() {
            map.retain(|_, progress| progress.folder_id != folder_id);
        }

        // 3. Remove runtime folder state and delete DB records & anchor
        if let Some(rt) = self.folders.remove(&folder_id) {
            let _ = tokio::fs::remove_file(rt.cfg.local_path.join(".syncd-anchor")).await;
            let folder_id_str = folder_id.to_string();
            let _ = sqlx::query("DELETE FROM transfer_queue WHERE folder_id = ?1")
                .bind(&folder_id_str)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM dirty_paths_while_paused WHERE folder_id = ?1")
                .bind(&folder_id_str)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM synced_files WHERE folder_id = ?1")
                .bind(&folder_id_str)
                .execute(&self.pool)
                .await;
            let _ = db::delete_folder(&self.pool, folder_id).await;
            info!(folder_id = %folder_id, "folder stopped, active tasks cancelled, and database records purged");
        }

        // 4. Immediately broadcast updated telemetry so TUI updates instantly
        self.publish_telemetry().await;
    }

    // ── Live config reload (SIGHUP) ──────────────────────────────────────────

    async fn reload_config(&mut self) -> anyhow::Result<()> {
        // Use same logic as main.rs: config is at $XDG_CONFIG_HOME/syncd/config.toml
        let cfg_path = {
            let base = std::env::var("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|_| {
                    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
                    std::path::PathBuf::from(home).join(".config")
                });
            base.join("syncd").join("config.toml")
        };
        let new_raw = tokio::fs::read_to_string(&cfg_path)
            .await
            .with_context(|| format!("reading config {}", cfg_path.display()))?;
        let new_cfg: GlobalConfig = toml::from_str(&new_raw).context("parsing config TOML")?;

        let validation = sync_common::config::validate_config(&new_cfg);
        let errors: Vec<_> = validation
            .iter()
            .filter(|r| matches!(r, sync_common::config::ValidationResult::Error(_)))
            .collect();
        if !errors.is_empty() {
            anyhow::bail!("config validation failed: {:?}", errors);
        }

        let old_ids: std::collections::HashSet<Uuid> =
            self.folders.keys().copied().collect();
        let new_ids: std::collections::HashSet<Uuid> =
            new_cfg.folders.iter().map(|f| f.id).collect();

        // Stop removed folders
        for id in old_ids.difference(&new_ids) {
            self.stop_folder(*id).await;
        }

        // Start new folders
        let to_add: Vec<_> = new_cfg
            .folders
            .iter()
            .filter(|f| !old_ids.contains(&f.id))
            .cloned()
            .collect();
        for fcfg in to_add {
            if let Err(e) = self.start_folder(Arc::new(fcfg)).await {
                warn!("failed to start new folder after reload: {}", e);
            }
        }

        // Update config bandwidth / global settings
        self.current_bandwidth_limit.store(new_cfg.default_bandwidth_limit_bps, std::sync::atomic::Ordering::Relaxed);
        self.cfg = new_cfg;
        self.semaphore = Arc::new(Semaphore::new(self.cfg.max_concurrent_transfers.max(1)));
        self.rebalance_bandwidth().await;

        self.publish_telemetry().await;
        info!("config reloaded successfully");
        Ok(())
    }

    /// Abort all active in-flight transfers, clear the transfer queue, and rescan all folders from disk.
    pub async fn flush_and_rescan(&mut self) -> (usize, u64) {
        info!("supervisor: flushing active transfers and rescanning folders");

        // 1. Cancel in-flight transfers and kill child rclone processes
        if let Ok(mut cancels) = self.active_task_cancels.write() {
            for (_, (_, token)) in cancels.drain() {
                token.cancel();
            }
        }

        // 2. Clean active RC sockets
        if let Ok(mut rc_map) = self.active_rc_sockets.write() {
            for (_, sock_path) in rc_map.drain() {
                let _ = tokio::fs::remove_file(sock_path).await;
            }
        }

        // 3. Clear active transfers map
        if let Ok(mut map) = self.active_transfers.write() {
            map.clear();
        }

        // 4. Delete existing queued and dirty records in database
        let _ = sqlx::query("DELETE FROM transfer_queue").execute(&self.pool).await;
        let _ = sqlx::query("DELETE FROM dirty_paths_while_paused").execute(&self.pool).await;

        // 5. Trigger fresh reconciliation walk for all configured folders
        let mut total_enqueued = 0usize;
        let mut folders_scanned = 0usize;

        for rt in self.folders.values() {
            if safety::verify_anchor(&rt.cfg.local_path, rt.cfg.id).await.is_err() {
                warn!(folder_id = %rt.cfg.id, "flush: anchor verification failed; skipping folder");
                continue;
            }
            folders_scanned += 1;
            match crate::reconcile::reconcile_folder(&self.pool, &rt.cfg).await {
                Ok(cnt) => total_enqueued += cnt,
                Err(e) => warn!(folder_id = %rt.cfg.id, "flush: reconcile error: {}", e),
            }
        }

        self.publish_telemetry().await;
        info!(folders_scanned, total_enqueued, "flush and rescan complete");
        (folders_scanned, total_enqueued as u64)
    }

    // ── Pause management ─────────────────────────────────────────────────────

    async fn check_expired_pauses(&mut self) {
        match db::expired_timed_pauses(&self.pool).await {
            Err(e) => warn!("expired_timed_pauses query failed: {}", e),
            Ok(ids) => {
                for id in ids {
                    info!(folder_id = %id, "timed pause expired — resuming");
                    if let Err(e) = db::resume_folder(&self.pool, id).await {
                        warn!(folder_id = %id, "resume_folder failed: {}", e);
                        continue;
                    }
                    if let Some(rt) = self.folders.get_mut(&id) {
                        rt.state = FolderState::Watching;
                    }
                }
            }
        }
    }

    // ── Mount change handling ────────────────────────────────────────────────

    async fn on_mount_change(&mut self) {
        debug!("mount table changed — checking st_dev for all folders");
        let folder_ids: Vec<Uuid> = self.folders.keys().copied().collect();

        for id in folder_ids {
            let (local_path, expected_dev) = {
                let rt = match self.folders.get(&id) {
                    Some(r) => r,
                    None => continue,
                };
                (rt.cfg.local_path.clone(), rt.expected_st_dev)
            };

            let expected = match expected_dev {
                Some(d) => d,
                None => continue,
            };

            match safety::assert_st_dev(&local_path, expected).await {
                Ok(()) => {
                    // Drive still correctly mounted — check anchor is still there
                    if let Some(rt) = self.folders.get_mut(&id) {
                        if matches!(rt.state, FolderState::DriveDisconnected) {
                            info!(folder_id = %id, "drive reconnected — resuming");
                            rt.state = FolderState::Watching;
                            let _ = db::set_folder_state(&self.pool, id, &FolderState::Watching).await;
                        }
                    }
                }
                Err(e) => {
                    warn!(folder_id = %id, "st_dev mismatch: {} — drive disconnected", e);
                    if let Some(rt) = self.folders.get_mut(&id) {
                        rt.state = FolderState::DriveDisconnected;
                    }
                    let _ = db::set_folder_state(
                        &self.pool,
                        id,
                        &FolderState::DriveDisconnected,
                    )
                    .await;
                    // Purge pending DELETE tasks to avoid accidental remote deletes
                    if let Err(e) = db::purge_delete_tasks_for_folder(&self.pool, id).await {
                        warn!(folder_id = %id, "purge_delete_tasks failed: {}", e);
                    }
                    desktop_alert(
                        "syncd: Drive Disconnected",
                        format!(
                            "Drive for folder {} appears disconnected. \
                             Sync halted until reconnected.",
                            local_path.display()
                        ),
                        true,
                    );
                }
            }
        }

        self.publish_telemetry().await;
    }

    // ── Worker dispatch ──────────────────────────────────────────────────────

    /// Claim and spawn up to `max_concurrent_transfers` eligible tasks.
    async fn dispatch_workers(&mut self) {
        let available = self.semaphore.available_permits();
        if available == 0 {
            return;
        }

        let tasks = match db::fetch_eligible_tasks(&self.pool, available as u32).await {
            Ok(t) => t,
            Err(e) => {
                debug!("fetch_eligible_tasks error: {}", e);
                return;
            }
        };

        for task in tasks {
            let folder_id = task.folder_id;

            // Skip folders that are paused, disconnected, or in error
            let rt = match self.folders.get(&folder_id) {
                Some(r) => {
                    if !r.state.is_operational() {
                        continue;
                    }
                    r
                }
                None => continue,
            };

            let is_upload = matches!(task.op_type, OpType::Upload | OpType::Offload);
            let local_abs = rt.cfg.local_path.join(&task.rel_path);

            // If an upload file was deleted locally while queued:
            if is_upload && !local_abs.exists() {
                // Verify the folder's anchor canary
                if safety::verify_anchor(&rt.cfg.local_path, folder_id).await.is_ok() {
                    info!(
                        task_id = task.task_id,
                        rel_path = %task.rel_path,
                        "local file was deleted while queued for upload; removing task from queue"
                    );
                    let _ = db::delete_task(&self.pool, task.task_id).await;
                    continue;
                } else {
                    // Anchor is missing; drive is inaccessible, skip task without deleting it
                    continue;
                }
            }

            // Optimistic claim
            match db::claim_task(&self.pool, task.task_id).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    warn!("claim_task failed: {}", e);
                    continue;
                }
            }

            // Acquire semaphore permit (non-blocking)
            let permit = match Arc::clone(&self.semaphore).try_acquire_owned() {
                Ok(p) => p,
                Err(_) => {
                    let _ = db::fail_task(
                        &self.pool,
                        task.task_id,
                        "concurrency limit reached",
                        db::now_ms() + 500,
                    )
                    .await;
                    break;
                }
            };

            let active_count = {
                let current = self.active_transfers.read().map(|m| m.len()).unwrap_or(0);
                (current + 1) as u64
            };

            let current_limit = self.current_bandwidth_limit.load(std::sync::atomic::Ordering::Relaxed);
            let (cfg, storage, bw_limit) = {
                let rt = match self.folders.get(&folder_id) {
                    Some(r) => r,
                    None => continue,
                };
                let limiter = if current_limit > 0 {
                    let per_worker = (current_limit / active_count).max(256);
                    BandwidthLimiter::new(per_worker).map(Arc::new)
                } else {
                    None
                };
                (Arc::clone(&rt.cfg), Arc::clone(&rt.storage), limiter)
            };

            let op = task.op_type;
            let local_abs = cfg.local_path.join(&task.rel_path);
            let file_size = tokio::fs::metadata(&local_abs)
                .await
                .map(|m| m.len())
                .unwrap_or(0);

            // Register in active_transfers
            let init_progress = TransferProgress {
                task_id: task.task_id,
                folder_id,
                rel_path: task.rel_path.clone(),
                op_type: op,
                total_bytes: file_size,
                bytes_transferred: 0,
                upload_bps_ewma: 0.0,
                eta_secs: None,
                attempt_count: task.attempt_count,
                enqueued_at: Utc::now(),
            };
            if let Ok(mut map) = self.active_transfers.write() {
                map.insert(task.task_id, init_progress);
            }

            // Real-time progress callback updating active_transfers
            let active_map = Arc::clone(&self.active_transfers);
            let task_id = task.task_id;
            let progress_cb: crate::storage::ProgressCallback =
                Arc::new(move |bytes, total, speed, eta| {
                    if let Ok(mut map) = active_map.write() {
                        if let Some(p) = map.get_mut(&task_id) {
                            p.bytes_transferred = bytes;
                            if total > 0 {
                                p.total_bytes = total;
                            }
                            p.upload_bps_ewma = speed;
                            p.eta_secs = eta;
                        }
                    }
                });

            let task_cancel = self.cancel.child_token();
            if let Ok(mut cancels) = self.active_task_cancels.write() {
                cancels.insert(task.task_id, (folder_id, task_cancel.clone()));
            }

            let rc_socket = self.cfg.resolved_state_dir().join(format!("rc_{}.sock", task.task_id));
            if let Ok(mut rc_map) = self.active_rc_sockets.write() {
                rc_map.insert(task.task_id, rc_socket.clone());
            }

            let ctx = TaskContext {
                task_id: task.task_id,
                folder_id,
                folder_cfg: cfg,
                rel_path: task.rel_path.clone(),
                op,
                pool: self.pool.clone(),
                storage,
                limiter: bw_limit,
                progress: Some(progress_cb),
                cancel: task_cancel,
                rc_socket: Some(rc_socket.clone()),
            };

            let pool = self.pool.clone();
            let cancel = self.cancel.clone();
            let active_map_cleanup = Arc::clone(&self.active_transfers);
            let active_cancels_cleanup = Arc::clone(&self.active_task_cancels);
            let active_rc_cleanup = Arc::clone(&self.active_rc_sockets);
            let current_bw_limit = Arc::clone(&self.current_bandwidth_limit);

            tokio::spawn(async move {
                let _permit = permit;

                if cancel.is_cancelled() {
                    if let Ok(mut map) = active_map_cleanup.write() {
                        map.remove(&ctx.task_id);
                    }
                    if let Ok(mut cancels) = active_cancels_cleanup.write() {
                        cancels.remove(&ctx.task_id);
                    }
                    if let Ok(mut rc_map) = active_rc_cleanup.write() {
                        rc_map.remove(&ctx.task_id);
                    }
                    if let Some(ref p) = ctx.rc_socket {
                        let _ = tokio::fs::remove_file(p).await;
                    }
                    return;
                }

                match offload::execute_task(&ctx).await {
                    Ok(()) => {
                        debug!(task_id = ctx.task_id, "task completed");
                    }
                    Err(e) => {
                        let is_upload = matches!(ctx.op, OpType::Upload | OpType::Offload);
                        let local_abs = ctx.local_abs();
                        let anchor_ok = safety::verify_anchor(&ctx.folder_cfg.local_path, ctx.folder_id)
                            .await
                            .is_ok();

                        if ctx.cancel.is_cancelled() {
                            info!(
                                task_id = ctx.task_id,
                                rel_path = %ctx.rel_path,
                                "task was cancelled; removing from queue without retry"
                            );
                            let _ = db::delete_task(&pool, ctx.task_id).await;
                        } else if is_upload && !local_abs.exists() && anchor_ok {
                            info!(
                                task_id = ctx.task_id,
                                rel_path = %ctx.rel_path,
                                "local file was deleted before/during upload; removed task from queue"
                            );
                            let _ = db::delete_task(&pool, ctx.task_id).await;
                        } else if !anchor_ok {
                            warn!(
                                task_id = ctx.task_id,
                                folder_id = %ctx.folder_id,
                                "task failed and folder anchor is missing; drive appears disconnected: {}",
                                e
                            );
                            let _ = db::set_folder_state(
                                &pool,
                                ctx.folder_id,
                                &FolderState::DriveDisconnected,
                            )
                            .await;
                            // Retry later when drive is reconnected
                            let _ = db::fail_task(&pool, ctx.task_id, &e.to_string(), db::now_ms() + 15_000).await;
                        } else {
                            warn!(task_id = ctx.task_id, "task failed: {}", e);
                            let attempt = task.attempt_count + 1;
                            let delay_ms = (1_000u64 * 2u64.pow(attempt.min(6)))
                                .min(300_000);
                            let retry_at = db::now_ms() + delay_ms as i64;
                            let _ = db::fail_task(&pool, ctx.task_id, &e.to_string(), retry_at)
                                .await;
                        }
                    }
                }

                if let Ok(mut map) = active_map_cleanup.write() {
                    map.remove(&ctx.task_id);
                }
                if let Ok(mut cancels) = active_cancels_cleanup.write() {
                    cancels.remove(&ctx.task_id);
                }
                if let Ok(mut rc_map) = active_rc_cleanup.write() {
                    rc_map.remove(&ctx.task_id);
                }
                if let Some(ref p) = ctx.rc_socket {
                    let _ = tokio::fs::remove_file(p).await;
                }
                let cur_lim = current_bw_limit.load(std::sync::atomic::Ordering::Relaxed);
                rebalance_sockets(&active_rc_cleanup, cur_lim).await;
            });

            self.rebalance_bandwidth().await;
        }
    }

    // ── Telemetry ────────────────────────────────────────────────────────────

    async fn publish_telemetry(&self) {
        let mut folders = Vec::new();

        for rt in self.folders.values() {
            let baseline = db::count_synced_files(&self.pool, rt.cfg.id)
                .await
                .unwrap_or(0);

            let id_str = rt.cfg.id.to_string();
            let pending: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM transfer_queue WHERE folder_id = ?1"
            )
            .bind(id_str)
            .fetch_one(&self.pool)
            .await
            .unwrap_or(0);

            folders.push(FolderStatusReport {
                folder_id: rt.cfg.id,
                name: rt.cfg.name.clone(),
                local_path: rt.cfg.local_path.to_string_lossy().into_owned(),
                remote_target: rt.cfg.remote_target.clone(),
                state: rt.state.clone(),
                baseline_file_count: baseline,
                pending_tasks: pending as u64,
                session_bytes_uploaded: 0,
                session_bytes_freed: 0,
                safety_lock_armed: matches!(rt.state, FolderState::Error { .. }),
            });
        }

        let (active_transfers, global_upload_bps) = if let Ok(map) = self.active_transfers.read() {
            let mut list: Vec<TransferProgress> = map.values().cloned().collect();
            list.sort_by_key(|t| t.task_id);
            let total_bps = list.iter().map(|t| t.upload_bps_ewma as u64).sum();
            (list, total_bps)
        } else {
            (Vec::new(), 0)
        };

        let queued_raw = db::fetch_queued_tasks_for_telemetry(&self.pool, 100).await.unwrap_or_default();
        let queued_transfers = queued_raw
            .into_iter()
            .map(|(task_id, folder_id, rel_path, op_type, attempt_count, enqueued_at_ms)| {
                let folder_name = self
                    .folders
                    .get(&folder_id)
                    .map(|r| r.cfg.name.clone())
                    .unwrap_or_else(|| "unknown".into());
                sync_common::state::QueuedTask {
                    task_id,
                    folder_id,
                    folder_name,
                    rel_path,
                    op_type,
                    attempt_count,
                    enqueued_at_ms,
                }
            })
            .collect();

        let snap = TelemetrySnapshot {
            sampled_at: Utc::now(),
            global_upload_bps,
            configured_bw_limit_bps: self.cfg.default_bandwidth_limit_bps,
            folders,
            active_transfers,
            queued_transfers,
        };
        let _ = self.telemetry_tx.send_replace(snap);
    }
}
