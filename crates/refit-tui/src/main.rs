// SPDX-License-Identifier: GPL-3.0-or-later
// `refit-tui` — Adaptive Terminal UI (Ratatui + Crossterm)

mod app;
mod events;
mod showcase;
mod ui;

use app::App;
use crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use refit_core::checkpoint::{default_checkpoints_dir, list_checkpoints};
use refit_core::mock::mock_snapshot;
use refit_core::model::{PreflightReport, UpdateSnapshot};
use refit_core::storage::RefitStore;
use std::io;

fn empty_snapshot() -> UpdateSnapshot {
    UpdateSnapshot {
        generated_at_epoch: 0,
        scan_duration_ms: 0,
        detected_providers: Vec::new(),
        items: Vec::new(),
        errors: Vec::new(),
        reboot_required: false,
        preflight: PreflightReport {
            ok: true,
            root_free_bytes: 0,
            root_total_bytes: 0,
            boot_free_bytes: None,
            boot_total_bytes: None,
            low_battery_warning: false,
            active_locks: Vec::new(),
            snapshot_tool: None,
            reboot_required: false,
            pending_config_files: Vec::new(),
            warnings: Vec::new(),
        },
        provider_catalog: Vec::new(),
        active_themes: Vec::new(),
        hardware_audit: Default::default(),
        harmony_report: Default::default(),
        discovered_apps: Vec::new(),
        upstream_advisories: Vec::new(),
        cleanup_report: Default::default(),
    }
}

fn install_panic_restore_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let mut out = io::stdout();
        let _ = execute!(out, LeaveAlternateScreen, DisableMouseCapture);
        prev(info);
    }));
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(w) = args.windows(2).find(|w| w[0] == "--export-svg") {
        return showcase::export_svg_showcase(&w[1]);
    }
    if args.iter().any(|a| a == "--smoke-test") {
        return showcase::run_smoke_test();
    }

    let is_mock = args.iter().any(|a| a == "--mock-preview");
    let cached_snap = if is_mock {
        Some(mock_snapshot())
    } else {
        RefitStore::open(&RefitStore::default_db_path())
            .ok()
            .and_then(|s| s.load_snapshot().ok().flatten())
    };
    let needs_bg_scan = !is_mock && cached_snap.is_none();
    let snap = cached_snap.unwrap_or_else(empty_snapshot);
    let cps = list_checkpoints(&default_checkpoints_dir(), 30);

    install_panic_restore_hook();
    let mut app = App::new(snap, cps);
    if needs_bg_scan {
        events::spawn_background_refresh(&mut app);
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = events::run_interactive(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;
    res
}
