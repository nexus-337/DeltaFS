//! Application state for the modern Ratatui TUI.

use std::{
    path::PathBuf,
    time::Instant,
};
use sync_common::{
    config::{GlobalConfig, SyncMode},
    state::TelemetrySnapshot,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Dashboard = 0,
    Folders = 1,
    Transfers = 2,
    Configuration = 3,
    Logs = 4,
}

impl Tab {
    pub const ALL: [Tab; 5] = [
        Tab::Dashboard,
        Tab::Folders,
        Tab::Transfers,
        Tab::Configuration,
        Tab::Logs,
    ];

    pub fn title(&self) -> &'static str {
        match self {
            Tab::Dashboard => " [1] Dashboard ",
            Tab::Folders => " [2] Folders ",
            Tab::Transfers => " [3] Transfers ",
            Tab::Configuration => " [4] Configuration ",
            Tab::Logs => " [5] System Logs ",
        }
    }

    pub fn next(&self) -> Self {
        match self {
            Tab::Dashboard => Tab::Folders,
            Tab::Folders => Tab::Transfers,
            Tab::Transfers => Tab::Configuration,
            Tab::Configuration => Tab::Logs,
            Tab::Logs => Tab::Dashboard,
        }
    }

    pub fn prev(&self) -> Self {
        match self {
            Tab::Dashboard => Tab::Logs,
            Tab::Folders => Tab::Dashboard,
            Tab::Transfers => Tab::Folders,
            Tab::Configuration => Tab::Transfers,
            Tab::Logs => Tab::Configuration,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AddFolderForm {
    pub name: String,
    pub local_path: String,
    pub remote_target: String,
    pub mode: SyncMode,
    pub exclude_patterns: String,
    pub active_field: usize,
}

impl AddFolderForm {
    pub fn new_with_default_remote(default_remote: &str) -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/user".into());
        let target = if default_remote.trim().is_empty() {
            "gdrive:Backups".to_string()
        } else {
            default_remote.trim().to_string()
        };
        Self {
            name: "new_backup".into(),
            local_path: format!("{}/Documents", home),
            remote_target: target,
            mode: SyncMode::ContinuousBackup,
            exclude_patterns: "*.tmp, target/, .git/".into(),
            active_field: 0,
        }
    }
}

impl Default for AddFolderForm {
    fn default() -> Self {
        Self::new_with_default_remote("gdrive:Backups")
    }
}

#[derive(Debug, Clone)]
pub struct EditConfigForm {
    pub parallel_transfers: String,
    pub bandwidth_limit_kbps: String,
    pub debounce_quiet_ms: String,
    pub debounce_max_wait_ms: String,
    pub default_remote_target: String,
    pub active_field: usize,
}

#[derive(Debug, Clone)]
pub enum ModalState {
    None,
    AddFolder(AddFolderForm),
    EditConfig(EditConfigForm),
    SetLimit { input: String },
    PauseDuration { selected_idx: usize },
    ConfirmDeleteFolder { folder_id: Uuid, name: String },
    ConfirmFlush,
    Help,
}

pub struct App {
    pub active_tab: Tab,
    pub telemetry: Option<TelemetrySnapshot>,
    pub selected_folder_idx: usize,
    pub selected_transfer_idx: usize,
    pub selected_queued_idx: usize,
    pub dashboard_scroll: usize,
    pub transfers_scroll: usize,
    pub queued_scroll: usize,
    pub logs_scroll: usize,
    pub config: Option<GlobalConfig>,
    pub config_path: PathBuf,
    pub socket_path: PathBuf,
    pub modal: ModalState,
    pub status_message: Option<(String, Instant, bool)>,
    pub logs: Vec<String>,
    pub is_connected: bool,
    pub should_quit: bool,
}

impl App {
    pub fn new(socket_path: PathBuf, config_path: PathBuf) -> Self {
        let config = super::config_manager::load_config(&config_path).ok();
        Self {
            active_tab: Tab::Dashboard,
            telemetry: None,
            selected_folder_idx: 0,
            selected_transfer_idx: 0,
            selected_queued_idx: 0,
            dashboard_scroll: 0,
            transfers_scroll: 0,
            queued_scroll: 0,
            logs_scroll: 0,
            config,
            config_path,
            socket_path,
            modal: ModalState::None,
            status_message: Some((
                "Connecting to syncd daemon...".into(),
                Instant::now(),
                false,
            )),
            logs: Vec::new(),
            is_connected: false,
            should_quit: false,
        }
    }

    pub fn set_info(&mut self, msg: impl Into<String>) {
        self.status_message = Some((msg.into(), Instant::now(), false));
    }

    pub fn set_error(&mut self, msg: impl Into<String>) {
        self.status_message = Some((msg.into(), Instant::now(), true));
    }

    pub fn reload_local_config(&mut self) {
        if let Ok(cfg) = super::config_manager::load_config(&self.config_path) {
            self.config = Some(cfg);
        }
    }

    pub fn refresh_logs(&mut self) {
        let log_dir = if let Some(ref cfg) = self.config {
            cfg.resolved_log_dir()
        } else if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home).join(".local").join("state").join("syncd").join("logs")
        } else {
            PathBuf::from("logs")
        };

        let log_file = log_dir.join("syncd.log");
        if let Ok(content) = std::fs::read_to_string(log_file) {
            let lines: Vec<String> = content.lines().rev().take(100).map(String::from).collect();
            let mut lines = lines;
            lines.reverse();
            self.logs = lines;
        }
    }
}
