# DeltaFS

> Fast, crash-resilient cloud synchronization and safe local disk offloading for Linux, written in Rust.

DeltaFS combines a background filesystem daemon (`syncd`) with a sleek interactive terminal dashboard and CLI (`syncctl`), delegating cloud transport to **`rclone`** to support 40+ storage backends (Google Drive, AWS S3, OneDrive, Dropbox, Backblaze B2, SFTP, and more).

---

## ⚡ Features

- **Two Sync Modes:**
  - `continuous_backup`: Real-time one-way backup with cloud trash safety (`.Trash-syncd/`).
  - `drop_and_purge`: Offloads files to the cloud, verifies remote size and integrity, and atomically frees local disk space.
- **Resilient & Safe:** Real-time inotify monitoring, burst-write debouncing, TOCTOU race protection, mountpoint disconnect guards, and an atomic SQLite WAL task queue.
- **Interactive TUI Dashboard:** Built with `ratatui` — live transfer speeds, per-file visual progress bars, folder management, and log tailing.
- **Headless CLI:** Scriptable subcommands for status, bandwidth limiting, pausing, and manual scans.
- **Resource Control:** Parallel worker pools, dynamic bandwidth throttling, and systemd user service integration.

---

## 🚀 Quick Start

### Installation
Run the automated installer:
```bash
./install.sh
```
The installer detects your Linux distribution, installs `rclone` if needed, builds release binaries, sets up systemd user services, and guides you through remote configuration.

### Uninstallation
```bash
./uninstall.sh
# To completely purge config, database, and logs:
./uninstall.sh --yes --purge
```

---

## 🖥 Using DeltaFS

### 1. Interactive TUI
Launch the interactive dashboard:
```bash
syncctl
```
- **Tabs (`1`–`5` or `Tab`):** Dashboard, Folders, Transfers, Config, Logs.
- **Hotkeys:** `a` (Add folder), `d` (Delete folder), `p` (Pause/Resume), `l` (Bandwidth limit), `s` (Scan), `+`/`-` (Adjust concurrency), `q` (Quit).

### 2. Command-Line Interface (CLI)
```bash
syncctl status              # Show status of all monitored folders and transfers
syncctl watch               # Stream live telemetry updates
syncctl limit 10MB/s        # Dynamically set upload bandwidth cap (0 for unlimited)
syncctl pause -d 30m        # Pause sync for 30 minutes
syncctl resume              # Resume sync
syncctl scan                # Trigger an immediate reconciliation scan
syncctl flush               # Flush active transfers and rescan
```

---

## ⚙️ Configuration

Configuration is stored at `~/.config/syncd/config.toml` (or managed directly inside the `syncctl` TUI):

### Folder Settings (`[[folders]]`)
- **`local_path`**: Absolute path to the local directory to monitor.
- **`remote_target`**: Destination cloud remote and folder (e.g. `gdrive:Backups` or `s3:my-bucket/data`).
- **`mode`**:
  - `continuous_backup`: Continuous one-way backup; preserves local files.
  - `drop_and_purge`: Space offloading; uploads and verifies remote files, then deletes local copies to free disk space.
- **`exclude_patterns`**: File and folder patterns to ignore (e.g. `["*.tmp", ".git/", "node_modules/"]`).
- **`empty_folder_protection`**: Halts sync if the directory is unexpectedly empty, protecting against unmounted drives.

### Daemon Settings
- **`parallel_transfers`**: Maximum simultaneous uploads (default: `4`).
- **`default_bandwidth_limit_bps`**: Global upload cap in bytes/sec (`0` = unlimited). Can also be updated on the fly with `syncctl limit`.
- **`debounce_quiet_ms`**: Inactivity window (in milliseconds) before queuing a modified file (default: `3000`).

Apply changes live without restarting the daemon:
```bash
systemctl --user reload syncd
```

---

## Contributing & Support

Contributions, bug reports, and feature requests are welcome.

### Issue Reporting
If you encounter unexpected behavior or defects:
1. Inspect the service logs in `syncctl` (Logs view) or review `~/.local/state/syncd/logs/syncd.log`.
2. Ensure any cloud tokens, access keys, or sensitive paths are sanitized.
3. Open an issue on [GitHub Issues](https://github.com/nexus-337/DeltaFS/issues) with your Linux distribution, `rclone --version`, reproduction steps, and relevant log excerpts.

### Pull Requests
1. Fork the repository and create a dedicated feature branch.
2. Verify that workspace tests pass (`cargo test --workspace`) and release builds compile cleanly.
3. Submit a Pull Request detailing the problem solved and changes introduced.

---

## 📄 License

This project is licensed under the [MIT License](LICENSE).
