//! Production [`CloudStorage`] implementation backed by `rclone` CLI / RCD.
//!
//! Executes `rclone` commands directly with real-time JSON statistics streaming:
//! - `copyto` with `--stats 250ms --use-json-log` for real-time progress and speed telemetry
//! - `size --json` for metadata inspection and remote verification
//! - `deletefile` for remote deletions
//! - `copyto` for server-side trash archiving in ContinuousBackup mode

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tracing::{debug, info, warn};

use async_trait::async_trait;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

use super::{
    BandwidthLimiter, CloudStorage, ProgressCallback, RemoteObjectMeta, StorageError, UploadInfo,
};

// ─────────────────────────────────────────────
// Rclone JSON stats schema
// ─────────────────────────────────────────────

#[derive(Deserialize, Debug)]
struct RcloneLogLine {
    stats: Option<RcloneStats>,
}

#[derive(Deserialize, Debug)]
struct RcloneStats {
    bytes: Option<u64>,
    #[serde(rename = "totalBytes")]
    total_bytes: Option<u64>,
    speed: Option<f64>,
    #[serde(default)]
    transferring: Vec<RcloneTransferringItem>,
}

#[derive(Deserialize, Debug)]
struct RcloneTransferringItem {
    bytes: Option<u64>,
    size: Option<u64>,
    speed: Option<f64>,
    eta: Option<f64>,
}

// ─────────────────────────────────────────────
// RcloneBackend
// ─────────────────────────────────────────────

/// A [`CloudStorage`] backend that delegates all cloud operations to the `rclone` binary.
///
/// Supports any remote configured in `rclone` (e.g. `gdrive:`, `s3:`, `dropbox:`, `onedrive:`,
/// local directories, etc.).
pub struct RcloneBackend {
    remote_target: String,
    rclone_bin: PathBuf,
    created_dirs: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
}

impl RcloneBackend {
    /// Construct an `RcloneBackend` for the given `remote_target`.
    ///
    /// Locates the `rclone` binary on the system (respecting `RCLONE_PATH` env var).
    pub fn from_remote_target(remote_target: &str) -> Result<Self, StorageError> {
        let rclone_bin = std::env::var("RCLONE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                // Check common locations, default to system PATH
                if Path::new("/usr/bin/rclone").exists() {
                    PathBuf::from("/usr/bin/rclone")
                } else if Path::new("/usr/local/bin/rclone").exists() {
                    PathBuf::from("/usr/local/bin/rclone")
                } else {
                    PathBuf::from("rclone")
                }
            });

        // Strip file:// prefix for local filesystem paths
        let target = if let Some(stripped) = remote_target.strip_prefix("file://") {
            stripped.to_owned()
        } else {
            remote_target.to_owned()
        };

        info!(remote_target = %target, rclone = %rclone_bin.display(), "RcloneBackend constructed");
        Ok(Self {
            remote_target: target,
            rclone_bin,
            created_dirs: Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new())),
        })
    }

    /// Ensures a remote directory exists by running `rclone mkdir` once, safely
    /// serialized across concurrent workers to avoid duplicate folder creation on
    /// object stores like Google Drive.
    pub async fn ensure_remote_dir(&self, dir: &str) -> Result<(), StorageError> {
        let mut dirs = self.created_dirs.lock().await;
        if dirs.contains(dir) {
            return Ok(());
        }

        let output = tokio::process::Command::new(&self.rclone_bin)
            .arg("mkdir")
            .arg(dir)
            .output()
            .await
            .map_err(|e| StorageError::Rclone {
                command: "mkdir".to_string(),
                message: format!("failed to run rclone mkdir: {}", e),
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(dir, error = %stderr, "rclone mkdir warning");
        } else {
            debug!(dir, "remote directory ensured via rclone mkdir");
        }

        dirs.insert(dir.to_string());
        Ok(())
    }
}

#[async_trait]
impl CloudStorage for RcloneBackend {
    async fn put_file(
        &self,
        local_path: &Path,
        remote_key: &str,
        limiter: Option<&BandwidthLimiter>,
        progress: Option<ProgressCallback>,
        cancel: Option<tokio_util::sync::CancellationToken>,
        rc_socket: Option<&Path>,
    ) -> Result<UploadInfo, StorageError> {
        if !local_path.exists() {
            return Err(StorageError::LocalFileDeleted);
        }
        if let Some(ref c) = cancel {
            if c.is_cancelled() {
                return Err(StorageError::Cancelled);
            }
        }

        // Compute SHA-256 and size of the local file
        let mut file = match tokio::fs::File::open(local_path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StorageError::LocalFileDeleted);
            }
            Err(e) => return Err(StorageError::Io(e)),
        };

        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 128 * 1024];
        let mut size_bytes = 0u64;

        loop {
            if let Some(ref c) = cancel {
                if c.is_cancelled() {
                    return Err(StorageError::Cancelled);
                }
            }
            if !local_path.exists() {
                return Err(StorageError::LocalFileDeleted);
            }
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            size_bytes += n as u64;
        }
        let sha256_hex = hex::encode(hasher.finalize());

        // Ensure the parent directory of remote_key exists before running copyto.
        // This is critical for Google Drive, OneDrive, etc. to prevent concurrent
        // workers from creating duplicate directories with the same name.
        if let Some((dir, _)) = remote_key.rsplit_once('/') {
            let _ = self.ensure_remote_dir(dir).await;
        } else if let Some((remote, _)) = remote_key.split_once(':') {
            let _ = self.ensure_remote_dir(&format!("{}:", remote)).await;
        }

        // Spawn rclone copyto with JSON statistics
        let mut cmd = tokio::process::Command::new(&self.rclone_bin);
        cmd.arg("copyto")
            .arg(local_path)
            .arg(remote_key)
            .arg("--stats")
            .arg("200ms")
            .arg("--stats-log-level")
            .arg("NOTICE")
            .arg("--use-json-log");

        // Pass bandwidth limit directly to rclone
        if let Some(lim) = limiter {
            if lim.bps() > 0 {
                cmd.arg("--bwlimit").arg(format!("{}B", lim.bps()));
            }
        }

        // Enable rclone Remote Control (RC) on a private unix domain socket if provided
        if let Some(sock_path) = rc_socket {
            let _ = tokio::fs::remove_file(sock_path).await;
            cmd.arg("--rc")
                .arg("--rc-no-auth")
                .arg("--rc-addr")
                .arg(format!("unix://{}", sock_path.display()));
        }

        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| StorageError::Rclone {
            command: "copyto".to_string(),
            message: format!("failed to spawn rclone (is rclone installed?): {}", e),
        })?;

        let stderr = child.stderr.take().ok_or_else(|| StorageError::Rclone {
            command: "copyto".to_string(),
            message: "failed to capture rclone stderr".to_string(),
        })?;

        let mut lines = tokio::io::BufReader::new(stderr).lines();
        let progress_cb = progress.clone();

        let progress_task = tokio::spawn(async move {
            let mut last_bytes = 0u64;
            let mut last_time = tokio::time::Instant::now();
            let mut smoothed_speed = 0.0f64;

            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(entry) = serde_json::from_str::<RcloneLogLine>(&line) {
                    if let Some(stats) = entry.stats {
                        let (bytes, total, rclone_speed, eta) = if let Some(transfer) = stats.transferring.first() {
                            (
                                transfer.bytes.unwrap_or(0),
                                transfer.size.unwrap_or(size_bytes),
                                transfer.speed.unwrap_or(0.0),
                                transfer.eta,
                            )
                        } else {
                            (
                                stats.bytes.unwrap_or(0),
                                stats.total_bytes.unwrap_or(size_bytes),
                                stats.speed.unwrap_or(0.0),
                                None,
                            )
                        };

                        let now = tokio::time::Instant::now();
                        let dt = now.duration_since(last_time).as_secs_f64();
                        if dt >= 0.15 {
                            let bytes_delta = bytes.saturating_sub(last_bytes);
                            let instant_speed = (bytes_delta as f64) / dt;
                            if instant_speed > 0.0 {
                                if smoothed_speed > 0.0 {
                                    smoothed_speed = 0.7 * instant_speed + 0.3 * smoothed_speed;
                                } else {
                                    smoothed_speed = instant_speed;
                                }
                            } else if rclone_speed > 0.0 {
                                smoothed_speed = rclone_speed;
                            }
                            last_bytes = bytes;
                            last_time = now;
                        }

                        let reported_speed = if smoothed_speed > 0.0 { smoothed_speed } else { rclone_speed };

                        if let Some(ref cb) = progress_cb {
                            cb(bytes, total, reported_speed, eta);
                        }
                    }
                }
            }
        });

        let cancel_token = cancel.unwrap_or_default();
        let mut check_interval = tokio::time::interval(std::time::Duration::from_millis(200));
        let mut aborted_error: Option<StorageError> = None;

        loop {
            tokio::select! {
                status_res = child.wait() => {
                    match status_res {
                        Ok(status) => {
                            let _ = progress_task.await;
                            if !status.success() {
                                return Err(StorageError::Rclone {
                                    command: "copyto".to_string(),
                                    message: format!("rclone exited with status {}", status),
                                });
                            }
                            break;
                        }
                        Err(e) => {
                            let _ = progress_task.await;
                            return Err(StorageError::Rclone {
                                command: "copyto".to_string(),
                                message: e.to_string(),
                            });
                        }
                    }
                }
                _ = cancel_token.cancelled() => {
                    info!(remote_key, "transfer cancelled; killing rclone process");
                    let _ = child.kill().await;
                    progress_task.abort();
                    aborted_error = Some(StorageError::Cancelled);
                    break;
                }
                _ = check_interval.tick() => {
                    if !local_path.exists() {
                        info!(?local_path, remote_key, "local file deleted during transfer; killing rclone process");
                        let _ = child.kill().await;
                        progress_task.abort();
                        aborted_error = Some(StorageError::LocalFileDeleted);
                        break;
                    }
                }
            }
        }

        if let Some(err) = aborted_error {
            let _ = self.delete_object(remote_key).await;
            if let Some(sock_path) = rc_socket {
                let _ = tokio::fs::remove_file(sock_path).await;
            }
            return Err(err);
        }

        if let Some(sock_path) = rc_socket {
            let _ = tokio::fs::remove_file(sock_path).await;
        }

        // Final 100% completion update
        if let Some(ref cb) = progress {
            cb(size_bytes, size_bytes, 0.0, Some(0.0));
        }

        debug!(
            path = ?local_path,
            remote_key,
            size_bytes,
            sha256 = %sha256_hex,
            "rclone copyto complete"
        );

        Ok(UploadInfo {
            remote_key: remote_key.to_string(),
            size_bytes,
            sha256_hex,
            etag: None,
        })
    }

    async fn head_object(&self, remote_key: &str) -> Result<RemoteObjectMeta, StorageError> {
        let output = tokio::process::Command::new(&self.rclone_bin)
            .arg("size")
            .arg(remote_key)
            .arg("--json")
            .output()
            .await
            .map_err(|e| StorageError::Rclone {
                command: "size".to_string(),
                message: e.to_string(),
            })?;

        if !output.status.success() {
            return Err(StorageError::NotFound(remote_key.to_string()));
        }

        #[derive(Deserialize)]
        struct SizeJson {
            count: u64,
            bytes: u64,
        }

        let parsed: SizeJson = serde_json::from_slice(&output.stdout)
            .map_err(|e| StorageError::Rclone {
                command: "size".to_string(),
                message: format!("invalid json output from rclone size: {}", e),
            })?;

        if parsed.count == 0 {
            return Err(StorageError::NotFound(remote_key.to_string()));
        }

        Ok(RemoteObjectMeta {
            remote_key: remote_key.to_string(),
            size_bytes: parsed.bytes,
            etag: None,
        })
    }

    async fn delete_object(&self, remote_key: &str) -> Result<(), StorageError> {
        let output = tokio::process::Command::new(&self.rclone_bin)
            .arg("deletefile")
            .arg(remote_key)
            .output()
            .await
            .map_err(|e| StorageError::Rclone {
                command: "deletefile".to_string(),
                message: e.to_string(),
            })?;

        if output.status.success() || output.status.code() == Some(4) {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("doesn't exist") || stderr.contains("not found") {
                Ok(())
            } else {
                Err(StorageError::Rclone {
                    command: "deletefile".to_string(),
                    message: stderr.into_owned(),
                })
            }
        }
    }

    async fn copy_object(&self, src_key: &str, dst_key: &str) -> Result<(), StorageError> {
        let output = tokio::process::Command::new(&self.rclone_bin)
            .arg("copyto")
            .arg(src_key)
            .arg(dst_key)
            .output()
            .await
            .map_err(|e| StorageError::Rclone {
                command: "copyto".to_string(),
                message: e.to_string(),
            })?;

        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(StorageError::Rclone {
                command: "copyto".to_string(),
                message: stderr.into_owned(),
            })
        }
    }

    fn remote_key_for(&self, rel_path: &str) -> String {
        let base = self.remote_target.trim_end_matches('/');
        if base.ends_with(':') {
            format!("{}{}", base, rel_path)
        } else {
            format!("{}/{}", base, rel_path)
        }
    }

    fn trash_key_for(&self, rel_path: &str) -> String {
        let base = self.remote_target.trim_end_matches('/');
        if base.ends_with(':') {
            format!("{}.Trash-syncd/{}", base, rel_path)
        } else {
            format!("{}/.Trash-syncd/{}", base, rel_path)
        }
    }
}
