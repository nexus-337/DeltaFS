//! Modern Ratatui UI rendering for syncctl.

use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Cell, Clear, Gauge, Paragraph, Row, Table, Tabs, Wrap,
    },
    Frame,
};
use sync_common::state::{format_bytes, FolderState};

use super::app::{App, ModalState, Tab};

pub fn render(f: &mut Frame, app: &mut App) {
    let size = f.area();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header & Top Stats
            Constraint::Length(3), // Navigation Tabs
            Constraint::Min(10),   // Active Tab Body
            Constraint::Length(3), // Footer & Status Toast
        ])
        .split(size);

    render_header(f, app, chunks[0]);
    render_tabs(f, app, chunks[1]);

    match app.active_tab {
        Tab::Dashboard => render_dashboard(f, app, chunks[2]),
        Tab::Folders => render_folders(f, app, chunks[2]),
        Tab::Transfers => render_transfers(f, app, chunks[2]),
        Tab::Configuration => render_config(f, app, chunks[2]),
        Tab::Logs => render_logs(f, app, chunks[2]),
    }

    render_footer(f, app, chunks[3]);

    // Render active modal on top if present
    match &app.modal {
        ModalState::None => {}
        ModalState::AddFolder(form) => render_add_folder_modal(f, form),
        ModalState::EditConfig(form) => render_edit_config_modal(f, form),
        ModalState::SetLimit { input } => render_set_limit_modal(f, input),
        ModalState::PauseDuration { selected_idx } => {
            render_pause_duration_modal(f, *selected_idx)
        }
        ModalState::ConfirmDeleteFolder { name, .. } => render_confirm_delete_modal(f, name),
        ModalState::ConfirmFlush => render_confirm_flush_modal(f),
        ModalState::Help => render_help_modal(f),
    }
}

// ── Header ───────────────────────────────────────────────────────────────────

fn render_header(f: &mut Frame, app: &App, area: Rect) {
    let conn_status = if app.is_connected {
        Span::styled(" ● Connected ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
    } else {
        Span::styled(" ○ Reconnecting... ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
    };

    let global_bps = app
        .telemetry
        .as_ref()
        .map(|t| t.global_upload_bps)
        .unwrap_or(0);

    let active_count = app
        .telemetry
        .as_ref()
        .map(|t| t.active_transfers.len())
        .unwrap_or(0);

    let bw_cap = app
        .telemetry
        .as_ref()
        .map(|t| {
            if t.configured_bw_limit_bps == 0 {
                "Unlimited".into()
            } else {
                format!("{}/s", format_bytes(t.configured_bw_limit_bps))
            }
        })
        .unwrap_or_else(|| "--".into());

    let header_line = Line::from(vec![
        Span::styled(
            " ▲ syncd & syncctl ",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ),
        Span::raw("│ "),
        conn_status,
        Span::raw("│ Overall Upload: "),
        Span::styled(
            format!("{}/s", format_bytes(global_bps)),
            Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" │ Cap: "),
        Span::styled(bw_cap, Style::default().fg(Color::Yellow)),
        Span::raw(" │ Active In-Flight: "),
        Span::styled(
            active_count.to_string(),
            Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
        ),
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray));

    f.render_widget(Paragraph::new(header_line).block(block), area);
}

// ── Navigation Tabs ──────────────────────────────────────────────────────────

fn render_tabs(f: &mut Frame, app: &App, area: Rect) {
    let titles: Vec<Line> = Tab::ALL
        .iter()
        .map(|t| {
            if *t == app.active_tab {
                Line::from(Span::styled(
                    t.title(),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Line::from(Span::styled(t.title(), Style::default().fg(Color::Gray)))
            }
        })
        .collect();

    let tabs = Tabs::new(titles)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(" Views (1-5, Tab, Shift+Tab, ← / →) "),
        )
        .select(app.active_tab as usize)
        .highlight_style(Style::default().fg(Color::Cyan));

    f.render_widget(tabs, area);
}

// ── Tab 1: Dashboard ─────────────────────────────────────────────────────────

fn render_dashboard(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7), // Active in-flight transfer gauges
            Constraint::Min(8),    // Folders table overview
        ])
        .split(area);

    render_active_transfers_box(f, app, chunks[0]);
    render_folders_table(f, app, chunks[1], true);
}

fn render_active_transfers_box(f: &mut Frame, app: &App, area: Rect) {
    let transfers = app
        .telemetry
        .as_ref()
        .map(|t| &t.active_transfers)
        .cloned()
        .unwrap_or_default();

    let queued_count = app
        .telemetry
        .as_ref()
        .map(|t| t.queued_transfers.len())
        .unwrap_or(0);

    let inner_height = area.height.saturating_sub(2) as usize;
    let max_display = (inner_height / 2).max(1);
    let total = transfers.len();
    let max_scroll = total.saturating_sub(max_display);
    let scroll = app.dashboard_scroll.min(max_scroll);

    let title = if total > max_display {
        format!(
            " Active In-Flight Transfers ({}-{} of {} running, {} queued) — Up/Down to scroll ",
            scroll + 1,
            (scroll + max_display).min(total),
            total,
            queued_count
        )
    } else if queued_count > 0 {
        format!(
            " Active In-Flight Transfers ({} in-flight, {} queued) ",
            total, queued_count
        )
    } else {
        " Active In-Flight Transfers (Real-Time Progress) ".into()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title);

    if transfers.is_empty() {
        let empty_msg = if queued_count > 0 {
            format!(" No transfers currently in flight. {} tasks queued waiting for worker slot.", queued_count)
        } else {
            " No cloud transfers currently in flight. Watched folders are quiet.".into()
        };
        let msg = Paragraph::new(empty_msg)
            .style(Style::default().fg(Color::DarkGray))
            .alignment(Alignment::Center)
            .block(block);
        f.render_widget(msg, area);
        return;
    }

    let inner = block.inner(area);
    f.render_widget(block, area);

    let visible_transfers: Vec<&sync_common::state::TransferProgress> =
        transfers.iter().skip(scroll).take(max_display).collect();

    let constraints: Vec<Constraint> = (0..visible_transfers.len())
        .map(|_| Constraint::Length(2))
        .collect();

    let transfer_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(inner);

    for (i, t) in visible_transfers.iter().enumerate() {
        let pct = (t.fraction() * 100.0) as u16;
        let speed = format!("{}/s", format_bytes(t.upload_bps_ewma as u64));
        let eta = t
            .eta_secs
            .map(|s| format!("ETA: {:.0}s", s))
            .unwrap_or_else(|| "ETA: --".into());

        let label = format!(
            "[{}] {}% ({}/{} @ {} {}) — {}",
            t.op_type,
            pct,
            format_bytes(t.bytes_transferred),
            format_bytes(t.total_bytes),
            speed,
            eta,
            t.rel_path
        );

        let gauge = Gauge::default()
            .gauge_style(
                Style::default()
                    .fg(Color::Green)
                    .bg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            )
            .percent(pct)
            .label(label);

        f.render_widget(gauge, transfer_chunks[i]);
    }
}

fn render_folders_table(f: &mut Frame, app: &App, area: Rect, is_summary: bool) {
    let folders = app
        .telemetry
        .as_ref()
        .map(|t| &t.folders)
        .cloned()
        .unwrap_or_default();

    let visible_rows = area.height.saturating_sub(4) as usize;
    let total = folders.len();

    let (offset, title) = if is_summary {
        let max_scroll = total.saturating_sub(visible_rows);
        let off = app.dashboard_scroll.min(max_scroll);
        let t = if total > visible_rows {
            format!(
                " Watched Folders Status ({}-{} of {}) — Up/Down to scroll ",
                off + 1,
                (off + visible_rows).min(total),
                total
            )
        } else {
            " Watched Folders Status ".into()
        };
        (off, t)
    } else {
        let off = if app.selected_folder_idx >= visible_rows && visible_rows > 0 {
            app.selected_folder_idx + 1 - visible_rows
        } else {
            0
        };
        let t = if total > visible_rows {
            format!(
                " Watched Folders ({}-{} of {} selected) — Use Up/Down to scroll ",
                off + 1,
                (off + visible_rows).min(total),
                total
            )
        } else {
            " Watched Folders (Use Up/Down to Select) ".into()
        };
        (off, t)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title);

    if folders.is_empty() {
        let msg = Paragraph::new(" No folders configured in syncd. Press 'a' to add a watched folder.")
            .style(Style::default().fg(Color::DarkGray))
            .alignment(Alignment::Center)
            .block(block);
        f.render_widget(msg, area);
        return;
    }

    let header_cells = [
        "Name", "State", "Pending", "Baseline", "Uploaded", "Freed", "Lock", "Local Path", "Remote Target",
    ]
    .iter()
    .map(|h| Span::styled(*h, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let header = Row::new(header_cells).height(1).bottom_margin(1);

    let visible_slice = if total > visible_rows && visible_rows > 0 {
        &folders[offset..(offset + visible_rows).min(total)]
    } else {
        &folders[..]
    };

    let rows = visible_slice.iter().enumerate().map(|(local_idx, fldr)| {
        let absolute_idx = offset + local_idx;
        let is_selected = !is_summary && absolute_idx == app.selected_folder_idx;

        let state_style = match &fldr.state {
            FolderState::Watching => Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
            FolderState::Syncing => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            FolderState::Debouncing => Style::default().fg(Color::Blue),
            FolderState::Paused { .. } => Style::default().fg(Color::Yellow),
            FolderState::Error { .. } | FolderState::DriveDisconnected => {
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            }
            FolderState::Reconciling => Style::default().fg(Color::Magenta),
        };

        let lock_span = if fldr.safety_lock_armed {
            Span::styled("ARMED", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
        } else {
            Span::styled("OK", Style::default().fg(Color::DarkGray))
        };

        let row_style = if is_selected {
            Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };

        Row::new(vec![
            Span::styled(&fldr.name, Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(format!("{}", fldr.state), state_style),
            Span::raw(fldr.pending_tasks.to_string()),
            Span::raw(fldr.baseline_file_count.to_string()),
            Span::raw(format_bytes(fldr.session_bytes_uploaded)),
            Span::raw(format_bytes(fldr.session_bytes_freed)),
            lock_span,
            Span::raw(&fldr.local_path),
            Span::raw(&fldr.remote_target),
        ])
        .style(row_style)
        .height(1)
    });

    let table = Table::new(
        rows,
        [
            Constraint::Length(16),
            Constraint::Length(18),
            Constraint::Length(9),
            Constraint::Length(10),
            Constraint::Length(11),
            Constraint::Length(10),
            Constraint::Length(7),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
        ],
    )
    .header(header)
    .block(block);

    f.render_widget(table, area);
}

// ── Tab 2: Folders Management ────────────────────────────────────────────────

fn render_folders(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(60), // Table of folders
            Constraint::Percentage(40), // Folder Details Inspector
        ])
        .split(area);

    render_folders_table(f, app, chunks[0], false);
    render_folder_inspector(f, app, chunks[1]);
}

fn render_folder_inspector(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Selected Folder Inspector & Actions ");

    let folders = app
        .telemetry
        .as_ref()
        .map(|t| &t.folders)
        .cloned()
        .unwrap_or_default();

    if folders.is_empty() {
        f.render_widget(Paragraph::new("No folder selected.").block(block), area);
        return;
    }

    let selected = &folders[app.selected_folder_idx.min(folders.len().saturating_sub(1))];

    // Find corresponding config folder if present
    let folder_cfg = app
        .config
        .as_ref()
        .and_then(|c| c.folders.iter().find(|f| f.id == selected.folder_id));

    let mode_str = folder_cfg
        .map(|c| c.mode.to_string())
        .unwrap_or_else(|| "continuous_backup".into());

    let excludes_str = folder_cfg
        .map(|c| c.exclude_patterns.join(", "))
        .unwrap_or_else(|| "none".into());

    let lines = vec![
        Line::from(vec![
            Span::styled("Folder Name: ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(&selected.name, Style::default().add_modifier(Modifier::BOLD)),
            Span::raw("   │ ID: "),
            Span::styled(selected.folder_id.to_string(), Style::default().fg(Color::DarkGray)),
        ]),
        Line::from(vec![
            Span::styled("Sync Mode:   ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(mode_str, Style::default().fg(Color::Yellow)),
            Span::raw("   │ Status: "),
            Span::styled(format!("{}", selected.state), Style::default().fg(Color::Green)),
        ]),
        Line::from(vec![
            Span::styled("Local Path:  ", Style::default().fg(Color::Cyan)),
            Span::raw(&selected.local_path),
        ]),
        Line::from(vec![
            Span::styled("Remote Path: ", Style::default().fg(Color::Cyan)),
            Span::styled(&selected.remote_target, Style::default().fg(Color::Yellow)),
        ]),
        Line::from(vec![
            Span::styled("Excludes:    ", Style::default().fg(Color::Cyan)),
            Span::styled(excludes_str, Style::default().fg(Color::DarkGray)),
        ]),
        Line::from(vec![
            Span::styled("Metrics:     ", Style::default().fg(Color::Cyan)),
            Span::raw(format!(
                "Baseline Files: {}  │  Pending Tasks: {}  │  Uploaded: {}  │  Freed: {}",
                selected.baseline_file_count,
                selected.pending_tasks,
                format_bytes(selected.session_bytes_uploaded),
                format_bytes(selected.session_bytes_freed)
            )),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Quick Actions: ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled("[a] ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw("Add New Folder   "),
            Span::styled("[d] ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            Span::raw("Remove Folder   "),
            Span::styled("[p] ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::raw("Pause/Resume   "),
            Span::styled("[s] ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::raw("Trigger Scan"),
        ]),
    ];

    f.render_widget(Paragraph::new(lines).block(block), area);
}

// ── Tab 3: Transfers ─────────────────────────────────────────────────────────

fn make_progress_bar(fraction: f64, width: usize) -> (String, String) {
    let fraction = fraction.clamp(0.0, 1.0);
    let filled = (fraction * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    ("█".repeat(filled), "░".repeat(empty))
}

fn render_transfers(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(50),
            Constraint::Percentage(50),
        ])
        .split(area);

    render_active_transfers_table(f, app, chunks[0]);
    render_queued_transfers_table(f, app, chunks[1]);
}

fn render_active_transfers_table(f: &mut Frame, app: &App, area: Rect) {
    let transfers = app
        .telemetry
        .as_ref()
        .map(|t| &t.active_transfers)
        .cloned()
        .unwrap_or_default();

    let visible_rows = area.height.saturating_sub(4) as usize;
    let total = transfers.len();
    let max_scroll = total.saturating_sub(visible_rows);
    let scroll = app.transfers_scroll.min(max_scroll);

    let title = if total > visible_rows {
        format!(
            " In-Flight Transfers ({}-{} of {} active) — Up/Down to scroll ",
            scroll + 1,
            (scroll + visible_rows).min(total),
            total
        )
    } else {
        format!(" In-Flight Transfers ({} currently transferring) ", total)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title);

    if transfers.is_empty() {
        let msg = Paragraph::new(" No active cloud transfers currently in flight.")
            .style(Style::default().fg(Color::DarkGray))
            .alignment(Alignment::Center)
            .block(block);
        f.render_widget(msg, area);
        return;
    }

    let header_cells = [
        "Task ID", "Op", "Progress", "Transferred", "Total Size", "Speed", "ETA", "Retries", "File Path",
    ]
    .iter()
    .map(|h| Span::styled(*h, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let header = Row::new(header_cells).height(1).bottom_margin(1);

    let visible_slice = if total > visible_rows && visible_rows > 0 {
        &transfers[scroll..(scroll + visible_rows).min(total)]
    } else {
        &transfers[..]
    };

    let rows = visible_slice.iter().map(|t| {
        let pct = (t.fraction() * 100.0) as u16;
        let speed = format!("{}/s", format_bytes(t.upload_bps_ewma as u64));
        let eta = t
            .eta_secs
            .map(|s| format!("{:.0}s", s))
            .unwrap_or_else(|| "--".into());

        let (filled_bar, empty_bar) = make_progress_bar(t.fraction(), 10);
        let progress_cell = Line::from(vec![
            Span::styled("[", Style::default().fg(Color::DarkGray)),
            Span::styled(filled_bar, Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::styled(empty_bar, Style::default().fg(Color::DarkGray)),
            Span::styled(format!("] {:>3}%", pct), Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        ]);

        Row::new(vec![
            Cell::from(Span::raw(t.task_id.to_string())),
            Cell::from(Span::styled(format!("{}", t.op_type), Style::default().fg(Color::Yellow))),
            Cell::from(progress_cell),
            Cell::from(Span::raw(format_bytes(t.bytes_transferred))),
            Cell::from(Span::raw(format_bytes(t.total_bytes))),
            Cell::from(Span::styled(speed, Style::default().fg(Color::Cyan))),
            Cell::from(Span::raw(eta)),
            Cell::from(Span::raw(t.attempt_count.to_string())),
            Cell::from(Span::raw(&t.rel_path)),
        ])
    });

    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(19),
            Constraint::Length(14),
            Constraint::Length(12),
            Constraint::Length(12),
            Constraint::Length(8),
            Constraint::Length(9),
            Constraint::Percentage(35),
        ],
    )
    .header(header)
    .block(block);

    f.render_widget(table, area);
}

fn render_queued_transfers_table(f: &mut Frame, app: &App, area: Rect) {
    let queued = app
        .telemetry
        .as_ref()
        .map(|t| &t.queued_transfers)
        .cloned()
        .unwrap_or_default();

    let visible_rows = area.height.saturating_sub(4) as usize;
    let total = queued.len();
    let max_scroll = total.saturating_sub(visible_rows);
    let scroll = app.transfers_scroll.min(max_scroll);

    let title = if total > visible_rows {
        format!(
            " Queued for Upload ({}-{} of {} waiting for worker slot) — Up/Down to scroll ",
            scroll + 1,
            (scroll + visible_rows).min(total),
            total
        )
    } else {
        format!(" Queued for Upload ({} waiting for worker slot) ", total)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title);

    if queued.is_empty() {
        let msg = Paragraph::new(" No tasks queued. All pending files have been claimed or uploaded.")
            .style(Style::default().fg(Color::DarkGray))
            .alignment(Alignment::Center)
            .block(block);
        f.render_widget(msg, area);
        return;
    }

    let header_cells = [
        "Task ID", "Folder", "Op", "Status", "Retries", "File Path",
    ]
    .iter()
    .map(|h| Span::styled(*h, Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)));
    let header = Row::new(header_cells).height(1).bottom_margin(1);

    let visible_slice = if total > visible_rows && visible_rows > 0 {
        &queued[scroll..(scroll + visible_rows).min(total)]
    } else {
        &queued[..]
    };

    let rows = visible_slice.iter().map(|q| {
        let status_span = Span::styled("QUEUED", Style::default().fg(Color::Blue).add_modifier(Modifier::BOLD));
        Row::new(vec![
            Cell::from(Span::raw(q.task_id.to_string())),
            Cell::from(Span::styled(&q.folder_name, Style::default().fg(Color::Yellow))),
            Cell::from(Span::styled(format!("{}", q.op_type), Style::default().fg(Color::Magenta))),
            Cell::from(status_span),
            Cell::from(Span::raw(q.attempt_count.to_string())),
            Cell::from(Span::raw(&q.rel_path)),
        ])
    });

    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Length(16),
            Constraint::Length(8),
            Constraint::Length(10),
            Constraint::Length(9),
            Constraint::Percentage(50),
        ],
    )
    .header(header)
    .block(block);

    f.render_widget(table, area);
}

// ── Tab 4: Configuration ─────────────────────────────────────────────────────

fn render_config(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(" Global Configuration Editor (~/.config/syncd/config.toml) ");

    let cfg = match &app.config {
        Some(c) => c,
        None => {
            f.render_widget(
                Paragraph::new(" Configuration file could not be loaded.").block(block),
                area,
            );
            return;
        }
    };

    let bw_str = if cfg.default_bandwidth_limit_bps == 0 {
        "0 (Unlimited)".into()
    } else {
        format!("{}/s ({} Bps)", format_bytes(cfg.default_bandwidth_limit_bps), cfg.default_bandwidth_limit_bps)
    };

    let lines = vec![
        Line::from(vec![
            Span::styled("Config File:               ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(app.config_path.display().to_string()),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Parallel Uploads:          ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{} concurrent transfers", cfg.max_concurrent_transfers),
                Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ),
            Span::styled("   (Press '+' to increase, '-' to decrease)", Style::default().fg(Color::DarkGray)),
        ]),
        Line::from(vec![
            Span::styled("Upload Bandwidth Limit:    ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(bw_str, Style::default().fg(Color::Yellow)),
            Span::styled("   (Press 'l' to change)", Style::default().fg(Color::DarkGray)),
        ]),
        Line::from(vec![
            Span::styled("Debounce Quiet Window:     ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{} ms ({:.1}s)", cfg.debounce_quiet_ms, cfg.debounce_quiet_ms as f64 / 1000.0), Style::default().fg(Color::White)),
        ]),
        Line::from(vec![
            Span::styled("Debounce Max Wait Window:  ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{} ms ({:.0}s)", cfg.debounce_max_wait_ms, cfg.debounce_max_wait_ms as f64 / 1000.0), Style::default().fg(Color::White)),
        ]),
        Line::from(vec![
            Span::styled("Default Remote Folder:     ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(&cfg.default_remote_target, Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled("   (Pre-filled default for adding new folders)", Style::default().fg(Color::DarkGray)),
        ]),
        Line::from(vec![
            Span::styled("Log File Max Size:         ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(format_bytes(cfg.log_max_size_bytes)),
            Span::raw(format!("  │ Keep {} archives", cfg.log_max_archives)),
        ]),
        Line::from(vec![
            Span::styled("Socket Path:               ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(cfg.resolved_socket_path().display().to_string()),
        ]),
        Line::from(vec![
            Span::styled("State / DB Path:           ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw(cfg.resolved_state_dir().display().to_string()),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Managed Folders Count:     ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(cfg.folders.len().to_string(), Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Actions: ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled("[e] ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::raw("Edit Config Form   "),
            Span::styled("[+] ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
            Span::raw("+1 Parallel   "),
            Span::styled("[-] ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            Span::raw("-1 Parallel   "),
            Span::styled("[r] ", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
            Span::raw("Reload syncd Daemon"),
        ]),
    ];

    f.render_widget(Paragraph::new(lines).block(block), area);
}

// ── Tab 5: System Logs ───────────────────────────────────────────────────────

fn render_logs(f: &mut Frame, app: &App, area: Rect) {
    let total_lines = app.logs.len();
    let visible_height = area.height.saturating_sub(2) as usize;
    let max_scroll = total_lines.saturating_sub(visible_height);
    let scroll_y = if total_lines <= visible_height {
        0
    } else {
        max_scroll.saturating_sub(app.logs_scroll)
    };

    let title = if app.logs_scroll > 0 {
        format!(
            " Live Daemon Logs (Scrolled up {} lines — Press End to jump to latest) ",
            app.logs_scroll
        )
    } else {
        " Live Daemon Logs (~/.local/state/syncd/logs/syncd.log — Up/Down to scroll history) ".into()
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title);

    if app.logs.is_empty() {
        let msg = Paragraph::new(" No log entries recorded yet.").block(block);
        f.render_widget(msg, area);
        return;
    }

    let lines: Vec<Line> = app
        .logs
        .iter()
        .map(|line| {
            if line.contains("ERROR") {
                Line::from(Span::styled(line, Style::default().fg(Color::Red)))
            } else if line.contains("WARN") {
                Line::from(Span::styled(line, Style::default().fg(Color::Yellow)))
            } else if line.contains("INFO") {
                Line::from(Span::styled(line, Style::default().fg(Color::White)))
            } else {
                Line::from(Span::styled(line, Style::default().fg(Color::DarkGray)))
            }
        })
        .collect();

    let p = Paragraph::new(lines)
        .block(block)
        .scroll((scroll_y as u16, 0))
        .wrap(Wrap { trim: false });

    f.render_widget(p, area);
}

// ── Footer ───────────────────────────────────────────────────────────────────

fn render_footer(f: &mut Frame, app: &App, area: Rect) {
    let hotkeys = Line::from(vec![
        Span::styled("Tab/←/→: ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw("Views │ "),
        Span::styled("Up/Down: ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw("Scroll │ "),
        Span::styled("p: ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
        Span::raw("Pause │ "),
        Span::styled("l: ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
        Span::raw("Limit │ "),
        Span::styled("f: ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
        Span::raw("Flush │ "),
        Span::styled("a: ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
        Span::raw("Add │ "),
        Span::styled("?: ", Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD)),
        Span::raw("Help │ "),
        Span::styled("q: ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
        Span::raw("Quit"),
    ]);

    let (toast_text, is_err) = if let Some((msg, ts, err)) = &app.status_message {
        if ts.elapsed().as_secs() < 6 {
            (msg.clone(), *err)
        } else {
            ("Ready".into(), false)
        }
    } else {
        ("Ready".into(), false)
    };

    let toast_style = if is_err {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Green)
    };

    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(65), Constraint::Percentage(35)])
        .split(area);

    let left_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray));
    f.render_widget(Paragraph::new(hotkeys).block(left_block), chunks[0]);

    let right_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray));
    f.render_widget(
        Paragraph::new(Line::from(vec![Span::raw("Status: "), Span::styled(toast_text, toast_style)]))
            .alignment(Alignment::Right)
            .block(right_block),
        chunks[1],
    );
}

// ── Modals ───────────────────────────────────────────────────────────────────

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}

fn format_modal_field(idx: usize, active_field: usize, label: &'static str, val: &str) -> Line<'static> {
    if active_field == idx {
        Line::from(vec![
            Span::styled("► ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled(label, Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled(val.to_string(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
            Span::styled("█", Style::default().fg(Color::Cyan).add_modifier(Modifier::RAPID_BLINK | Modifier::BOLD)),
        ])
    } else {
        let val_span = if val.is_empty() {
            Span::styled("(empty)", Style::default().fg(Color::DarkGray))
        } else {
            Span::raw(val.to_string())
        };
        Line::from(vec![
            Span::raw("  "),
            Span::styled(label, Style::default().fg(Color::White)),
            val_span,
        ])
    }
}

fn render_add_folder_modal(f: &mut Frame, form: &super::app::AddFolderForm) {
    let area = centered_rect(68, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Add New Monitored Folder ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    let mode_line = if form.active_field == 3 {
        Line::from(vec![
            Span::styled("► ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled("4. Sync Mode:          ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{} (Press Space to toggle)", form.mode),
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
            ),
        ])
    } else {
        Line::from(vec![
            Span::raw("  "),
            Span::styled("4. Sync Mode:          ", Style::default().fg(Color::White)),
            Span::styled(format!("{}", form.mode), Style::default().fg(Color::Green)),
        ])
    };

    let lines = vec![
        format_modal_field(0, form.active_field, "1. Folder Name:        ", &form.name),
        format_modal_field(1, form.active_field, "2. Local Directory:    ", &form.local_path),
        format_modal_field(2, form.active_field, "3. Rclone Target:      ", &form.remote_target),
        mode_line,
        format_modal_field(4, form.active_field, "5. Exclude Patterns:   ", &form.exclude_patterns),
        Line::from(""),
        Line::from(Span::styled(
            "Navigation: Up/Down to switch fields │ Enter: Save & Start │ Esc: Cancel",
            Style::default().fg(Color::DarkGray),
        )),
    ];

    f.render_widget(Paragraph::new(lines), inner);

    let cursor_pos = match form.active_field {
        0 => Some((inner.x + 25 + form.name.chars().count() as u16, inner.y)),
        1 => Some((inner.x + 25 + form.local_path.chars().count() as u16, inner.y + 1)),
        2 => Some((inner.x + 25 + form.remote_target.chars().count() as u16, inner.y + 2)),
        3 => Some((inner.x + 25, inner.y + 3)),
        4 => Some((inner.x + 25 + form.exclude_patterns.chars().count() as u16, inner.y + 4)),
        _ => None,
    };

    if let Some((x, y)) = cursor_pos {
        f.set_cursor_position(ratatui::layout::Position::new(x, y));
    }
}

fn render_edit_config_modal(f: &mut Frame, form: &super::app::EditConfigForm) {
    let area = centered_rect(70, 56, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" Edit Global Configuration ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    let format_cfg_field = |idx: usize, label: &'static str, val: &str, hint: Option<&'static str>| -> Line<'static> {
        if form.active_field == idx {
            let mut spans = vec![
                Span::styled("► ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
                Span::styled(label, Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
                Span::styled(val.to_string(), Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
                Span::styled("█", Style::default().fg(Color::Cyan).add_modifier(Modifier::RAPID_BLINK | Modifier::BOLD)),
            ];
            if let Some(h) = hint {
                spans.push(Span::styled(format!("  {}", h), Style::default().fg(Color::DarkGray)));
            }
            Line::from(spans)
        } else {
            let mut spans = vec![
                Span::raw("  "),
                Span::styled(label, Style::default().fg(Color::White)),
                Span::raw(val.to_string()),
            ];
            if let Some(h) = hint {
                spans.push(Span::styled(format!("  {}", h), Style::default().fg(Color::DarkGray)));
            }
            Line::from(spans)
        }
    };

    let lines = vec![
        format_cfg_field(0, "1. Parallel Transfers:     ", &form.parallel_transfers, None),
        format_cfg_field(1, "2. Bandwidth Limit (KB/s): ", &form.bandwidth_limit_kbps, Some("(0 = unlimited)")),
        format_cfg_field(2, "3. Debounce Quiet (ms):    ", &form.debounce_quiet_ms, None),
        format_cfg_field(3, "4. Debounce Max Wait (ms): ", &form.debounce_max_wait_ms, None),
        format_cfg_field(4, "5. Default Remote Folder:  ", &form.default_remote_target, Some("(e.g. 'gdrive:Backups')")),
        Line::from(""),
        Line::from(Span::styled(
            "Navigation: Up/Down to switch fields │ Enter: Save & Reload │ Esc: Cancel",
            Style::default().fg(Color::DarkGray),
        )),
    ];

    f.render_widget(Paragraph::new(lines), inner);

    let cursor_pos = match form.active_field {
        0 => Some((inner.x + 29 + form.parallel_transfers.chars().count() as u16, inner.y)),
        1 => Some((inner.x + 29 + form.bandwidth_limit_kbps.chars().count() as u16, inner.y + 1)),
        2 => Some((inner.x + 29 + form.debounce_quiet_ms.chars().count() as u16, inner.y + 2)),
        3 => Some((inner.x + 29 + form.debounce_max_wait_ms.chars().count() as u16, inner.y + 3)),
        4 => Some((inner.x + 29 + form.default_remote_target.chars().count() as u16, inner.y + 4)),
        _ => None,
    };

    if let Some((x, y)) = cursor_pos {
        f.set_cursor_position(ratatui::layout::Position::new(x, y));
    }
}

fn render_set_limit_modal(f: &mut Frame, input: &str) {
    let area = centered_rect(54, 35, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Yellow))
        .title(" Set Global Bandwidth Limit ");

    let inner = block.inner(area);
    f.render_widget(block, area);

    let lines = vec![
        Line::from("Enter limit (e.g. '10MB/s', '500KB/s', or '0' for unlimited):"),
        Line::from(""),
        Line::from(vec![
            Span::styled("Rate: ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(input, Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled("█", Style::default().fg(Color::Cyan).add_modifier(Modifier::RAPID_BLINK | Modifier::BOLD)),
        ]),
        Line::from(""),
        Line::from(Span::styled("Press Enter to apply immediately │ Esc to cancel", Style::default().fg(Color::DarkGray))),
    ];

    f.render_widget(Paragraph::new(lines), inner);

    let x = inner.x + 6 + input.chars().count() as u16;
    let y = inner.y + 2;
    f.set_cursor_position(ratatui::layout::Position::new(x, y));
}

fn render_pause_duration_modal(f: &mut Frame, selected_idx: usize) {
    let area = centered_rect(45, 40, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Yellow))
        .title(" Pause / Resume Options ");

    let options = [
        "1. Resume All Transfers Now",
        "2. Pause for 30 Seconds",
        "3. Pause for 5 Minutes",
        "4. Pause for 15 Minutes",
        "5. Pause for 1 Hour",
        "6. Pause Indefinitely",
    ];

    let lines: Vec<Line> = options
        .iter()
        .enumerate()
        .map(|(i, opt)| {
            if i == selected_idx {
                Line::from(Span::styled(
                    format!(" > {}", opt),
                    Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                ))
            } else {
                Line::from(Span::styled(format!("   {}", opt), Style::default().fg(Color::White)))
            }
        })
        .collect();

    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_confirm_delete_modal(f: &mut Frame, name: &str) {
    let area = centered_rect(50, 25, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Red))
        .title(" Confirm Folder Removal ");

    let lines = vec![
        Line::from(format!("Are you sure you want to stop syncing folder '{}'?", name)),
        Line::from("This will remove it from config.toml (local & cloud files are untouched)."),
        Line::from(""),
        Line::from(vec![
            Span::styled("[y] Confirm Removal   ", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
            Span::styled("[n / Esc] Cancel", Style::default().fg(Color::White)),
        ]),
    ];

    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_confirm_flush_modal(f: &mut Frame) {
    let area = centered_rect(58, 25, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Yellow))
        .title(" Confirm Transfer Flush & Rescan ");

    let lines = vec![
        Line::from("Are you sure you want to flush all active and queued transfers?"),
        Line::from(""),
        Line::from("This will abort in-flight uploads, reset the queue, and cleanly"),
        Line::from("rescan all folders from disk to restart sync fresh."),
        Line::from(""),
        Line::from(vec![
            Span::styled("[y] Flush & Rescan   ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
            Span::styled("[n / Esc] Cancel", Style::default().fg(Color::White)),
        ]),
    ];

    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_help_modal(f: &mut Frame) {
    let area = centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(Color::Magenta))
        .title(" Help & Keyboard Shortcuts ");

    let lines = vec![
        Line::from(Span::styled("Navigation:", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))),
        Line::from("  Tab / Shift+Tab   Cycle between views"),
        Line::from("  1 - 5             Jump directly to Dashboard, Folders, Transfers, Config, Logs"),
        Line::from("  Up / Down         Navigate tables and lists"),
        Line::from(""),
        Line::from(Span::styled("Actions:", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))),
        Line::from("  a                 Add a new monitored folder"),
        Line::from("  d                 Remove selected folder from config"),
        Line::from("  p                 Pause / Resume synchronization"),
        Line::from("  l                 Set live upload bandwidth limit"),
        Line::from("  f / F             Flush in-flight & queued transfers and rescan folders"),
        Line::from("  s                 Trigger immediate reconciliation scan"),
        Line::from("  c / e             Edit global configuration parameters"),
        Line::from("  + / -             Increase / decrease parallel uploads"),
        Line::from("  r                 Reload daemon configuration"),
        Line::from(""),
        Line::from(Span::styled("General:", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))),
        Line::from("  ?                 Toggle this help dialog"),
        Line::from("  q / Esc           Quit / Close dialog"),
        Line::from(""),
        Line::from(Span::styled("Press Esc or ? to close this help window.", Style::default().fg(Color::DarkGray))),
    ];

    f.render_widget(Paragraph::new(lines).block(block), area);
}
