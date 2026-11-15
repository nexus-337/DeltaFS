//! Filesystem reconciliation scanner for `syncd`.
//!
//! Performs a recursive walk over watched folders, indexing existing files,
//! comparing against SQLite baseline (`synced_files`), and enqueuing any
//! un-synced, modified, or deleted files into `transfer_queue`.

use std::path::Path;
use sqlx::SqlitePool;
use sync_common::{
    config::{FolderConfig, SyncMode},
    state::OpType,
};
use tracing::{debug, info, warn};
use walkdir::WalkDir;

/// Walk a folder tree, compare against the database baseline, and enqueue
/// tasks for any un-synced, modified, or locally deleted files.
///
/// Returns the number of new/modified tasks enqueued.
pub async fn reconcile_folder(
    pool: &SqlitePool,
    cfg: &FolderConfig,
) -> anyhow::Result<usize> {
    let local_path = &cfg.local_path;
    if !local_path.exists() {
        debug!(path = %local_path.display(), "skipping reconciliation: path does not exist");
        return Ok(0);
    }

    // Build exclude filter (respecting user patterns + anchor canary)
    let gitignore = crate::watcher::build_gitignore(cfg)?;

    let mut enqueued_count = 0usize;
    let mut walk_it = WalkDir::new(local_path).into_iter();

    while let Some(entry_res) = walk_it.next() {
        let entry = match entry_res {
            Ok(e) => e,
            Err(e) => {
                warn!(path = %local_path.display(), "walkdir error during reconciliation: {}", e);
                continue;
            }
        };

        // Skip root
        if entry.depth() == 0 {
            continue;
        }

        let path = entry.path();
        let rel_path = match path.strip_prefix(local_path) {
            Ok(p) => p,
            Err(_) => continue,
        };

        let rel_str = rel_path.to_string_lossy().replace('\\', "/");

        // Built-in ignores
        if rel_str == ".syncd-anchor" || rel_str.starts_with(".syncd-tmp-") {
            continue;
        }
        if rel_str == ".Trash-syncd" {
            if entry.file_type().is_dir() {
                walk_it.skip_current_dir();
            }
            continue;
        }

        // Directories: check exclude patterns and prune walk if matched
        if entry.file_type().is_dir() {
            if gitignore.matched(path, true).is_ignore() {
                debug!(?path, "reconcile: skipping excluded directory");
                walk_it.skip_current_dir();
            }
            continue;
        }

        // Only process regular files
        if !entry.file_type().is_file() {
            continue;
        }

        // Check gitignore for files
        if gitignore.matched(path, false).is_ignore() {
            debug!(?path, "reconcile: skipping excluded file");
            continue;
        }

        // Read local file metadata
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) => {
                debug!(?path, "could not read file metadata: {}", e);
                continue;
            }
        };

        let size_bytes = meta.len();
        let mtime_nsec = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);

        // Check if already in synced_files
        let existing = crate::db::get_synced_file(pool, cfg.id, &rel_str).await?;

        let needs_upload = match existing {
            None => true, // Never synced
            Some(synced) => {
                synced.size_bytes != size_bytes || synced.mtime_nsec != mtime_nsec
            }
        };

        if needs_upload {
            // Check if already queued (PENDING or IN_PROGRESS) to prevent duplicate enqueuing
            if crate::db::is_task_queued(pool, cfg.id, &rel_str).await? {
                debug!(folder_id = %cfg.id, rel_path = %rel_str, "reconciliation: already in transfer_queue, skipping duplicate queue");
                continue;
            }

            debug!(folder_id = %cfg.id, rel_path = %rel_str, "reconciliation: enqueuing upload");
            crate::db::enqueue_task(pool, cfg.id, &rel_str, OpType::Upload).await?;
            enqueued_count += 1;
        }
    }

    // In ContinuousBackup mode: check for deletions of previously synced files.
    // CRITICAL SAFETY CHECK: We only enqueue remote deletions if the folder's anchor canary
    // is verified. If the folder is on an external drive that is unplugged/unmounted, the anchor
    // will be missing. In that case, we MUST NOT delete any files from cloud storage!
    if cfg.mode == SyncMode::ContinuousBackup {
        let anchor_ok = crate::safety::verify_anchor(local_path, cfg.id).await.is_ok();
        if !anchor_ok {
            warn!(
                folder_id = %cfg.id,
                path = %local_path.display(),
                "skipping deletion reconciliation: anchor verification failed; external drive may be disconnected"
            );
        } else {
            let baseline = crate::db::count_synced_files(pool, cfg.id).await.unwrap_or(0);
            if cfg.empty_folder_protection {
                if let Err(e) = crate::safety::check_empty_folder_lock(local_path, cfg.id, baseline).await {
                    warn!(
                        folder_id = %cfg.id,
                        "empty folder lock triggered during reconciliation: {}; aborting deletion check",
                        e
                    );
                    return Ok(enqueued_count);
                }
            }

            let recorded = crate::db::list_synced_rel_paths(pool, cfg.id).await?;
            for rec in recorded {
                let full = local_path.join(Path::new(&rec));
                if !full.exists() {
                    if crate::db::is_task_queued(pool, cfg.id, &rec).await? {
                        continue;
                    }
                    debug!(folder_id = %cfg.id, rel_path = %rec, "reconciliation: enqueuing delete");
                    crate::db::enqueue_task(pool, cfg.id, &rec, OpType::Delete).await?;
                    enqueued_count += 1;
                }
            }
        }
    }

    // Update baseline count
    let baseline = crate::db::count_synced_files(pool, cfg.id).await.unwrap_or(0);
    let _ = crate::db::set_baseline_file_count(pool, cfg.id, baseline).await;

    info!(
        folder_id = %cfg.id,
        folder_name = %cfg.name,
        enqueued_tasks = enqueued_count,
        "reconciliation scan completed"
    );

    Ok(enqueued_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn test_reconcile_enqueues_existing_files() {
        let dir = tempdir().unwrap();
        let db_dir = tempdir().unwrap();
        let file1 = dir.path().join("file1.txt");
        let file2 = dir.path().join("file2.txt");
        tokio::fs::write(&file1, b"hello").await.unwrap();
        tokio::fs::write(&file2, b"world").await.unwrap();

        let pool = crate::db::open_and_migrate(&db_dir.path().join("test.db")).await.unwrap();
        let folder_id = uuid::Uuid::new_v4();
        let cfg = FolderConfig {
            id: folder_id,
            name: "test_rec".into(),
            local_path: dir.path().to_path_buf(),
            remote_target: "gdrive:test".into(),
            mode: SyncMode::ContinuousBackup,
            exclude_patterns: vec![],
            empty_folder_protection: false,
        };
        crate::db::upsert_folder(&pool, &cfg).await.unwrap();

        let count = reconcile_folder(&pool, &cfg).await.unwrap();
        assert_eq!(count, 2);

        let tasks = crate::db::fetch_eligible_tasks(&pool, 10).await.unwrap();
        assert_eq!(tasks.len(), 2);
    }
}
