//! Cloud storage abstraction layer.
//!
//! ## Architecture
//!
//! ```text
//!   offload.rs / supervisor.rs
//!         │
//!         ▼
//!   CloudStorage trait  (this file)
//!         │
//!         └─► RcloneBackend  (rclone.rs)  — rclone CLI with JSON stats streaming
//! ```
//!
//! ## Bandwidth limiting
//!
//! A [`BandwidthLimiter`] wraps a `governor::RateLimiter` configured to allow
//! `bps` tokens (bytes) per second.  The upload helper
//! [`read_file_with_limit`] reads the source file in fixed-size chunks,
//! acquiring tokens before each read so the byte rate is bounded.

use async_trait::async_trait;
use bytes::Bytes;
use governor::{
    clock::DefaultClock,
    state::{InMemoryState, NotKeyed},
    Quota, RateLimiter,
};
use sha2::{Digest, Sha256};
use std::{
    io,
    num::NonZeroU32,
    path::Path,
    sync::Arc,
};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tracing::debug;

pub mod rclone;

// ─────────────────────────────────────────────
// Rate-limiter types
// ─────────────────────────────────────────────

/// A per-connection byte-budget rate limiter backed by the token-bucket
/// algorithm (governor crate).
///
/// One token ≡ one byte.  Call [`BandwidthLimiter::acquire`] before reading
/// each chunk; it sleeps until the budget is available.
pub struct BandwidthLimiter {
    inner: Arc<RateLimiter<NotKeyed, InMemoryState, DefaultClock>>,
    /// Maximum chunk size for `acquire` calls (must fit in `u32`).
    burst_bytes: u32,
}

impl BandwidthLimiter {
    /// Create a limiter allowing `bps` bytes per second.
    ///
    /// Returns `None` when `bps == 0` (unlimited).
    pub fn new(bps: u64) -> Option<Self> {
        if bps == 0 {
            return None;
        }
        // Clamp to u32 range for governor's NonZeroU32 quota
        let bps_u32 = u32::try_from(bps).unwrap_or(u32::MAX);
        let tokens = NonZeroU32::new(bps_u32).unwrap(); // safe: clamped above
        let quota = Quota::per_second(tokens);
        Some(Self {
            inner: Arc::new(RateLimiter::direct(quota)),
            burst_bytes: bps_u32,
        })
    }

    /// Block asynchronously until `n_bytes` tokens are available.
    ///
    /// Automatically caps the request to the burst capacity so the call
    /// never returns `InsufficientCapacity`.
    pub async fn acquire(&self, n_bytes: usize) {
        let capped = NonZeroU32::new((n_bytes as u32).min(self.burst_bytes))
            .unwrap_or(NonZeroU32::new(1).unwrap());
        // until_n_ready only errors on InsufficientCapacity which we've
        // prevented above by capping to burst_bytes.
        let _ = self.inner.until_n_ready(capped).await;
    }

    /// Return the configured rate limit in bytes per second.
    pub fn bps(&self) -> u64 {
        self.burst_bytes as u64
    }
}

// ─────────────────────────────────────────────
// Error type
// ─────────────────────────────────────────────

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("invalid remote target URL '{url}': {reason}")]
    InvalidUrl { url: String, reason: String },

    #[error("unsupported URL scheme '{scheme}' (supported: s3, gs, az, https)")]
    UnsupportedScheme { scheme: String },

    #[error("rclone execution error ({command}): {message}")]
    Rclone { command: String, message: String },

    #[error("remote object not found: {0}")]
    NotFound(String),

    #[error("object store error: {0}")]
    ObjectStore(#[from] object_store::Error),

    #[error("I/O error reading local file: {0}")]
    Io(#[from] io::Error),

    #[error("transfer cancelled")]
    Cancelled,

    #[error("local file was deleted during transfer")]
    LocalFileDeleted,

    #[error("size mismatch after upload: uploaded {uploaded}, remote reports {remote}")]
    SizeMismatch { uploaded: u64, remote: u64 },

    #[error("SHA-256 mismatch after upload: local {local}, remote {remote}")]
    HashMismatch { local: String, remote: String },
}

// ─────────────────────────────────────────────
// Shared data types
// ─────────────────────────────────────────────

/// Progress callback reporting `(bytes_transferred, total_bytes, speed_bps, eta_secs)`.
pub type ProgressCallback = Arc<dyn Fn(u64, u64, f64, Option<f64>) + Send + Sync>;

/// Outcome of a successful upload operation.
#[derive(Debug, Clone)]
pub struct UploadInfo {
    /// The remote key that was written (relative to the bucket/container root).
    pub remote_key: String,
    /// Size of the object in bytes as confirmed by the upload.
    pub size_bytes: u64,
    /// Hex-encoded SHA-256 of the bytes transferred.
    pub sha256_hex: String,
    /// ETag returned by the storage backend (may be MD5, content hash, etc.).
    pub etag: Option<String>,
}

/// Metadata of an existing remote object.
#[derive(Debug, Clone)]
pub struct RemoteObjectMeta {
    pub remote_key: String,
    pub size_bytes: u64,
    pub etag: Option<String>,
}

// ─────────────────────────────────────────────
// CloudStorage trait
// ─────────────────────────────────────────────

/// Abstraction over cloud object storage backends.
///
/// Implemented by [`crate::storage::rclone::RcloneBackend`].
/// All methods are cancel-safe; i.e. they can be dropped at `.await` points
/// without leaving the remote store in an inconsistent state (the object_store
/// crate provides this guarantee for standard PUT/DELETE operations).
#[async_trait]
pub trait CloudStorage: Send + Sync + 'static {
    /// Upload the file at `local_path` to `remote_key`.
    ///
    /// Streams the file through the bandwidth limiter (if provided), computing
    /// the SHA-256 digest in-flight.  Returns an [`UploadInfo`] on success.
    async fn put_file(
        &self,
        local_path: &Path,
        remote_key: &str,
        limiter: Option<&BandwidthLimiter>,
        progress: Option<ProgressCallback>,
        cancel: Option<tokio_util::sync::CancellationToken>,
        rc_socket: Option<&Path>,
    ) -> Result<UploadInfo, StorageError>;

    /// Retrieve metadata for `remote_key` without downloading content.
    async fn head_object(&self, remote_key: &str) -> Result<RemoteObjectMeta, StorageError>;

    /// Delete `remote_key` from the remote store.
    ///
    /// For `ContinuousBackup` mode this should be a **move** to a trash
    /// prefix (e.g. `.Trash-<uuid>/`) rather than a hard delete; that
    /// behaviour is the caller's responsibility via `trash_remote_key`.
    async fn delete_object(&self, remote_key: &str) -> Result<(), StorageError>;

    /// Server-side copy from `src_key` to `dst_key`.
    ///
    /// Used by `ContinuousBackup` to archive deleted files to a trash prefix
    /// without re-uploading them.
    async fn copy_object(&self, src_key: &str, dst_key: &str) -> Result<(), StorageError>;

    /// Build the remote key for a relative local path.
    ///
    /// Joins the configured prefix with `rel_path` using `/` as separator.
    fn remote_key_for(&self, rel_path: &str) -> String;

    /// Build the trash-archive key for a relative local path.
    ///
    /// Default: `.Trash-syncd/<rel_path>`.  Backends may override.
    fn trash_key_for(&self, rel_path: &str) -> String {
        format!(".Trash-syncd/{}", rel_path)
    }
}

// ─────────────────────────────────────────────
// File reading helper (rate-limited + SHA-256)
// ─────────────────────────────────────────────

/// Read the entire file at `local_path` in 256 KiB chunks, applying bandwidth
/// limiting and computing SHA-256 in-flight.
///
/// Returns `(content_bytes, sha256_hex)` on success.
///
/// This function should be called from inside a `tokio::task::spawn_blocking`
/// context for very large files, but since it is `async` and does sequential
/// I/O it works correctly in both contexts.
pub async fn read_file_with_limit(
    local_path: &Path,
    limiter: Option<&BandwidthLimiter>,
) -> Result<(Bytes, String), StorageError> {
    let mut file = tokio::fs::File::open(local_path).await?;

    // Choose chunk size: if rate-limited, cap to burst capacity so we never
    // request more tokens than the limiter can ever grant.
    let chunk_size: usize = if let Some(lim) = limiter {
        (lim.burst_bytes as usize).clamp(4 * 1024, 256 * 1024)
    } else {
        256 * 1024 // 256 KiB default
    };

    let file_size = file.metadata().await.map(|m| m.len()).unwrap_or(0);
    let mut buf: Vec<u8> = Vec::with_capacity(file_size as usize);
    let mut chunk = vec![0u8; chunk_size];
    let mut hasher = Sha256::new();

    loop {
        let n = file.read(&mut chunk).await?;
        if n == 0 {
            break;
        }

        // Acquire bandwidth tokens before counting this chunk
        if let Some(lim) = limiter {
            lim.acquire(n).await;
        }

        hasher.update(&chunk[..n]);
        buf.extend_from_slice(&chunk[..n]);

        debug!(bytes_read = buf.len(), "streaming upload chunk");
    }

    let sha256_hex = hex::encode(hasher.finalize());
    Ok((Bytes::from(buf), sha256_hex))
}
