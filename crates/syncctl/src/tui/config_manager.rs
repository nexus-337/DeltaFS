//! Configuration file editor and reload manager for syncd.

use std::{
    path::{Path, PathBuf},
    process::Command,
};
use sync_common::config::{FolderConfig, GlobalConfig, SyncMode};
use uuid::Uuid;

/// Returns the standard path to `config.toml`.
pub fn default_config_path() -> PathBuf {
    if let Ok(cfg_dir) = std::env::var("XDG_CONFIG_HOME") {
        PathBuf::from(cfg_dir).join("syncd").join("config.toml")
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config").join("syncd").join("config.toml")
    } else {
        PathBuf::from("config.toml")
    }
}

/// Load `GlobalConfig` from disk.
pub fn load_config(path: &Path) -> anyhow::Result<GlobalConfig> {
    let content = std::fs::read_to_string(path)?;
    let cfg: GlobalConfig = toml::from_str(&content)?;
    Ok(cfg)
}

/// Save `GlobalConfig` to disk.
pub fn save_config(path: &Path, config: &GlobalConfig) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let toml_str = toml::to_string_pretty(config)?;
    std::fs::write(path, toml_str)?;
    Ok(())
}

/// Add a new folder to `GlobalConfig`, save to file, and signal daemon.
pub fn add_folder_to_config(
    path: &Path,
    name: String,
    local_path: PathBuf,
    remote_target: String,
    mode: SyncMode,
    exclude_patterns: Vec<String>,
) -> anyhow::Result<FolderConfig> {
    let mut cfg = load_config(path).unwrap_or_else(|_| GlobalConfig {
        socket_path: None,
        state_dir: None,
        log_dir: None,
        log_max_size_bytes: 26214400,
        log_max_archives: 10,
        max_concurrent_transfers: 4,
        default_bandwidth_limit_bps: 0,
        debounce_quiet_ms: 3000,
        debounce_max_wait_ms: 60000,
        default_remote_target: "gdrive:Backups".to_string(),
        folders: Vec::new(),
    });

    // Reuse existing anchor UUID if re-adding an existing directory
    let folder_id = {
        let anchor = local_path.join(".syncd-anchor");
        if let Ok(contents) = std::fs::read_to_string(&anchor) {
            Uuid::parse_str(contents.trim()).unwrap_or_else(|_| Uuid::new_v4())
        } else {
            Uuid::new_v4()
        }
    };

    let new_folder = FolderConfig {
        id: folder_id,
        name,
        local_path,
        remote_target,
        mode,
        exclude_patterns,
        empty_folder_protection: true,
    };

    cfg.folders.push(new_folder.clone());
    save_config(path, &cfg)?;
    let _ = reload_syncd_daemon();
    Ok(new_folder)
}

/// Remove a folder by ID from `GlobalConfig`, save, and signal daemon.
pub fn remove_folder_from_config(path: &Path, folder_id: Uuid) -> anyhow::Result<bool> {
    let mut cfg = load_config(path)?;
    let initial_len = cfg.folders.len();
    let mut removed_paths = Vec::new();
    cfg.folders.retain(|f| {
        if f.id == folder_id {
            removed_paths.push(f.local_path.clone());
            false
        } else {
            true
        }
    });

    if cfg.folders.len() != initial_len {
        for lp in removed_paths {
            let _ = std::fs::remove_file(lp.join(".syncd-anchor"));
        }
        save_config(path, &cfg)?;
        let _ = reload_syncd_daemon();
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Update global parameters in `GlobalConfig`, save, and signal daemon.
pub fn update_global_settings(
    path: &Path,
    parallel_transfers: Option<usize>,
    bandwidth_limit_bps: Option<u64>,
    debounce_quiet_ms: Option<u64>,
    debounce_max_wait_ms: Option<u64>,
    default_remote_target: Option<String>,
) -> anyhow::Result<()> {
    let mut cfg = load_config(path)?;

    if let Some(p) = parallel_transfers {
        cfg.max_concurrent_transfers = p.max(1);
    }
    if let Some(b) = bandwidth_limit_bps {
        cfg.default_bandwidth_limit_bps = b;
    }
    if let Some(q) = debounce_quiet_ms {
        cfg.debounce_quiet_ms = q;
    }
    if let Some(m) = debounce_max_wait_ms {
        cfg.debounce_max_wait_ms = m;
    }
    if let Some(r) = default_remote_target {
        cfg.default_remote_target = r;
    }

    save_config(path, &cfg)?;
    let _ = reload_syncd_daemon();
    Ok(())
}

/// Signal `syncd` to reload configuration live (SIGHUP or systemctl).
pub fn reload_syncd_daemon() -> anyhow::Result<()> {
    // 1. Try systemctl --user reload syncd
    let status = Command::new("systemctl")
        .arg("--user")
        .arg("reload")
        .arg("syncd")
        .status();

    if let Ok(s) = status {
        if s.success() {
            return Ok(());
        }
    }

    // 2. Fallback: find pid of syncd and send SIGHUP
    #[cfg(unix)]
    {
        if let Ok(output) = Command::new("pgrep").arg("-x").arg("syncd").output() {
            let pid_str = String::from_utf8_lossy(&output.stdout);
            for line in pid_str.lines() {
                if let Ok(pid) = line.trim().parse::<i32>() {
                    unsafe {
                        libc::kill(pid, libc::SIGHUP);
                    }
                }
            }
        }
    }

    Ok(())
}
