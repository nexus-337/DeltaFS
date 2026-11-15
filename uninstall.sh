#!/usr/bin/env bash
# ==============================================================================
# syncd & syncctl — Uninstaller for Linux
# ==============================================================================

set -euo pipefail

# ── Color Palette ─────────────────────────────────────────────────────────────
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

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PURGE=false
NON_INTERACTIVE=false

for arg in "$@"; do
    case "$arg" in
        -p|--purge)
            PURGE=true
            ;;
        -y|--yes|--non-interactive)
            NON_INTERACTIVE=true
            ;;
        -h|--help)
            echo "Usage: $0 [OPTIONS]"
            echo "Options:"
            echo "  -p, --purge                     Delete all configuration, database, and log data"
            echo "  -y, --yes, --non-interactive    Proceed without interactive confirmation prompts"
            echo "  -h, --help                      Show this help message"
            exit 0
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

printf "\n${BOLD}${RED}=== syncd & syncctl Uninstaller ===${RESET}\n\n"

if [ "$NON_INTERACTIVE" = false ] && ! ask_yes_no "Are you sure you want to uninstall syncd and syncctl?" true; then
    log_info "Uninstallation aborted."
    exit 0
fi

# ── 1. Stop and Disable Systemd User Service ──────────────────────────────────
log_info "Stopping and disabling syncd systemd service..."

if command -v systemctl >/dev/null 2>&1; then
    if systemctl --user is-active --quiet syncd 2>/dev/null; then
        log_info "Stopping active syncd daemon..."
        systemctl --user stop syncd || true
    fi
    if systemctl --user is-enabled --quiet syncd 2>/dev/null; then
        log_info "Disabling syncd autostart..."
        systemctl --user disable syncd || true
    fi
fi

# Remove systemd service unit
SYSTEMD_USER_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
SERVICE_FILE="${SYSTEMD_USER_DIR}/syncd.service"
if [ -f "$SERVICE_FILE" ]; then
    if rm -f "$SERVICE_FILE" 2>/dev/null; then
        log_success "Removed service file: ${SERVICE_FILE}"
        if command -v systemctl >/dev/null 2>&1; then
            systemctl --user daemon-reload 2>/dev/null || true
        fi
    else
        log_warn "Could not remove ${SERVICE_FILE} (file or directory is read-only). You may remove it manually."
    fi
fi

# ── 2. Remove Binaries ────────────────────────────────────────────────────────
log_info "Removing executable binaries..."

BINARY_LOCATIONS=(
    "${HOME}/.local/bin"
    "/usr/local/bin"
    "${HOME}/.cargo/bin"
)

for dir in "${BINARY_LOCATIONS[@]}"; do
    for bin in syncd syncctl; do
        target="${dir}/${bin}"
        if [ -f "$target" ]; then
            if [ -w "$dir" ]; then
                rm -f "$target"
                log_success "Removed ${target}"
            elif command -v sudo >/dev/null 2>&1; then
                sudo rm -f "$target"
                log_success "Removed ${target} (via sudo)"
            else
                log_warn "Cannot remove ${target} (permission denied). Please run: sudo rm -f ${target}"
            fi
        fi
    done
done

# ── 3. Configuration & State Cleanup ──────────────────────────────────────────
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/syncd"
STATE_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/syncd"
LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/syncd"

remove_data=false

if [ "$PURGE" = true ]; then
    remove_data=true
elif [ "$NON_INTERACTIVE" = false ]; then
    printf "\n"
    if ask_yes_no "Do you also want to remove your configuration, database, and logs?" false; then
        remove_data=true
    fi
fi

if [ "$remove_data" = true ]; then
    log_info "Purging user data and logs..."
    if [ -d "$CONFIG_DIR" ]; then
        rm -rf "$CONFIG_DIR" 2>/dev/null || true
        log_success "Removed configuration directory: ${CONFIG_DIR}"
    fi
    if [ -d "$STATE_DIR" ]; then
        rm -rf "$STATE_DIR" 2>/dev/null || true
        log_success "Removed database & state directory: ${STATE_DIR}"
    fi
    if [ -d "$LOG_DIR" ]; then
        rm -rf "$LOG_DIR" 2>/dev/null || true
        log_success "Removed log directory: ${LOG_DIR}"
    fi
    if [ -d "${SCRIPT_DIR}/.syncd-runtime" ]; then
        rm -rf "${SCRIPT_DIR}/.syncd-runtime"
        log_success "Removed local runtime directory: ${SCRIPT_DIR}/.syncd-runtime"
    fi
else
    log_info "Retaining configuration and state files:"
    [ -d "$CONFIG_DIR" ] && log_info "  • Config: ${CONFIG_DIR}"
    [ -d "$STATE_DIR" ] && log_info "  • State:  ${STATE_DIR}"
    [ -d "$LOG_DIR" ] && log_info "  • Logs:   ${LOG_DIR}"
    log_info "(You can remove these manually or re-run with --purge to delete them)"
fi

printf "\n${BOLD}${GREEN}✔ syncd and syncctl have been uninstalled successfully.${RESET}\n\n"
