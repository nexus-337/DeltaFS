# syncd & syncctl — Linux Cloud Sync & Offload Platform

Production-grade, crash-resilient cloud synchronisation and safe file offloading platform for Linux written in Rust. Delegating data transport to the battle-tested **`rclone`** engine, `syncd` ensures zero credential leakage, real-time inotify monitoring, visual ASCII progress bars, configurable parallel uploads, and TOCTOU safety.

---

## ⚡ Quick Start

### 1. Installation
Run the automated installer:
```bash
./install.sh
```
*(Supports Arch Linux, Debian/Ubuntu, Fedora/RHEL/CentOS, openSUSE, Alpine, Void, Solus, and generic Linux).*

### 2. Uninstallation
To remove binaries, systemd service, and optionally purge all data/logs:
```bash
./uninstall.sh
# Or completely purge config, DB, and logs without prompting:
./uninstall.sh --yes --purge
```

---

## 📦 What the Installer Does

1. **Checks for `rclone`**:
   - Detects system package manager (`pacman`, `apt`, `dnf`, `zypper`, `apk`, `xbps`, `eopkg`).
   - If missing, prompts and installs `rclone` using your distro's native package manager.
2. **Scans Rclone Remotes**:
   - Runs `rclone listremotes`.
   - If remotes exist (e.g. `gdrive:`, `s3:`, `onedrive:`), presents an interactive selection menu.
   - If no remotes exist, provides a guided tutorial and offers to launch `rclone config` immediately.
3. **Installs Binaries**:
   - Compiles release binaries (`cargo build --release`) if not already built.
   - Installs `syncd` and `syncctl` to `/usr/local/bin` (with sudo) or `~/.local/bin` (user-level).
4. **Configures the System**:
   - Generates an initial, heavily-documented `~/.config/syncd/config.toml`.
   - Creates `~/.local/share/syncd` (SQLite WAL) and `~/.local/state/syncd/logs`.
   - Configures, reloads, and enables the systemd user service (`systemctl --user enable --now syncd`).

---

## 🌐 Rclone Cloud Remote Setup Guide

If you don't have an `rclone` remote configured yet, run:
```bash
rclone config
```

### Popular Provider Setups:

| Cloud Provider | Remote Type | Configuration Steps |
|---|---|---|
| **Google Drive** | `drive` | Name: `gdrive` &rarr; Type: `drive` &rarr; Leave Client ID blank &rarr; Choose Scope `1` (Full access) &rarr; Authorize in browser. |
| **Amazon S3 / MinIO** | `s3` | Name: `s3` &rarr; Type: `s3` &rarr; Select `AWS` &rarr; Enter Access Key ID & Secret Access Key &rarr; Choose Region. |
| **Microsoft OneDrive** | `onedrive` | Name: `onedrive` &rarr; Type: `onedrive` &rarr; Leave Client ID blank &rarr; Authorize in browser &rarr; Select Personal/Business drive. |
| **Dropbox** | `dropbox` | Name: `dropbox` &rarr; Type: `dropbox` &rarr; Leave Client ID blank &rarr; Authorize in browser. |
| **Backblaze B2** | `b2` | Name: `b2` &rarr; Type: `b2` &rarr; Enter Account ID & Application Key. |
| **Nextcloud / WebDAV** | `webdav` | Name: `nextcloud` &rarr; Type: `webdav` &rarr; Enter URL, username, and app password. |
| **SFTP / SSH** | `sftp` | Name: `myserver` &rarr; Type: `sftp` &rarr; Enter host, user, port, and key path. |

Verify your remote with:
```bash
rclone lsd gdrive:
```

---

## 🛠 Application Architecture & Functions

### 1. `syncd` (Background Daemon)
- **Filesystem Event Engine:** Continuous recursive inotify monitoring with intelligent quiet-window debouncing (suppresses partial/burst writes like compiler targets or video renders).
- **Two Operational Modes:**
  - `continuous_backup`: Continuous 1-way backup. Remote deletions are safely archived to `.Trash-syncd/` in the cloud target before removal.
  - `drop_and_purge`: Safe space offloading. Uploads file &rarr; verifies remote size via `rclone size --json` &rarr; re-stats file atomically to prevent TOCTOU races &rarr; unlinks local file &rarr; recursively prunes empty parent directories.
- **Safety Mechanisms:**
  - **Anchor Canary (`.syncd-anchor`):** Detects unmounted drives or network drops before acting.
  - **Mountinfo Device Tracking:** Polls `/proc/self/mountinfo` for `st_dev` changes; automatically freezes sync if an external drive unmounts.
  - **Empty Folder Lock:** Halts sync if a monitored folder becomes unexpectedly empty.
  - **SQLite WAL Database:** Atomic task claiming and exponential backoff retry scheduling.
- **Parallel Transfers:** Configurable concurrent worker pools regulated by tokio semaphores.
- **Bandwidth Governor:** Global token-bucket rate limiting passed down to rclone (`--bwlimit`).

### 2. `syncctl` (All-in-One Sleek Terminal UI & CLI)
- **`syncctl` (No Arguments):** Launches the modern, full-featured interactive Terminal User Interface (TUI).
- **Tab 1 — Dashboard (`1`):** Live telemetry, aggregate upload speed, bandwidth cap, active in-flight transfers with visual `ratatui` progress bars, and monitored folders overview.
- **Tab 2 — Folders (`2`):** Monitored folders inspector. Add new folders (`a`), remove folders (`d`), pause/resume (`p`), and trigger manual reconciliation walks (`s`).
- **Tab 3 — Transfers (`3`):** In-flight and queued transfers inspector: file paths, bytes transferred, real-time EWMA transfer rate, ETA, and retry counters.
- **Tab 4 — Configuration (`4`):** Visual configuration editor. Edit daemon settings directly (`e`), adjust concurrency on the fly (`+` / `-`), and auto-reload `syncd` without manual restarts.
- **Tab 5 — System Logs (`5`):** Real-time log viewer tailing `~/.local/state/syncd/logs/syncd.log` with syntax-highlighted levels (`INFO`, `WARN`, `ERROR`), follow/scroll toggle (`f`), and clear (`c`).

### Headless CLI Subcommands (Scripts & Automation)
- **`syncctl status`:** Displays formatted tabular summary of all watched folders, sync states, pending tasks, synced file baselines, and active in-flight transfers.
- **`syncctl watch`:** Streams telemetry updates to the terminal.
- **`syncctl pause [-d 30m]`:** Pauses synchronisation indefinitely or with timed expiry (`30s`, `15m`, `2h`).
- **`syncctl resume`:** Resumes a paused folder or all folders.
- **`syncctl limit <rate>`:** Dynamically updates upload bandwidth cap without restarting (`10MB/s`, `500KB/s`, `0` for unlimited).
- **`syncctl scan`:** Triggers immediate reconciliation walk to index un-notified changes.
- **`syncctl flush`:** Flushes all in-flight and queued transfers, resets transfer state, and rescans folders.
- **`syncctl default-remote [target]`:** Views or updates the default remote folder used when adding new sync folders.

---

## 🖥 Sleek Interactive Terminal UI (TUI)

Simply run:
```bash
syncctl
```

### Hotkey Reference
| Key | Action | Description |
|---|---|---|
| `Tab` / `Shift+Tab` | Switch Tabs | Cycle forward / backward through Dashboard, Folders, Transfers, Config, and Logs |
| `1` – `5` | Jump to Tab | Quickly open Dashboard (`1`), Folders (`2`), Transfers (`3`), Config (`4`), Logs (`5`) |
| `↑` / `k`, `↓` / `j` | Navigate | Move selection up or down within tables and lists |
| `a` | Add Folder | Open interactive modal to add a new folder to `config.toml` |
| `d` | Delete Folder | Delete selected folder from configuration with confirmation |
| `p` | Pause / Resume | Toggle pause on selected folder or enter timed pause duration (e.g. `15m`, `2h`) |
| `l` | Bandwidth Limit | Open modal to set upload bandwidth cap (`10MB/s`, `1GB/s`, `0` for unlimited) |
| `s` | Scan | Trigger immediate folder reconciliation scan |
| `f` / `F` | Flush Transfers | Abort active transfers, reset upload queue, and rescan folders from disk |
| `+` / `-` | Concurrency | Increase or decrease `parallel_transfers` on the fly and reload daemon |
| `e` / `c` | Edit Config | Open modal form to adjust concurrency, bandwidth cap, debounce, and default remote |
| `?` | Help | Toggle the interactive cheat sheet modal |
| `q` / `Esc` | Quit / Close | Close open modal or exit the TUI safely (restores terminal) |

---

## 🖥 Terminal Telemetry Dashboard Preview

When running `syncctl watch`:

```text
─── syncd Live Telemetry ──────────────────────────────────────────
 Sampled: 2026-11-12 22:50:00 UTC   │   Overall Speed: 8.4 MiB/s   │   Bandwidth Cap: Unlimited
 Parallel Uploads In-Flight: 3      │   Managed Folders: 2

Active In-Flight Transfers:
 • [ 12] UPLOAD  [████████████████░░░░]  80.0% (80.0 MiB / 100.0 MiB @ 4.2 MiB/s ETA: 5s)  renders/scene_01.mp4
 • [ 13] UPLOAD  [██████████░░░░░░░░░░]  50.0% (25.0 MiB /  50.0 MiB @ 2.8 MiB/s ETA: 9s)  photos/raw/dsc_0492.arw
 • [ 14] UPLOAD  [████░░░░░░░░░░░░░░░░]  20.0% ( 2.0 MiB /  10.0 MiB @ 1.4 MiB/s ETA: 6s)  documents/report.pdf

╭───────────┬──────────┬─────────┬──────────┬──────────┬───────┬──────┬─────────────────────┬───────────────────────────────╮
│ Name      ┆ State    ┆ Pending ┆ Baseline ┆ Uploaded ┆ Freed ┆ Lock ┆ Local Path          ┆ Remote Target                 │
╞═══════════╪══════════╪═════════╪══════════╪══════════╪═══════╪══════╪═════════════════════╪═══════════════════════════════╡
│ documents ┆ Syncing  ┆       0 ┆      142 ┆ 107.0 MB ┆   0 B ┆  OK  ┆ /home/user/Documents┆ gdrive:Backups/Documents      │
│ renders   ┆ Syncing  ┆       2 ┆       18 ┆   2.4 GB ┆2.4 GB ┆  OK  ┆ /home/user/Renders  ┆ s3://my-bucket/renders        │
╰───────────┴──────────┴─────────┴──────────┴──────────┴───────┴──────┴─────────────────────┴───────────────────────────────╯
Press Ctrl+C to stop watching.
```

---

## ⚙️ Configuration Reference (`~/.config/syncd/config.toml`)

```toml
# Unix socket for IPC
socket_path = "/run/user/1000/syncd.sock"

# SQLite WAL database and operational state
state_dir = "~/.local/share/syncd"

# Directory for rotating gzip logs
log_dir = "~/.local/state/syncd/logs"

# Number of parallel uploads across all folders (aliases: parallel_transfers, parallel_uploads)
parallel_transfers = 4

# Global bandwidth cap in bytes/sec (0 = unlimited, e.g. 10485760 for 10 MiB/s)
default_bandwidth_limit_bps = 0

# Time (ms) a path must stay quiet before queuing (default: 3000ms)
debounce_quiet_ms = 3000

# Maximum wait (ms) before flushing continuously modified files (default: 60000ms)
debounce_max_wait_ms = 60000

# Default remote folder used when adding new sync folders via syncctl
default_remote_target = "gdrive:Backups"

# ─────────────────────────────────────────────────────────────────────────────
# Watched Folders
# ─────────────────────────────────────────────────────────────────────────────

# Example 1: Continuous Backup
[[folders]]
id = "11111111-2222-3333-4444-555555555555"
name = "documents"
local_path = "/home/user/Documents"
remote_target = "gdrive:Backups/Documents"
mode = "continuous_backup"
exclude_patterns = [
    "*.tmp",
    ".git/",
    "node_modules/",
    "target/",
    "*.part"
]
empty_folder_protection = true

# Example 2: Drop & Purge (Space Offloading)
[[folders]]
id = "22222222-3333-4444-5555-666666666666"
name = "video_renders"
local_path = "/home/user/Renders/Completed"
remote_target = "s3:my-bucket/renders"
mode = "drop_and_purge"
exclude_patterns = [
    "*.crdownload"
]
empty_folder_protection = false
```

Reload config live without daemon restart:
```bash
systemctl --user reload syncd
```
