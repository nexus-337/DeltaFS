#!/usr/bin/env bash
# ==============================================================================
# syncd & syncctl — Comprehensive Installer for Linux
#
# Supported distributions:
#   - Arch Linux / Manjaro / EndeavourOS (pacman)
#   - Debian / Ubuntu / Linux Mint / Pop!_OS (apt)
#   - Fedora / RHEL / CentOS / Rocky / Alma (dnf/yum)
#   - openSUSE / SLES (zypper)
#   - Alpine Linux (apk)
#   - Void Linux (xbps)
#   - Solus (eopkg)
#   - Generic Linux (via official rclone install script)
# ==============================================================================

set -euo pipefail

# ── Color Palette & Formatting ────────────────────────────────────────────────
BOLD="\033[1m"
DIM="\033[2m"
GREEN="\033[32;1m"
BLUE="\033[34;1m"
CYAN="\033[36;1m"
YELLOW="\033[33;1m"
RED="\033[31;1m"
RESET="\033[0m"

log_info() {
    printf "${BLUE}ℹ${RESET} %b\n" "$*"
}

log_success() {
    printf "${GREEN}✔${RESET} %b\n" "$*"
}

log_warn() {
    printf "${YELLOW}⚠${RESET} %b\n" "$*"
}

log_error() {
    printf "${RED}✖${RESET} %b\n" "$*"
}

log_header() {
    printf "\n${BOLD}${CYAN}=== %s ===${RESET}\n" "$*"
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
NON_INTERACTIVE=false
PREFIX="${PREFIX:-}"
DEFAULT_REMOTE="${DEFAULT_REMOTE:-}"

while [ $# -gt 0 ]; do
    case "$1" in
        -y|--yes|--non-interactive)
            NON_INTERACTIVE=true
            shift
            ;;
        --default-remote=*|--remote=*)
            DEFAULT_REMOTE="${1#*=}"
            shift
            ;;
        --default-remote|--remote)
            shift
            DEFAULT_REMOTE="$1"
            shift
            ;;
        --prefix=*)
            PREFIX="${1#*=}"
            shift
            ;;
        --prefix)
            shift
            PREFIX="$1"
            shift
            ;;
        -h|--help)
            echo "Usage: $0 [OPTIONS]"
            echo "Options:"
            echo "  --prefix <DIR>                  Install prefix (default: ~/.local or /usr/local)"
            echo "  --default-remote <TARGET>       Default remote folder location (e.g. gdrive:Backups)"
            echo "  -y, --yes, --non-interactive    Run non-interactively using safe defaults"
            echo "  -h, --help                      Show this help message"
            exit 0
            ;;
        *)
            shift
            ;;
    esac
done

ask_yes_no() {
    local prompt="$1"
    local default_yes="${2:-true}"
    if [ "$NON_INTERACTIVE" = true ]; then
        [ "$default_yes" = true ] && return 0 || return 1
    fi
    local choice_hint="[Y/n]"
    [ "$default_yes" = false ] && choice_hint="[y/N]"
    while true; do
        printf "${BOLD}%s %s: ${RESET}" "$prompt" "$choice_hint"
        read -r response
        response="$(echo "$response" | tr '[:upper:]' '[:lower:]')"
        if [ -z "$response" ]; then
            [ "$default_yes" = true ] && return 0 || return 1
        elif [ "$response" = "y" ] || [ "$response" = "yes" ]; then
            return 0
        elif [ "$response" = "n" ] || [ "$response" = "no" ]; then
            return 1
        else
            echo "Please enter 'y' or 'n'."
        fi
    done
}

# ── Welcome Banner ────────────────────────────────────────────────────────────
printf "${BOLD}${CYAN}"
cat << 'EOF'
    ____       _ _        _____ ____  
   |  _ \  ___| | |_ __ _|  ___/ ___| 
   | | | |/ _ \ | __/ _` | |_  \___ \ 
   | |_| |  __/ | || (_| |  _|  ___) |
   |____/ \___|_|\__\__,_|_|   |____/ 
EOF
printf "${RESET}"
printf "${BOLD}syncd & syncctl — Production Cloud Sync & Offload Platform${RESET}\n"
printf "${DIM}Real-time inotify, rclone engine, live progress bars, SQLite WAL safety${RESET}\n\n"

# ── 1. Detect Linux Distribution ──────────────────────────────────────────────
log_header "1. Detecting Linux Environment"

DISTRO_ID="unknown"
DISTRO_NAME="Generic Linux"
DISTRO_LIKE=""

if [ -f /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    DISTRO_ID="${ID:-unknown}"
    DISTRO_NAME="${NAME:-Linux}"
    DISTRO_LIKE="${ID_LIKE:-}"
elif [ -f /etc/arch-release ]; then
    DISTRO_ID="arch"
    DISTRO_NAME="Arch Linux"
elif [ -f /etc/debian_version ]; then
    DISTRO_ID="debian"
    DISTRO_NAME="Debian"
fi

log_info "Detected Operating System: ${BOLD}${DISTRO_NAME}${RESET} (id: ${DISTRO_ID})"

# ── 2. Check and Install Rclone ────────────────────────────────────────────────
log_header "2. Checking Cloud Engine (rclone)"

install_rclone() {
    log_info "Attempting to install rclone for ${DISTRO_NAME}..."
    local installed=false

    if command -v pacman >/dev/null 2>&1; then
        log_info "Running: sudo pacman -S --needed rclone"
        sudo pacman -S --needed --noconfirm rclone && installed=true
    elif command -v apt-get >/dev/null 2>&1; then
        log_info "Running: sudo apt-get update && sudo apt-get install -y rclone"
        sudo apt-get update && sudo apt-get install -y rclone && installed=true
    elif command -v dnf >/dev/null 2>&1; then
        log_info "Running: sudo dnf install -y rclone"
        sudo dnf install -y rclone && installed=true
    elif command -v yum >/dev/null 2>&1; then
        log_info "Running: sudo yum install -y rclone"
        sudo yum install -y rclone && installed=true
    elif command -v zypper >/dev/null 2>&1; then
        log_info "Running: sudo zypper install -y rclone"
        sudo zypper install -y rclone && installed=true
    elif command -v apk >/dev/null 2>&1; then
        log_info "Running: sudo apk add rclone"
        sudo apk add rclone && installed=true
    elif command -v xbps-install >/dev/null 2>&1; then
        log_info "Running: sudo xbps-install -Sy rclone"
        sudo xbps-install -Sy rclone && installed=true
    elif command -v eopkg >/dev/null 2>&1; then
        log_info "Running: sudo eopkg install -y rclone"
        sudo eopkg install -y rclone && installed=true
    fi

    if [ "$installed" = false ]; then
        log_warn "Standard package manager not recognized or failed. Trying official rclone install script..."
        if command -v curl >/dev/null 2>&1; then
            curl https://rclone.org/install.sh | sudo bash && installed=true
        else
            log_error "curl not found! Please install curl or install rclone manually from https://rclone.org/downloads/"
            return 1
        fi
    fi

    if command -v rclone >/dev/null 2>&1; then
        log_success "rclone installed successfully: $(rclone version | head -n 1)"
        return 0
    else
        log_error "rclone installation could not be completed automatically."
        return 1
    fi
}

if command -v rclone >/dev/null 2>&1; then
    RCLONE_VER="$(rclone version | head -n 1)"
    log_success "rclone is already installed: ${BOLD}${RCLONE_VER}${RESET} ($(command -v rclone))"
else
    log_warn "rclone was not found on your system."
    log_info "syncd relies on rclone to perform zero-credential-leak, high-performance cloud transfers."
    if ask_yes_no "Would you like to install rclone now?" true; then
        install_rclone || {
            log_error "Failed to install rclone. Please install rclone manually and re-run this script."
            exit 1
        }
    else
        log_error "rclone is mandatory for cloud synchronisation. Aborting."
        exit 1
    fi
fi

# ── 3. Rclone Remote Detection & Configuration Guide ──────────────────────────
log_header "3. Cloud Remote Configuration"

probe_remotes() {
    rclone listremotes 2>/dev/null || true
}

SELECTED_REMOTE=""
REMOTES=()
while IFS= read -r line; do
    [ -n "$line" ] && REMOTES+=("$line")
done < <(probe_remotes)

show_rclone_guide() {
    printf "\n${BOLD}${YELLOW}── No Rclone Remotes Found! How to Set Up a Cloud Remote ──${RESET}\n"
    cat << 'EOF'
rclone needs at least one configured remote to talk to your cloud storage.
Common storage providers supported:
  • Google Drive     (provider: 'drive')
  • Amazon S3 / Ceph (provider: 's3')
  • Microsoft OneDrive (provider: 'onedrive')
  • Dropbox          (provider: 'dropbox')
  • Backblaze B2     (provider: 'b2')
  • Nextcloud / WebDAV (provider: 'webdav')
  • SFTP / SSH       (provider: 'sftp')

Quick Step-by-Step:
  1. Run command:  rclone config
  2. Type:         n  (New remote)
  3. Enter name:   myremote (e.g. gdrive, s3backup, onedrive)
  4. Select type:  e.g. drive for Google Drive, s3 for Amazon S3
  5. Follow the on-screen OAuth browser authentication prompt.
  6. Type:         q  (Quit config)
EOF
    printf "${BOLD}${YELLOW}────────────────────────────────────────────────────────────${RESET}\n\n"
}

if [ -n "$DEFAULT_REMOTE" ]; then
    log_info "Using specified default remote folder: ${BOLD}${DEFAULT_REMOTE}${RESET}"
    SELECTED_REMOTE="$DEFAULT_REMOTE"
else
    if [ ${#REMOTES[@]} -eq 0 ]; then
        show_rclone_guide
        if [ "$NON_INTERACTIVE" = false ] && ask_yes_no "Would you like to run 'rclone config' right now to configure a remote?" true; then
            rclone config
            while IFS= read -r line; do
                [ -n "$line" ] && REMOTES+=("$line")
            done < <(probe_remotes)
        fi
    fi

    if [ ${#REMOTES[@]} -gt 0 ]; then
        log_success "Found ${#REMOTES[@]} configured rclone remote(s):"
        for i in "${!REMOTES[@]}"; do
            printf "   [%d] ${CYAN}%s${RESET}\n" "$((i+1))" "${REMOTES[$i]}"
        done
        printf "   [%d] ${DIM}(Use local directory or custom path instead)${RESET}\n" "$(( ${#REMOTES[@]} + 1 ))"

        if [ "$NON_INTERACTIVE" = false ]; then
            printf "\n${BOLD}Select an rclone remote for your default sync destination [1-%d] (default: 1): ${RESET}" "$(( ${#REMOTES[@]} + 1 ))"
            read -r remote_choice
            remote_choice="${remote_choice:-1}"

            if [[ "$remote_choice" =~ ^[0-9]+$ ]] && [ "$remote_choice" -ge 1 ] && [ "$remote_choice" -le "${#REMOTES[@]}" ]; then
                idx=$((remote_choice - 1))
                CHOSEN_BASE="${REMOTES[$idx]}"
                printf "${BOLD}Enter default remote subfolder on %s (e.g. 'Backups', press Enter for 'Backups'): ${RESET}" "$CHOSEN_BASE"
                read -r subfolder
                subfolder="${subfolder:-Backups}"
                subfolder="$(echo "$subfolder" | sed 's|^/||')"
                SELECTED_REMOTE="${CHOSEN_BASE}${subfolder}"
            else
                printf "${BOLD}Enter custom remote target or local path [file://${HOME}/.local/share/syncd/mock_remote]: ${RESET}"
                read -r custom_remote
                SELECTED_REMOTE="${custom_remote:-file://${HOME}/.local/share/syncd/mock_remote}"
            fi

            printf "\n${BOLD}Confirm default remote folder for new sync folders [${SELECTED_REMOTE}]: ${RESET}"
            read -r confirmed_remote
            DEFAULT_REMOTE="${confirmed_remote:-$SELECTED_REMOTE}"
        else
            DEFAULT_REMOTE="${REMOTES[0]}Backups"
        fi
    else
        log_warn "No remotes configured. Using a local directory simulation as default target."
        if [ "$NON_INTERACTIVE" = false ]; then
            printf "${BOLD}Enter default remote target for new sync folders [file://${HOME}/.local/share/syncd/mock_remote]: ${RESET}"
            read -r custom_remote
            DEFAULT_REMOTE="${custom_remote:-file://${HOME}/.local/share/syncd/mock_remote}"
        else
            DEFAULT_REMOTE="file://${HOME}/.local/share/syncd/mock_remote"
        fi
    fi
    SELECTED_REMOTE="$DEFAULT_REMOTE"
fi

log_info "Configured default cloud remote target: ${BOLD}${DEFAULT_REMOTE}${RESET}"

# ── 4. Build or Locate Binaries ───────────────────────────────────────────────
log_header "4. Building and Installing Binaries"

TARGET_RELEASE="${SCRIPT_DIR}/target/release"
NEED_BUILD=false

if [ ! -f "${TARGET_RELEASE}/syncd" ] || [ ! -f "${TARGET_RELEASE}/syncctl" ]; then
    NEED_BUILD=true
fi

if [ "$NEED_BUILD" = true ]; then
    log_info "Release binaries not found. Building with cargo..."
    if ! command -v cargo >/dev/null 2>&1; then
        log_warn "Cargo (Rust toolchain) was not found."
        if ask_yes_no "Install Rust via rustup now?" true; then
            curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
            # shellcheck disable=SC1091
            source "$HOME/.cargo/env"
        else
            log_error "Cannot build without cargo. Please install Rust (https://rustup.rs/) and re-run."
            exit 1
        fi
    fi
    log_info "Building syncd and syncctl (cargo build --release)..."
    (cd "$SCRIPT_DIR" && SQLX_OFFLINE=true cargo build --release)
fi

# Determine installation location
INSTALL_BIN_DIR="/usr/local/bin"
USE_SUDO=false

if [ -n "$PREFIX" ]; then
    INSTALL_BIN_DIR="${PREFIX}/bin"
    mkdir -p "$INSTALL_BIN_DIR"
    USE_SUDO=false
elif [ -w "$INSTALL_BIN_DIR" ]; then
    USE_SUDO=false
elif command -v sudo >/dev/null 2>&1 && [ "$NON_INTERACTIVE" = false ] && ask_yes_no "Install binaries system-wide to /usr/local/bin with sudo?" true; then
    USE_SUDO=true
else
    # Prefer ~/.local/bin; gracefully fallback to ~/.cargo/bin if ~/.local is unwritable
    if mkdir -p "${HOME}/.local/bin" 2>/dev/null; then
        INSTALL_BIN_DIR="${HOME}/.local/bin"
    elif [ -d "${HOME}/.cargo/bin" ] && [ -w "${HOME}/.cargo/bin" ]; then
        INSTALL_BIN_DIR="${HOME}/.cargo/bin"
    else
        INSTALL_BIN_DIR="${HOME}/bin"
        mkdir -p "$INSTALL_BIN_DIR" 2>/dev/null || INSTALL_BIN_DIR="${SCRIPT_DIR}/bin"
        mkdir -p "$INSTALL_BIN_DIR" 2>/dev/null || true
    fi
    USE_SUDO=false
fi

log_info "Installing binaries to: ${BOLD}${INSTALL_BIN_DIR}${RESET}"

if [ "$USE_SUDO" = true ]; then
    sudo install -m 755 "${TARGET_RELEASE}/syncd" "${INSTALL_BIN_DIR}/syncd"
    sudo install -m 755 "${TARGET_RELEASE}/syncctl" "${INSTALL_BIN_DIR}/syncctl"
else
    install -m 755 "${TARGET_RELEASE}/syncd" "${INSTALL_BIN_DIR}/syncd"
    install -m 755 "${TARGET_RELEASE}/syncctl" "${INSTALL_BIN_DIR}/syncctl"
fi

log_success "Binaries installed:"
log_success "  • ${INSTALL_BIN_DIR}/syncd"
log_success "  • ${INSTALL_BIN_DIR}/syncctl"

# Check if INSTALL_BIN_DIR is in PATH
if [[ ":$PATH:" != *":$INSTALL_BIN_DIR:"* ]]; then
    log_warn "${INSTALL_BIN_DIR} is not in your current PATH!"
    log_warn "Add this line to your ~/.bashrc or ~/.zshrc:  export PATH=\"${INSTALL_BIN_DIR}:\$PATH\""
fi

# ── 5. Setup Configuration and Working Directories ────────────────────────────
log_header "5. Initializing Configuration & Directories"

if [ -n "$PREFIX" ]; then
    CONFIG_DIR="${PREFIX}/config/syncd"
    STATE_DIR="${PREFIX}/share/syncd"
    LOG_DIR="${PREFIX}/logs"
    SYSTEMD_USER_DIR="${PREFIX}/systemd/user"
else
    CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/syncd"
    STATE_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/syncd"
    LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/syncd/logs"
    SYSTEMD_USER_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
fi

# Attempt directory creation, falling back to workspace subdirs if user dirs are restricted
if ! mkdir -p "$CONFIG_DIR" "$STATE_DIR" "$LOG_DIR" 2>/dev/null; then
    CONFIG_DIR="${SCRIPT_DIR}/.syncd-runtime/config"
    STATE_DIR="${SCRIPT_DIR}/.syncd-runtime/state"
    LOG_DIR="${SCRIPT_DIR}/.syncd-runtime/logs"
    mkdir -p "$CONFIG_DIR" "$STATE_DIR" "$LOG_DIR"
fi
mkdir -p "$SYSTEMD_USER_DIR" 2>/dev/null || true

CONFIG_FILE="${CONFIG_DIR}/config.toml"
BACKUP_MADE=false
SKIP_TEMPLATE=false

if [ -f "$CONFIG_FILE" ]; then
    BACKUP_FILE="${CONFIG_FILE}.bak.$(date +%s)"
    cp "$CONFIG_FILE" "$BACKUP_FILE"
    BACKUP_MADE=true
    log_info "Existing config backed up to ${BACKUP_FILE}"

    RETAIN_EXISTING=true
    if [ "$NON_INTERACTIVE" = false ]; then
        if ! ask_yes_no "Existing configuration found. Keep existing configuration and update default remote target?" true; then
            RETAIN_EXISTING=false
        fi
    fi

    if [ "$RETAIN_EXISTING" = true ]; then
        if grep -q "default_remote_target" "$CONFIG_FILE"; then
            sed -i "s|^default_remote_target = .*|default_remote_target = \"${DEFAULT_REMOTE}\"|" "$CONFIG_FILE"
        elif grep -q "default_remote " "$CONFIG_FILE" || grep -q "default_remote=" "$CONFIG_FILE"; then
            sed -i "s|^default_remote = .*|default_remote_target = \"${DEFAULT_REMOTE}\"|" "$CONFIG_FILE"
        else
            if grep -q "debounce_max_wait_ms" "$CONFIG_FILE"; then
                sed -i "/debounce_max_wait_ms/a default_remote_target = \"${DEFAULT_REMOTE}\"" "$CONFIG_FILE"
            else
                sed -i "1i default_remote_target = \"${DEFAULT_REMOTE}\"" "$CONFIG_FILE"
            fi
        fi
        log_success "Updated default_remote_target to '${DEFAULT_REMOTE}' in existing config: ${BOLD}${CONFIG_FILE}${RESET}"
        SKIP_TEMPLATE=true
    fi
fi

if [ "$SKIP_TEMPLATE" = false ]; then
    SAMPLE_FOLDER_ID="$(uuidgen 2>/dev/null || cat /proc/sys/kernel/random/uuid 2>/dev/null || echo "11111111-2222-3333-4444-555555555555")"
    DOCS_DIR="${HOME}/Documents"
    mkdir -p "$DOCS_DIR" 2>/dev/null || DOCS_DIR="${SCRIPT_DIR}/sync_sample"
    mkdir -p "$DOCS_DIR" 2>/dev/null || true

    cat > "$CONFIG_FILE" << EOF
# ==============================================================================
# syncd — Real-Time Cloud Synchronisation & Safe File Offloading Configuration
# ==============================================================================

# Unix domain socket for syncctl IPC communication
# Default: \$XDG_RUNTIME_DIR/syncd.sock
socket_path = "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/syncd.sock"

# Directory for SQLite WAL database (task queue, state tracking)
state_dir = "${STATE_DIR}"

# Directory for rotating gzip logs
log_dir = "${LOG_DIR}"

# Maximum log file size before automatic rotation (bytes, default: 25 MiB)
log_max_size_bytes = 26214400

# Number of rotated gzip log archives to retain
log_max_archives = 10

# Maximum number of parallel upload transfers across all folders (default: 4)
# Configurable key aliases: parallel_transfers, parallel_uploads, max_concurrent_transfers
parallel_transfers = 4

# Global upload bandwidth cap in bytes/sec (0 = unlimited)
default_bandwidth_limit_bps = 0

# Debounce quiet window (ms): time file must remain quiet before queuing (default: 3000ms = 3s)
debounce_quiet_ms = 3000

# Debounce max wait (ms): starvation cap for continuously modified files (default: 60000ms = 60s)
debounce_max_wait_ms = 60000

# Default remote folder used when adding new sync folders via syncctl
default_remote_target = "${DEFAULT_REMOTE}"

# ─────────────────────────────────────────────────────────────────────────────
# Watched Folders
# (No folders are configured by default. Add folders via 'syncctl' TUI or uncomment below)
# ─────────────────────────────────────────────────────────────────────────────

# Example 1: Continuous 1-Way Backup (Uncomment or add via 'syncctl' TUI):
# [[folders]]
# id = "${SAMPLE_FOLDER_ID}"
# name = "documents"
# local_path = "${DOCS_DIR}"
# remote_target = "${DEFAULT_REMOTE}"
# mode = "continuous_backup"
# exclude_patterns = [
#     "*.tmp",
#     ".git/",
#     "node_modules/",
#     "target/",
#     "*.part"
# ]
# empty_folder_protection = true

# Example 2: Safe "Drop & Purge" Space Offloader (Disabled by default, un-comment to use)
# [[folders]]
# id = "22222222-3333-4444-5555-666666666666"
# name = "render_offload"
# local_path = "${HOME}/Renders"
# remote_target = "${DEFAULT_REMOTE}/renders"
# mode = "drop_and_purge"
# exclude_patterns = ["*.crdownload"]
# empty_folder_protection = false
EOF

    log_success "Created configuration file: ${BOLD}${CONFIG_FILE}${RESET}"
fi

# ── 6. Setup Systemd User Service ─────────────────────────────────────────────
log_header "6. Setting Up Systemd Service"

SERVICE_INSTALLED=false
if [ -d "$SYSTEMD_USER_DIR" ] && [ -w "$SYSTEMD_USER_DIR" ]; then
    SERVICE_FILE="${SYSTEMD_USER_DIR}/syncd.service"
    cat > "$SERVICE_FILE" << EOF
[Unit]
Description=Real-Time Cloud Synchronization and Safe File Offloading Daemon
Documentation=man:syncd(1)
After=network-online.target

[Service]
Type=simple
ExecStart=${INSTALL_BIN_DIR}/syncd --config ${CONFIG_FILE}
ExecReload=/bin/kill -HUP \$MAINPID
Restart=on-failure
RestartSec=3s

# Clean shutdown: give syncd 20s to complete in-flight rclone transfers
TimeoutStopSec=20s
KillMode=mixed

# Security hardening
NoNewPrivileges=true
PrivateTmp=true

[Install]
WantedBy=default.target
EOF
    log_success "Installed systemd user service: ${SERVICE_FILE}"
    SERVICE_INSTALLED=true
else
    log_info "Systemd user service directory (${SYSTEMD_USER_DIR}) not writable in current environment."
    log_info "Generated standalone syncd service file at: ${CONFIG_DIR}/syncd.service"
    cat > "${CONFIG_DIR}/syncd.service" << EOF
[Unit]
Description=Real-Time Cloud Synchronization and Safe File Offloading Daemon
After=network-online.target

[Service]
Type=simple
ExecStart=${INSTALL_BIN_DIR}/syncd --config ${CONFIG_FILE}
ExecReload=/bin/kill -HUP \$MAINPID
Restart=on-failure
RestartSec=3s
TimeoutStopSec=20s
KillMode=mixed

[Install]
WantedBy=default.target
EOF
fi

if [ "$SERVICE_INSTALLED" = true ] && command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload 2>/dev/null || true
    if ask_yes_no "Enable and start the syncd user service now?" true; then
        systemctl --user enable --now syncd 2>/dev/null || true
        sleep 1
        if systemctl --user is-active --quiet syncd 2>/dev/null; then
            log_success "syncd daemon is actively running!"
        else
            log_warn "syncd service was started, check status with: systemctl --user status syncd"
        fi
    else
        log_info "You can start syncd anytime with: systemctl --user enable --now syncd"
    fi
else
    log_info "You can run syncd directly: ${INSTALL_BIN_DIR}/syncd --config ${CONFIG_FILE}"
fi

# ── 7. Application Overview & Usage Guide ──────────────────────────────────────
log_header "7. Application Overview & How to Use"

cat << 'EOF'
syncd is designed for zero data loss, high performance, and crash resilience:

1. System Architecture:
   • syncd (Daemon): Runs in the background, monitors filesystem via recursive inotify,
     debounces file bursts, and spawns parallel rclone transfers.
   • syncctl (CLI): Real-time monitor and management control client. Communicates with syncd
     over a high-speed Unix Domain Socket.

2. Synchronization Modes:
   • continuous_backup: 1-way real-time mirror. Any file created/modified locally is uploaded.
     Deleted local files are archived to .Trash-syncd/ in your cloud destination for safety.
   • drop_and_purge: Space-saver offloading. Uploads -> verifies remote size -> checks
     TOCTOU stat -> unlinks local file -> recursively prunes empty parent directories.

3. Safety Guarantees:
   • Anchor Canary (.syncd-anchor): Detects unmounted drives or missing mounts.
   • Device ID (st_dev) Tracking: Polled via /proc/self/mountinfo to immediately halt operations
     if an external USB or network share unmounts.
   • Empty Folder Protection: Halts sync if a folder suddenly empties out.
   • Atomic SQLite WAL Queue: Survives power cuts, crashes, and network loss.

4. Essential CLI & TUI Commands:
   • syncctl                 Launch full-featured interactive Terminal User Interface (TUI).
   • syncctl status          View folder states, synced files, and active transfers.
   • syncctl watch           Live terminal dashboard with real-time ASCII progress bars,
                             per-file upload speeds, and aggregate speed.
   • syncctl pause [-d 15m]  Pause synchronisation (indefinitely or with timed expiry).
   • syncctl resume          Resume synchronisation.
   • syncctl limit 5MB/s     Set live upload bandwidth limit (0 for unlimited).
   • syncctl scan            Trigger immediate reconciliation walk.
   • syncctl flush           Flush active transfers, reset upload queue, and rescan folders.
   • syncctl default-remote  View or update default remote folder destination.

5. How to Edit Configuration:
   File location: ~/.config/syncd/config.toml
   To adjust parallel upload concurrency:
     parallel_transfers = 6   # Set number of concurrent file uploads
   To add more folders, simply append a new [[folders]] block to config.toml!
   After editing config, reload with:
     systemctl --user reload syncd    # Or send SIGHUP
EOF

printf "\n${BOLD}${GREEN}✔ Installation completed successfully!${RESET}\n"
printf "Run ${BOLD}syncctl status${RESET} or ${BOLD}syncctl watch${RESET} to monitor your transfers.\n\n"
