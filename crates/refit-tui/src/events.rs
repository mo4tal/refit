// SPDX-License-Identifier: GPL-3.0-or-later

use crate::app::{App, BgEvent, CleanupModal, CleanupPromptMode};
use crate::ui::draw_ui;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::backend::Backend;
use ratatui::Terminal;
use refit_core::checkpoint::{default_checkpoints_dir, list_checkpoints};
use refit_core::cleanup::execute_cleanup_streaming;
use refit_core::executor::execute_rollback_streaming;
use refit_core::orchestrator::{run_verified_update, OrchestratedResult};
use refit_core::providers::scan_all;
use refit_core::settings::{CleanupPolicy, RefitSettings};
use refit_core::storage::{notify_daemon_snapshot_updated, RefitStore};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::mpsc;
use std::time::Duration;

pub fn spawn_background_refresh(app: &mut App) {
    if app.applying {
        return;
    }
    app.applying = true;
    app.active_stage = "Tüm sağlayıcılar, donanım ve sistem uyumu taranıyor…".into();
    app.status_msg = "Taranıyor…".into();
    let (tx, rx) = mpsc::channel::<BgEvent>();
    app.bg_rx = Some(rx);
    std::thread::spawn(move || {
        let snap = scan_all(&HashMap::new());
        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
            let _ = store.save_snapshot(&snap);
            notify_daemon_snapshot_updated();
        }
        let cps = list_checkpoints(&default_checkpoints_dir(), 30);
        let _ = tx.send(BgEvent::Refreshed {
            fresh_snapshot: snap,
            fresh_checkpoints: cps,
        });
    });
}

pub fn spawn_tui_update(
    app: &mut App,
    selected_ids: Option<HashSet<String>>,
    cleanup_cats: Vec<String>,
    cleanup_orphans: Vec<String>,
    cleanup_settings: Option<RefitSettings>,
) {
    app.applying = true;
    app.show_raw_log = true;
    app.raw_log_buf.clear();
    let prev_snap = app.snapshot.clone();
    let (tx, rx) = mpsc::channel::<BgEvent>();
    app.bg_rx = Some(rx);
    std::thread::spawn(move || {
        let tx_c = tx.clone();
        if !cleanup_cats.is_empty()
            && let Some(ref cfg) = cleanup_settings {
                match execute_cleanup_streaming(cfg, &cleanup_cats, &cleanup_orphans, |_p, ch| {
                    let _ = tx_c.send(BgEvent::Chunk(ch.to_string()));
                }) {
                    Ok(res) if !res.failed_categories.is_empty() => {
                        if selected_ids.is_none() {
                            let fresh_snapshot = scan_all(&HashMap::new());
                            let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                            let _ = tx.send(BgEvent::Finished {
                                status: if res.succeeded_categories.is_empty() { "failed" } else { "partial" }.into(),
                                updated_count: res.succeeded_categories.len(),
                                failed_count: res.failed_categories.len(),
                                self_healed: 0,
                                diag_summary: Some(format!("Temizlik başarısız: {}", res.failed_categories.join(", "))),
                                fresh_snapshot,
                                fresh_checkpoints,
                            });
                            return;
                        }
                        let _ = tx_c.send(BgEvent::Chunk(format!(
                            "\n[temizlik] Bazı kategoriler başarısız oldu: {}\n",
                            res.failed_categories.join(", ")
                        )));
                    }
                    Err(e) => {
                        if selected_ids.is_none() {
                            let _ = tx.send(BgEvent::Error(e.to_string()));
                            return;
                        }
                        let _ = tx_c.send(BgEvent::Chunk(format!("\n[temizlik] Ön temizlik hatası: {e}\n")));
                    }
                    _ => {}
                }
            }

        if let Some(ids) = selected_ids {
            match run_verified_update(
                "tui",
                Some(&ids),
                Some(&prev_snap),
                true,
                None,
                |_p, ch| {
                    let _ = tx_c.send(BgEvent::Chunk(ch.to_string()));
                },
                |_| {},
            ) {
                Ok(OrchestratedResult::AlreadyUpToDate(snap)) => {
                    let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                    let _ = tx.send(BgEvent::Finished {
                        status: "already_up_to_date".into(),
                        updated_count: 0,
                        failed_count: 0,
                        self_healed: 0,
                        diag_summary: None,
                        fresh_snapshot: snap,
                        fresh_checkpoints,
                    });
                }
                Ok(OrchestratedResult::Completed { manifest, post_snapshot }) => {
                    let diag_summary = manifest
                        .boot_health_warning
                        .clone()
                        .or_else(|| manifest.diagnostics.first().map(|d| format!("{}: {}", d.title, d.explanation)));
                    let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                    let _ = tx.send(BgEvent::Finished {
                        status: manifest.status,
                        updated_count: manifest.updated_count,
                        failed_count: manifest.failed_count,
                        self_healed: manifest.self_healed_count,
                        diag_summary,
                        fresh_snapshot: post_snapshot,
                        fresh_checkpoints,
                    });
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(e));
                }
            }
        } else {
            let fresh_snapshot = scan_all(&HashMap::new());
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(&fresh_snapshot);
                notify_daemon_snapshot_updated();
            }
            let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
            let _ = tx.send(BgEvent::Finished {
                status: "success".into(),
                updated_count: cleanup_cats.len(),
                failed_count: 0,
                self_healed: 0,
                diag_summary: None,
                fresh_snapshot,
                fresh_checkpoints,
            });
        }
    });
}

pub fn run_interactive<B: Backend>(terminal: &mut Terminal<B>, app: &mut App) -> io::Result<()> {
    loop {
        app.poll_bg();
        terminal.draw(|f| draw_ui(f, app))?;
        if !event::poll(Duration::from_millis(60))? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if let Some(mut modal) = app.cleanup_modal.take() {
                    match key.code {
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !modal.report.categories.is_empty() {
                                modal.cursor = (modal.cursor + 1).min(modal.report.categories.len() - 1);
                            }
                            app.cleanup_modal = Some(modal);
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            modal.cursor = modal.cursor.saturating_sub(1);
                            app.cleanup_modal = Some(modal);
                        }
                        KeyCode::Char(' ') => {
                            if let Some(cat) = modal.report.categories.get(modal.cursor) {
                                if modal.selected_cats.contains(&cat.id) {
                                    modal.selected_cats.remove(&cat.id);
                                } else {
                                    modal.selected_cats.insert(cat.id.clone());
                                }
                            }
                            app.cleanup_modal = Some(modal);
                        }
                        KeyCode::Char('s') => {
                            if let CleanupPromptMode::PreUpdate(selected_ids) = modal.mode {
                                app.last_op_was_cleanup = false;
                                spawn_tui_update(app, Some(selected_ids), Vec::new(), Vec::new(), None);
                            } else {
                                app.cleanup_modal = Some(modal);
                            }
                        }
                        KeyCode::Enter => {
                            let orphans = modal.selected_orphans_for_run();
                            let cats: Vec<String> = modal.selected_cats.into_iter().collect();
                            let pending = match modal.mode {
                                CleanupPromptMode::PreUpdate(ids) => Some(ids),
                                _ => None,
                            };
                            if cats.is_empty() && pending.is_none() {
                                app.status_msg = "Seçili temizlik kategorisi yok.".into();
                                continue;
                            }
                            app.last_op_was_cleanup = pending.is_none();
                            let settings_c = app.settings.clone();
                            spawn_tui_update(app, pending, cats, orphans, Some(settings_c));
                        }
                        KeyCode::Esc | KeyCode::Char('q') => {}
                        _ => {
                            app.cleanup_modal = Some(modal);
                        }
                    }
                    continue;
                }

                if let Some(cp_id) = app.confirm_rollback_id.clone() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Char('e') | KeyCode::Char('E') => {
                            app.confirm_rollback_id = None;
                            if !app.applying {
                                app.applying = true;
                                app.show_raw_log = true;
                                app.raw_log_buf.clear();
                                let (tx, rx) = mpsc::channel::<BgEvent>();
                                app.bg_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let tx_c = tx.clone();
                                    match execute_rollback_streaming(&cp_id, |_p, chunk| {
                                        let _ = tx_c.send(BgEvent::Chunk(chunk.to_string()));
                                    }) {
                                        Ok(m) => {
                                            let fresh_snapshot = scan_all(&HashMap::new());
                                            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                                let _ = store.save_snapshot(&fresh_snapshot);
                                                notify_daemon_snapshot_updated();
                                            }
                                            let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                            let _ = tx.send(BgEvent::Finished {
                                                status: m.status,
                                                updated_count: m.updated_count,
                                                failed_count: m.failed_count,
                                                self_healed: 0,
                                                diag_summary: None,
                                                fresh_snapshot,
                                                fresh_checkpoints,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(BgEvent::Error(e.to_string()));
                                        }
                                    }
                                });
                            }
                        }
                        _ => app.confirm_rollback_id = None,
                    }
                    continue;
                }

                if app.searching {
                    match key.code {
                        KeyCode::Esc => {
                            app.searching = false;
                            app.query.clear();
                            app.clamp_selection();
                        }
                        KeyCode::Enter => app.searching = false,
                        KeyCode::Backspace => {
                            app.query.pop();
                            app.clamp_selection();
                        }
                        KeyCode::Char(c) => {
                            app.query.push(c);
                            app.clamp_selection();
                        }
                        _ => {}
                    }
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') if !app.applying => break,
                    KeyCode::Char('j') | KeyCode::Down => app.move_sel(1),
                    KeyCode::Char('k') | KeyCode::Up => app.move_sel(-1),
                    KeyCode::Char('g') => app.move_sel(-10000),
                    KeyCode::Char('G') => app.move_sel(10000),
                    KeyCode::Char(' ') => app.toggle_selected(),
                    KeyCode::Char('p') if !app.applying => app.toggle_pin_selected(),
                    KeyCode::Char('U') if !app.applying => {
                        if let Some(item) = app.selected_item().cloned() {
                            if !item.selectable {
                                app.status_msg = "Sistem deposu paketi toplu güncellenir (u tuşunu kullanın).".into();
                                continue;
                            }
                            let mut ids = HashSet::new();
                            ids.insert(item.id);
                            app.last_op_was_cleanup = false;
                            spawn_tui_update(app, Some(ids), Vec::new(), Vec::new(), None);
                        }
                    }
                    KeyCode::Char('u') if !app.applying => {
                        let selected_ids: HashSet<String> = app
                            .snapshot
                            .items
                            .iter()
                            .filter(|i| !i.held && !app.unchecked_ids.contains(&i.id))
                            .map(|i| i.id.clone())
                            .collect();
                        if selected_ids.is_empty() {
                            app.status_msg = "Güncellenecek seçili paket yok.".into();
                            continue;
                        }
                        let ask_pre = match app.settings.pre_update_cleanup_policy {
                            CleanupPolicy::AlwaysAsk => !app.snapshot.cleanup_report.categories.is_empty(),
                            CleanupPolicy::WhenThresholdOrLowSpace => {
                                app.snapshot.cleanup_report.recommends_pre_cleanup
                                    && !app.snapshot.cleanup_report.categories.is_empty()
                            }
                            CleanupPolicy::Never => false,
                        };
                        if ask_pre {
                            let selected_cats: HashSet<String> = app
                                .snapshot
                                .cleanup_report
                                .categories
                                .iter()
                                .filter(|c| c.default_selected)
                                .map(|c| c.id.clone())
                                .collect();
                            app.cleanup_modal = Some(CleanupModal {
                                mode: CleanupPromptMode::PreUpdate(selected_ids),
                                report: app.snapshot.cleanup_report.clone(),
                                cursor: 0,
                                selected_cats,
                            });
                            continue;
                        }
                        app.last_op_was_cleanup = false;
                        spawn_tui_update(app, Some(selected_ids), Vec::new(), Vec::new(), None);
                    }
                    KeyCode::Char('R') if !app.applying => {
                        if let Some(cp) = app.selected_checkpoint() {
                            app.confirm_rollback_id = Some(cp.checkpoint_id.clone());
                        }
                    }
                    KeyCode::Char('/') => {
                        app.searching = true;
                        app.query.clear();
                    }
                    KeyCode::Char('c') if !app.applying => {
                        let selected_cats: HashSet<String> = app
                            .snapshot
                            .cleanup_report
                            .categories
                            .iter()
                            .filter(|c| c.default_selected)
                            .map(|c| c.id.clone())
                            .collect();
                        app.cleanup_modal = Some(CleanupModal {
                            mode: CleanupPromptMode::Manual,
                            report: app.snapshot.cleanup_report.clone(),
                            cursor: 0,
                            selected_cats,
                        });
                    }
                    KeyCode::Char('l') => app.show_raw_log = !app.show_raw_log,
                    KeyCode::Char('?') => app.show_help = !app.show_help,
                    KeyCode::Enter => app.show_detail_overlay = !app.show_detail_overlay,
                    KeyCode::Esc => {
                        app.show_detail_overlay = false;
                        if !app.applying {
                            app.show_raw_log = false;
                        }
                        app.show_help = false;
                    }
                    KeyCode::Char(c @ '1'..='9') => {
                        app.cat_idx = (c as usize) - ('1' as usize);
                        app.show_raw_log = false;
                        app.clamp_selection();
                    }
                    KeyCode::Char('r') if !app.applying => spawn_background_refresh(app),
                    _ => {}
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollDown => app.move_sel(1),
                MouseEventKind::ScrollUp => app.move_sel(-1),
                MouseEventKind::Down(MouseButton::Left) => {
                    let la = app.last_list_area;
                    if m.column > la.x
                        && m.column < la.x + la.width.saturating_sub(1)
                        && m.row > la.y
                        && m.row < la.y + la.height.saturating_sub(1)
                    {
                        let clicked = app.list_state.offset() + (m.row - la.y - 1) as usize;
                        let len = app.current_list_len();
                        if clicked < len {
                            app.list_state.select(Some(clicked));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(())
}
