//! Modern Interactive Terminal User Interface (TUI) for syncctl.

pub mod app;
pub mod config_manager;
pub mod ui;

use std::{
    io::stdout,
    path::PathBuf,
    time::Duration,
};

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use ratatui::{
    backend::CrosstermBackend,
    crossterm::{
        event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
        execute,
        terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
    },
    Terminal,
};
use sync_common::{
    config::SyncMode,
    ipc::{client_framed_split, IpcRequest, IpcRequestCodec, IpcResponse, IpcResponseCodec},
};
use tokio::net::UnixStream;
use tokio_util::codec::{FramedRead, FramedWrite};

use self::app::{AddFolderForm, App, EditConfigForm, ModalState, Tab};

type IpcSink = FramedWrite<tokio::net::unix::OwnedWriteHalf, IpcRequestCodec>;
type IpcStream = FramedRead<tokio::net::unix::OwnedReadHalf, IpcResponseCodec>;

/// RAII terminal cleanup guard ensuring raw mode and alternative screen are restored.
struct TerminalCleanupGuard;

impl Drop for TerminalCleanupGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(stdout(), LeaveAlternateScreen);
    }
}

/// Run the modern full-screen interactive TUI.
pub async fn run_tui(socket_path: PathBuf, config_path: PathBuf) -> anyhow::Result<()> {
    enable_raw_mode().context("enabling raw terminal mode")?;
    let mut stdout = stdout();
    execute!(stdout, EnterAlternateScreen).context("entering alternate screen")?;
    let _guard = TerminalCleanupGuard;

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("creating ratatui terminal")?;

    let mut app = App::new(socket_path.clone(), config_path.clone());
    app.refresh_logs();

    // Connect to daemon IPC for live telemetry stream
    let (mut ipc_stream, mut ipc_sink): (Option<IpcStream>, Option<IpcSink>) = match UnixStream::connect(&socket_path).await {
        Ok(stream) => {
            let (str_in, mut str_out) = client_framed_split(stream);
            let _ = str_out.send(IpcRequest::SubscribeTelemetry).await;
            app.is_connected = true;
            app.set_info("Connected to syncd daemon.");
            (Some(str_in), Some(str_out))
        }
        Err(_) => {
            app.is_connected = false;
            app.set_error("Daemon not running. Connect with 'systemctl --user start syncd'.");
            (None, None)
        }
    };

    let mut tick_interval = tokio::time::interval(Duration::from_millis(150));

    loop {
        if app.should_quit {
            break;
        }

        // Draw current frame
        terminal.draw(|f| ui::render(f, &mut app))?;

        tokio::select! {
            _ = tick_interval.tick() => {
                app.refresh_logs();

                // If not connected, attempt reconnection
                if !app.is_connected {
                    if let Ok(stream) = UnixStream::connect(&socket_path).await {
                        let (str_in, mut str_out) = client_framed_split(stream);
                        let _ = str_out.send(IpcRequest::SubscribeTelemetry).await;
                        ipc_stream = Some(str_in);
                        ipc_sink = Some(str_out);
                        app.is_connected = true;
                        app.set_info("Reconnected to syncd daemon.");
                    }
                }
            }

            // Receive telemetry frames from IPC
            Some(res) = async {
                if let Some(ref mut stream) = ipc_stream {
                    stream.next().await
                } else {
                    futures::future::pending().await
                }
            } => {
                match res {
                    Ok(IpcResponse::TelemetryUpdate(snap)) => {
                        app.telemetry = Some(snap);
                        app.is_connected = true;
                    }
                    Ok(IpcResponse::ServerShuttingDown) => {
                        app.is_connected = false;
                        app.set_error("syncd daemon is shutting down.");
                    }
                    Ok(_) => {}
                    Err(_) => {
                        app.is_connected = false;
                        ipc_stream = None;
                        ipc_sink = None;
                        app.set_error("IPC connection lost. Waiting for daemon...");
                    }
                }
            }

            // Handle keyboard input asynchronously
            _ = tokio::task::spawn_blocking(|| event::poll(Duration::from_millis(50))) => {
                while event::poll(Duration::from_millis(0)).unwrap_or(false) {
                    if let Ok(Event::Key(key)) = event::read() {
                        if key.kind == KeyEventKind::Press {
                            handle_key_event(&mut app, key, &mut ipc_sink).await;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

async fn handle_key_event(
    app: &mut App,
    key: event::KeyEvent,
    ipc_sink: &mut Option<IpcSink>,
) {
    // ── Global quit ──────────────────────────────────────────────────────────
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    // ── When a modal popup is open ───────────────────────────────────────────
    match &mut app.modal {
        ModalState::Help => {
            if key.code == KeyCode::Esc || key.code == KeyCode::Char('?') || key.code == KeyCode::Char('q') {
                app.modal = ModalState::None;
            }
            return;
        }

        ModalState::ConfirmDeleteFolder { folder_id, .. } => {
            let fid = *folder_id;
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    match config_manager::remove_folder_from_config(&app.config_path, fid) {
                        Ok(true) => {
                            app.reload_local_config();
                            if let Some(ref mut snap) = app.telemetry {
                                snap.folders.retain(|f| f.folder_id != fid);
                                snap.active_transfers.retain(|t| t.folder_id != fid);
                                snap.queued_transfers.retain(|t| t.folder_id != fid);
                            }
                            app.set_info("Folder removed from sync and active transfers cancelled.");
                        }
                        Ok(false) => {
                            app.set_error("Folder not found in configuration.");
                        }
                        Err(e) => {
                            app.set_error(format!("Failed to update config: {}", e));
                        }
                    }
                    app.modal = ModalState::None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }

        ModalState::ConfirmFlush => {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    if let Some(sink) = ipc_sink {
                        let _ = sink.send(IpcRequest::FlushTransfers).await;
                        if let Some(ref mut snap) = app.telemetry {
                            snap.active_transfers.clear();
                        }
                        app.set_info("Flushed active transfers! Rescanning folders...");
                    } else {
                        app.set_error("Cannot flush: daemon not connected.");
                    }
                    app.modal = ModalState::None;
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }

        ModalState::PauseDuration { selected_idx } => {
            match key.code {
                KeyCode::Up => {
                    *selected_idx = selected_idx.saturating_sub(1);
                }
                KeyCode::Down => {
                    *selected_idx = (*selected_idx + 1).min(5);
                }
                KeyCode::Enter => {
                    let idx = *selected_idx;
                    app.modal = ModalState::None;

                    let (req, label) = match idx {
                        0 => (IpcRequest::Resume { folder_id: None }, "Resumed all folders."),
                        1 => (IpcRequest::Pause { folder_id: None, duration_secs: Some(30) }, "Paused for 30s."),
                        2 => (IpcRequest::Pause { folder_id: None, duration_secs: Some(300) }, "Paused for 5m."),
                        3 => (IpcRequest::Pause { folder_id: None, duration_secs: Some(900) }, "Paused for 15m."),
                        4 => (IpcRequest::Pause { folder_id: None, duration_secs: Some(3600) }, "Paused for 1h."),
                        _ => (IpcRequest::Pause { folder_id: None, duration_secs: None }, "Paused indefinitely."),
                    };

                    if let Some(sink) = ipc_sink {
                        let _ = sink.send(req).await;
                        app.set_info(label);
                    } else {
                        app.set_error("Cannot pause: daemon not connected.");
                    }
                }
                KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }

        ModalState::SetLimit { input } => {
            match key.code {
                KeyCode::Char(c) => {
                    input.push(c);
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Enter => {
                    let val = input.trim().to_string();
                    app.modal = ModalState::None;
                    let bps = crate::parse_bandwidth_bps(&val);
                    match bps {
                        Ok(rate) => {
                            if let Some(sink) = ipc_sink {
                                let _ = sink.send(IpcRequest::SetBandwidthLimit { bytes_per_sec: rate }).await;
                                let _ = config_manager::update_global_settings(
                                    &app.config_path,
                                    None,
                                    Some(rate),
                                    None,
                                    None,
                                    None,
                                );
                                app.reload_local_config();
                                app.set_info(format!("Bandwidth limit set to {}/s", sync_common::state::format_bytes(rate)));
                            } else {
                                app.set_error("Cannot set limit: daemon not connected.");
                            }
                        }
                        Err(e) => {
                            app.set_error(format!("Invalid rate format: {}", e));
                        }
                    }
                }
                KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }

        ModalState::AddFolder(form) => {
            match key.code {
                KeyCode::Tab | KeyCode::Down => {
                    form.active_field = (form.active_field + 1) % 5;
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.active_field = (form.active_field + 4) % 5;
                }
                KeyCode::Char(' ') if form.active_field == 3 => {
                    // Toggle mode
                    form.mode = match form.mode {
                        SyncMode::ContinuousBackup => SyncMode::DropAndPurge,
                        SyncMode::DropAndPurge => SyncMode::ContinuousBackup,
                    };
                }
                KeyCode::Char(c) => {
                    match form.active_field {
                        0 => form.name.push(c),
                        1 => form.local_path.push(c),
                        2 => form.remote_target.push(c),
                        4 => form.exclude_patterns.push(c),
                        _ => {}
                    }
                }
                KeyCode::Backspace => {
                    match form.active_field {
                        0 => { form.name.pop(); }
                        1 => { form.local_path.pop(); }
                        2 => { form.remote_target.pop(); }
                        4 => { form.exclude_patterns.pop(); }
                        _ => {}
                    }
                }
                KeyCode::Enter => {
                    let name = form.name.trim().to_string();
                    let local_path = PathBuf::from(form.local_path.trim());
                    let remote_target = form.remote_target.trim().to_string();
                    let mode = form.mode.clone();
                    let excludes: Vec<String> = form
                        .exclude_patterns
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();

                    match config_manager::add_folder_to_config(
                        &app.config_path,
                        name,
                        local_path,
                        remote_target,
                        mode,
                        excludes,
                    ) {
                        Ok(new_f) => {
                            app.reload_local_config();
                            app.set_info(format!("Folder '{}' added and scan triggered!", new_f.name));
                            if let Some(sink) = ipc_sink {
                                let _ = sink.send(IpcRequest::TriggerScan { folder_id: Some(new_f.id) }).await;
                            }
                        }
                        Err(e) => {
                            app.set_error(format!("Failed to add folder: {}", e));
                        }
                    }
                    app.modal = ModalState::None;
                }
                KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }

        ModalState::EditConfig(form) => {
            match key.code {
                KeyCode::Tab | KeyCode::Down => {
                    form.active_field = (form.active_field + 1) % 5;
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.active_field = (form.active_field + 4) % 5;
                }
                KeyCode::Char(c) => {
                    if form.active_field < 4 {
                        if c.is_ascii_digit() {
                            match form.active_field {
                                0 => form.parallel_transfers.push(c),
                                1 => form.bandwidth_limit_kbps.push(c),
                                2 => form.debounce_quiet_ms.push(c),
                                3 => form.debounce_max_wait_ms.push(c),
                                _ => {}
                            }
                        }
                    } else if !c.is_control() {
                        form.default_remote_target.push(c);
                    }
                }
                KeyCode::Backspace => {
                    match form.active_field {
                        0 => { form.parallel_transfers.pop(); }
                        1 => { form.bandwidth_limit_kbps.pop(); }
                        2 => { form.debounce_quiet_ms.pop(); }
                        3 => { form.debounce_max_wait_ms.pop(); }
                        4 => { form.default_remote_target.pop(); }
                        _ => {}
                    }
                }
                KeyCode::Enter => {
                    let par = form.parallel_transfers.trim().parse::<usize>().ok();
                    let bw_kb = form.bandwidth_limit_kbps.trim().parse::<u64>().ok();
                    let quiet = form.debounce_quiet_ms.trim().parse::<u64>().ok();
                    let max_wait = form.debounce_max_wait_ms.trim().parse::<u64>().ok();
                    let default_remote = if form.default_remote_target.trim().is_empty() {
                        None
                    } else {
                        Some(form.default_remote_target.trim().to_string())
                    };

                    let bw_bps = bw_kb.map(|k| k * 1024);

                    if let Some(bps) = bw_bps {
                        if let Some(sink) = ipc_sink {
                            let _ = sink.send(IpcRequest::SetBandwidthLimit { bytes_per_sec: bps }).await;
                        }
                    }

                    match config_manager::update_global_settings(
                        &app.config_path,
                        par,
                        bw_bps,
                        quiet,
                        max_wait,
                        default_remote,
                    ) {
                        Ok(()) => {
                            app.reload_local_config();
                            app.set_info("Configuration updated and syncd reloaded!");
                        }
                        Err(e) => {
                            app.set_error(format!("Failed to save config: {}", e));
                        }
                    }
                    app.modal = ModalState::None;
                }
                KeyCode::Esc => {
                    app.modal = ModalState::None;
                }
                _ => {}
            }
            return;
        }

        ModalState::None => {}
    }

    // ── Normal Mode Hotkeys ───────────────────────────────────────────────────
    match key.code {
        // Tab switching (Tab, Shift+Tab, BackTab, Left, Right, 1-5)
        KeyCode::Right => {
            app.active_tab = app.active_tab.next();
        }
        KeyCode::Left => {
            app.active_tab = app.active_tab.prev();
        }
        KeyCode::BackTab => {
            app.active_tab = app.active_tab.prev();
        }
        KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
            app.active_tab = app.active_tab.prev();
        }
        KeyCode::Tab => {
            app.active_tab = app.active_tab.next();
        }
        KeyCode::Char('1') => app.active_tab = Tab::Dashboard,
        KeyCode::Char('2') => app.active_tab = Tab::Folders,
        KeyCode::Char('3') => app.active_tab = Tab::Transfers,
        KeyCode::Char('4') => app.active_tab = Tab::Configuration,
        KeyCode::Char('5') => app.active_tab = Tab::Logs,

        // Up / Down navigation & scrolling across all views
        KeyCode::Up | KeyCode::Char('k') => match app.active_tab {
            Tab::Dashboard => {
                app.dashboard_scroll = app.dashboard_scroll.saturating_sub(1);
            }
            Tab::Folders => {
                app.selected_folder_idx = app.selected_folder_idx.saturating_sub(1);
            }
            Tab::Transfers => {
                app.transfers_scroll = app.transfers_scroll.saturating_sub(1);
            }
            Tab::Logs => {
                app.logs_scroll = app.logs_scroll.saturating_add(1);
            }
            Tab::Configuration => {}
        },
        KeyCode::Down | KeyCode::Char('j') => match app.active_tab {
            Tab::Dashboard => {
                app.dashboard_scroll = app.dashboard_scroll.saturating_add(1);
            }
            Tab::Folders => {
                let max = app
                    .telemetry
                    .as_ref()
                    .map(|t| t.folders.len().saturating_sub(1))
                    .unwrap_or(0);
                app.selected_folder_idx = (app.selected_folder_idx + 1).min(max);
            }
            Tab::Transfers => {
                app.transfers_scroll = app.transfers_scroll.saturating_add(1);
            }
            Tab::Logs => {
                app.logs_scroll = app.logs_scroll.saturating_sub(1);
            }
            Tab::Configuration => {}
        },
        KeyCode::PageUp => match app.active_tab {
            Tab::Dashboard => {
                app.dashboard_scroll = app.dashboard_scroll.saturating_sub(5);
            }
            Tab::Folders => {
                app.selected_folder_idx = app.selected_folder_idx.saturating_sub(5);
            }
            Tab::Transfers => {
                app.transfers_scroll = app.transfers_scroll.saturating_sub(5);
            }
            Tab::Logs => {
                app.logs_scroll = app.logs_scroll.saturating_add(10);
            }
            Tab::Configuration => {}
        },
        KeyCode::PageDown => match app.active_tab {
            Tab::Dashboard => {
                app.dashboard_scroll = app.dashboard_scroll.saturating_add(5);
            }
            Tab::Folders => {
                let max = app
                    .telemetry
                    .as_ref()
                    .map(|t| t.folders.len().saturating_sub(1))
                    .unwrap_or(0);
                app.selected_folder_idx = (app.selected_folder_idx + 5).min(max);
            }
            Tab::Transfers => {
                app.transfers_scroll = app.transfers_scroll.saturating_add(5);
            }
            Tab::Logs => {
                app.logs_scroll = app.logs_scroll.saturating_sub(10);
            }
            Tab::Configuration => {}
        },
        KeyCode::Home => {
            if app.active_tab == Tab::Logs {
                app.logs_scroll = 500;
            } else if app.active_tab == Tab::Folders {
                app.selected_folder_idx = 0;
            } else if app.active_tab == Tab::Transfers {
                app.transfers_scroll = 0;
            }
        }
        KeyCode::End => {
            if app.active_tab == Tab::Logs {
                app.logs_scroll = 0;
            }
        }

        // Action: Add Folder ('a')
        KeyCode::Char('a') => {
            let default_remote = app
                .config
                .as_ref()
                .map(|c| c.default_remote_target.as_str())
                .unwrap_or("gdrive:Backups");
            app.modal = ModalState::AddFolder(AddFolderForm::new_with_default_remote(default_remote));
        }

        // Action: Remove Folder ('d')
        KeyCode::Char('d') => {
            if let Some(t) = &app.telemetry {
                if !t.folders.is_empty() {
                    let idx = app.selected_folder_idx.min(t.folders.len().saturating_sub(1));
                    let f = &t.folders[idx];
                    app.modal = ModalState::ConfirmDeleteFolder {
                        folder_id: f.folder_id,
                        name: f.name.clone(),
                    };
                }
            }
        }

        // Action: Pause / Resume ('p')
        KeyCode::Char('p') => {
            app.modal = ModalState::PauseDuration { selected_idx: 0 };
        }

        // Action: Set Bandwidth Limit ('l')
        KeyCode::Char('l') => {
            let current = app
                .telemetry
                .as_ref()
                .map(|t| {
                    if t.configured_bw_limit_bps == 0 {
                        "".into()
                    } else if t.configured_bw_limit_bps % (1024 * 1024) == 0 {
                        format!("{}MB/s", t.configured_bw_limit_bps / (1024 * 1024))
                    } else if t.configured_bw_limit_bps % 1024 == 0 {
                        format!("{}KB/s", t.configured_bw_limit_bps / 1024)
                    } else {
                        format!("{}/s", sync_common::state::format_bytes(t.configured_bw_limit_bps))
                    }
                })
                .unwrap_or_default();
            app.modal = ModalState::SetLimit { input: current };
        }

        // Action: Flush & Rescan Active Transfers ('f' or 'F')
        KeyCode::Char('f') | KeyCode::Char('F') => {
            app.modal = ModalState::ConfirmFlush;
        }

        // Action: Trigger Scan ('s')
        KeyCode::Char('s') => {
            let folder_id = if app.active_tab == Tab::Folders {
                app.telemetry.as_ref().and_then(|t| {
                    if !t.folders.is_empty() {
                        let idx = app.selected_folder_idx.min(t.folders.len().saturating_sub(1));
                        Some(t.folders[idx].folder_id)
                    } else {
                        None
                    }
                })
            } else {
                None
            };

            if let Some(sink) = ipc_sink {
                let _ = sink.send(IpcRequest::TriggerScan { folder_id }).await;
                app.set_info("Reconciliation scan triggered!");
            } else {
                app.set_error("Cannot scan: daemon not connected.");
            }
        }

        // Action: Edit Config ('c' or 'e')
        KeyCode::Char('c') | KeyCode::Char('e') => {
            if let Some(cfg) = &app.config {
                let form = EditConfigForm {
                    parallel_transfers: cfg.max_concurrent_transfers.to_string(),
                    bandwidth_limit_kbps: (cfg.default_bandwidth_limit_bps / 1024).to_string(),
                    debounce_quiet_ms: cfg.debounce_quiet_ms.to_string(),
                    debounce_max_wait_ms: cfg.debounce_max_wait_ms.to_string(),
                    default_remote_target: cfg.default_remote_target.clone(),
                    active_field: 0,
                };
                app.modal = ModalState::EditConfig(form);
            } else {
                app.set_error("Configuration not loaded.");
            }
        }

        // Action: Increase Parallel Transfers ('+' or '=')
        KeyCode::Char('+') | KeyCode::Char('=') => {
            if let Some(cfg) = &app.config {
                let next_val = cfg.max_concurrent_transfers + 1;
                let _ = config_manager::update_global_settings(
                    &app.config_path,
                    Some(next_val),
                    None,
                    None,
                    None,
                    None,
                );
                app.reload_local_config();
                app.set_info(format!("Parallel transfers increased to {}", next_val));
            }
        }

        // Action: Decrease Parallel Transfers ('-')
        KeyCode::Char('-') => {
            if let Some(cfg) = &app.config {
                let next_val = (cfg.max_concurrent_transfers.saturating_sub(1)).max(1);
                let _ = config_manager::update_global_settings(
                    &app.config_path,
                    Some(next_val),
                    None,
                    None,
                    None,
                    None,
                );
                app.reload_local_config();
                app.set_info(format!("Parallel transfers decreased to {}", next_val));
            }
        }

        // Action: Reload Daemon ('r')
        KeyCode::Char('r') => {
            let _ = config_manager::reload_syncd_daemon();
            app.reload_local_config();
            app.set_info("syncd daemon reloaded!");
        }

        // Action: Help ('?')
        KeyCode::Char('?') => {
            app.modal = ModalState::Help;
        }

        // Action: Quit ('q' or Esc)
        KeyCode::Char('q') | KeyCode::Esc => {
            app.should_quit = true;
        }

        _ => {}
    }
}
