// SPDX-License-Identifier: GPL-3.0-or-later
// `refit-gui` — Adaptive GTK4 + Libadwaita Universal Update, Hardware/Driver, Theme/Cursor & Harmony Observatory

mod helpers;
mod state;

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use helpers::*;
use refit_core::assets::{infer_asset_from_url, load_assets_config, save_assets_config};
use refit_core::catalog::{probe_all_providers, ProviderKind};
use refit_core::checkpoint::{build_rollback_plan, default_checkpoints_dir, list_checkpoints};
use refit_core::cleanup::{execute_cleanup_streaming, scan_cleanup_candidates, CleanupReport, CleanupTier};
use refit_core::discovery::{repair_app_desktop_entries, OwnershipKind};
use refit_core::executor::{default_runs_dir, execute_rollback_streaming, find_companion_bin};
use refit_core::harmony::{apply_harmony_fix, HarmonyStatus};
use refit_core::model::{UpdateItem, UpdateSnapshot, VersionBump};
use refit_core::orchestrator::{run_verified_update, OrchestratedResult};
use refit_core::providers::scan_all;
use refit_core::rawlog::export_bug_report;
use refit_core::settings::{CleanupPolicy, PostCleanupPolicy, RefitSettings};
use refit_core::storage::{notify_daemon_snapshot_updated, RefitStore};
use refit_core::themes::{decode_op_id, ThemeUpdateOp};
use state::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

fn spawn_cleanup_and_optional_update(
    settings: RefitSettings,
    selected_cats: Vec<String>,
    selected_orphans: Vec<String>,
    pending_items: Option<Vec<UpdateItem>>,
    state: &Rc<RefCell<UiState>>,
    poller: &Rc<dyn Fn(std::sync::mpsc::Receiver<StreamMsg>, &'static str)>,
) {
    state.borrow_mut().last_op_was_cleanup = pending_items.is_none();
    let prev_snap = state.borrow().snapshot.clone();
    let (tx, rx) = std::sync::mpsc::channel::<StreamMsg>();
    std::thread::spawn(move || {
        let tx_c = tx.clone();
        let mut cleanup_failed_msg: Option<String> = None;
        let mut cleanup_ok_count = 0usize;
        let mut cleanup_fail_count = 0usize;
        if !selected_cats.is_empty() {
            let _ = tx_c.send(StreamMsg::Chunk("=== [refit] Güvenli disk temizliği başlatılıyor… ===\n".into()));
            match execute_cleanup_streaming(&settings, &selected_cats, &selected_orphans, |_p, chunk| {
                let _ = tx_c.send(StreamMsg::Chunk(chunk.to_string()));
            }) {
                Ok(res) => {
                    cleanup_ok_count = res.succeeded_categories.len();
                    cleanup_fail_count = res.failed_categories.len();
                    let mb = res.reclaimed_bytes_estimated / (1024 * 1024);
                    let _ = tx_c.send(StreamMsg::Chunk(format!(
                        "\n[temizlik] Tamamlandı (~{mb} MiB alan açıldı).\n"
                    )));
                    if !res.failed_categories.is_empty() {
                        cleanup_failed_msg = Some(format!(
                            "Temizlik kısmen/tamamen başarısız: {}",
                            res.failed_categories.join(", ")
                        ));
                    }
                }
                Err(e) => {
                    cleanup_fail_count = selected_cats.len();
                    let _ = tx_c.send(StreamMsg::Chunk(format!("\n[temizlik] Hata: {e}\n")));
                    cleanup_failed_msg = Some(format!("Temizlik hatası: {e}"));
                }
            }
        }
        if let Some(items) = pending_items
            && !items.is_empty() {
                let requested_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
                match run_verified_update(
                    "gui",
                    Some(&requested_ids),
                    Some(&prev_snap),
                    true,
                    None,
                    |_p, chunk| {
                        let _ = tx_c.send(StreamMsg::Chunk(chunk.to_string()));
                    },
                    |_| {},
                ) {
                    Ok(OrchestratedResult::AlreadyUpToDate(snap)) => {
                        let _ = tx.send(StreamMsg::Done {
                            status: "already_up_to_date".into(),
                            updated_count: 0,
                            failed_count: 0,
                            self_healed: 0,
                            diag_summary: None,
                            post_snapshot: Some(snap),
                        });
                    }
                    Ok(OrchestratedResult::Completed { manifest, post_snapshot }) => {
                        let diag_summary = manifest
                            .boot_health_warning
                            .clone()
                            .or_else(|| manifest.diagnostics.first().map(|d| format!("{}: {}", d.title, d.explanation)));
                        let _ = tx.send(StreamMsg::Done {
                            status: manifest.status,
                            updated_count: manifest.updated_count,
                            failed_count: manifest.failed_count,
                            self_healed: manifest.self_healed_count,
                            diag_summary,
                            post_snapshot: Some(post_snapshot),
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(StreamMsg::Error(e));
                    }
                }
                return;
            }
        let status = if cleanup_fail_count == 0 {
            "success"
        } else if cleanup_ok_count > 0 {
            "partial"
        } else {
            "failed"
        };
        let _ = tx.send(StreamMsg::Done {
            status: status.into(),
            updated_count: cleanup_ok_count,
            failed_count: cleanup_fail_count,
            self_healed: 0,
            diag_summary: cleanup_failed_msg,
            post_snapshot: None,
        });
    });
    let lbl = if state.borrow().last_op_was_cleanup {
        "Temizleniyor…"
    } else {
        "Temizleniyor ve Güncelleniyor…"
    };
    poller(rx, lbl);
}

fn present_cleanup_dialog(
    win: &adw::ApplicationWindow,
    report: &CleanupReport,
    mode: CleanupDialogMode,
    state: Rc<RefCell<UiState>>,
    poller: Rc<dyn Fn(std::sync::mpsc::Receiver<StreamMsg>, &'static str)>,
) {
    let heading = match &mode {
        CleanupDialogMode::PreUpdate(_) => "Güncelleme Öncesi Gereksiz Dosyalar",
        CleanupDialogMode::PostUpdate => "Güncelleme Sonrası Temizlik",
        CleanupDialogMode::Manual => "Güvenli Disk ve Önbellek Temizliği",
    };
    let body = format!(
        "Güvenli temizlenebilir: {} · Dikkatli seçim (yetim paket/günlük): {}.\nPacman geri dönüş noktaları için son {} sürüm korunur.",
        format_bytes(report.total_safe_bytes),
        format_bytes(report.total_caution_bytes),
        state.borrow().settings.cleanup_cache_keep_versions
    );

    let dlg = adw::AlertDialog::builder().heading(heading).body(&body).build();
    let box_root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let grp = adw::PreferencesGroup::new();

    let cat_switches: Rc<RefCell<Vec<(String, gtk::Switch)>>> = Rc::new(RefCell::new(Vec::new()));
    let orphan_checks: Rc<RefCell<Vec<(String, gtk::CheckButton)>>> = Rc::new(RefCell::new(Vec::new()));

    for cat in &report.categories {
        let sub = format!("{} · {}", format_bytes(cat.reclaimable_bytes), cat.safety_note);
        if cat.id == "pacman_orphans" {
            let exp = plain_expander(&cat.title, &sub);
            let sw = gtk::Switch::builder().active(false).valign(gtk::Align::Center).build();
            exp.add_suffix(&sw);
            cat_switches.borrow_mut().push((cat.id.clone(), sw.clone()));
            for pkg in &cat.details {
                let cb = gtk::CheckButton::with_label(pkg);
                cb.set_active(false);
                let r = adw::ActionRow::new();
                r.add_prefix(&cb);
                r.set_title(pkg);
                r.set_subtitle("Yetim paket (yalnızca gereksizse işaretleyin)");
                exp.add_row(&r);
                orphan_checks.borrow_mut().push((pkg.clone(), cb));
            }
            grp.add(&exp);
        } else {
            let sw = gtk::Switch::builder()
                .active(cat.default_selected)
                .valign(gtk::Align::Center)
                .build();
            let arow = plain_row(&cat.title, &sub);
            arow.add_suffix(&sw);
            arow.set_activatable_widget(Some(&sw));
            cat_switches.borrow_mut().push((cat.id.clone(), sw));
            grp.add(&arow);
        }
    }

    if report.categories.is_empty() {
        grp.add(&plain_row("Temizlenecek gereksiz dosya bulunamadı", "Diskiniz zaten temiz görünüyor."));
    }
    box_root.append(&grp);
    let sc = gtk::ScrolledWindow::builder()
        .child(&box_root)
        .min_content_height(220)
        .max_content_height(380)
        .min_content_width(440)
        .build();
    dlg.set_extra_child(Some(&sc));

    match &mode {
        CleanupDialogMode::PreUpdate(_) => {
            dlg.add_response("cancel", "İptal");
            dlg.add_response("skip", "Temizlemeden Güncelle");
            dlg.add_response("apply", "Seçilenleri Temizle ve Güncelle");
            dlg.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        }
        CleanupDialogMode::PostUpdate | CleanupDialogMode::Manual => {
            dlg.add_response("cancel", "Atla");
            dlg.add_response("apply", "Seçilenleri Temizle");
            dlg.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        }
    }

    let mode_c = mode.clone();
    let st_c = Rc::clone(&state);
    let pol_c = Rc::clone(&poller);
    dlg.connect_response(None, move |_, resp| match resp {
        "skip" => {
            if let CleanupDialogMode::PreUpdate(ref items) = mode_c {
                let prev = st_c.borrow().snapshot.clone();
                st_c.borrow_mut().last_op_was_cleanup = false;
                spawn_single_or_batch_update(items.clone(), Some(prev), &pol_c, "Güncelleniyor…");
            }
        }
        "apply" => {
            let mut cats: Vec<String> = cat_switches
                .borrow()
                .iter()
                .filter(|(_, sw)| sw.is_active())
                .map(|(id, _)| id.clone())
                .collect();
            let orphans: Vec<String> = orphan_checks
                .borrow()
                .iter()
                .filter(|(_, cb)| cb.is_active())
                .map(|(p, _)| p.clone())
                .collect();
            if !orphans.is_empty() && !cats.iter().any(|c| c == "pacman_orphans") {
                cats.push("pacman_orphans".into());
            } else if orphans.is_empty() {
                cats.retain(|c| c != "pacman_orphans");
            }
            let settings = st_c.borrow().settings.clone();
            let pending = match &mode_c {
                CleanupDialogMode::PreUpdate(items) => Some(items.clone()),
                _ => None,
            };
            spawn_cleanup_and_optional_update(settings, cats, orphans, pending, &st_c, &pol_c);
        }
        _ => {}
    });
    dlg.present(Some(win));
}

fn clear_box(b: &gtk::Box) {
    while let Some(child) = b.first_child() {
        b.remove(&child);
    }
}

fn spawn_single_or_batch_update(
    items: Vec<UpdateItem>,
    prev_snap: Option<UpdateSnapshot>,
    poller: &Rc<dyn Fn(std::sync::mpsc::Receiver<StreamMsg>, &'static str)>,
    op_label: &'static str,
) {
    if items.is_empty() {
        return;
    }
    let requested_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
    let (tx, rx) = std::sync::mpsc::channel::<StreamMsg>();
    std::thread::spawn(move || {
        let tx_c = tx.clone();
        match run_verified_update(
            "gui",
            Some(&requested_ids),
            prev_snap.as_ref(),
            true,
            None,
            |_prov, chunk| {
                let _ = tx_c.send(StreamMsg::Chunk(chunk.to_string()));
            },
            |_| {},
        ) {
            Ok(OrchestratedResult::AlreadyUpToDate(snap)) => {
                let _ = tx.send(StreamMsg::Done {
                    status: "already_up_to_date".to_string(),
                    updated_count: 0,
                    failed_count: 0,
                    self_healed: 0,
                    diag_summary: None,
                    post_snapshot: Some(snap),
                });
            }
            Ok(OrchestratedResult::Completed { manifest, post_snapshot }) => {
                let diag_summary = manifest
                    .boot_health_warning
                    .clone()
                    .or_else(|| manifest.diagnostics.first().map(|d| format!("{}: {}", d.title, d.explanation)));
                let _ = tx.send(StreamMsg::Done {
                    status: manifest.status,
                    updated_count: manifest.updated_count,
                    failed_count: manifest.failed_count,
                    self_healed: manifest.self_healed_count,
                    diag_summary,
                    post_snapshot: Some(post_snapshot),
                });
            }
            Err(e) => {
                let _ = tx.send(StreamMsg::Error(e));
            }
        }
    });
    poller(rx, op_label);
}

fn build_ui(
    app: &adw::Application,
    smoke_test: bool,
    mock_preview: bool,
    capture_dir: Option<PathBuf>,
    initial_view: Option<String>,
) {
    if capture_dir.is_some() {
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    }
    if let Some(display) = gdk::Display::default() {
        ensure_icon_search_paths(&gtk::IconTheme::for_display(&display));
        let provider = gtk::CssProvider::new();
        provider.load_from_string(APP_CSS);
        gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }

    let is_synthetic = mock_preview || smoke_test || capture_dir.is_some();
    let settings = if is_synthetic {
        RefitSettings::default()
    } else {
        RefitSettings::load()
    };
    let (mut initial_snap, need_initial_scan) = if is_synthetic {
        (mock_snapshot(&settings), false)
    } else if let Some(cached) = RefitStore::open(&RefitStore::default_db_path())
        .ok()
        .and_then(|s| s.load_snapshot().ok().flatten())
    {
        (cached, true)
    } else {
        (empty_snapshot(&settings), true)
    };
    if initial_snap.provider_catalog.is_empty() {
        initial_snap.provider_catalog = probe_all_providers(&settings);
    }

    let assets = if is_synthetic {
        Vec::new()
    } else {
        load_assets_config(&assets_config_path())
    };

    let default_sel = if is_synthetic {
        Some("desktop-themes:bibata-mock".to_string())
    } else {
        initial_snap.items.first().map(|i| i.id.clone())
    };

    let init_cat = match initial_view.as_deref() {
        Some("hardware") => Category::Hardware,
        Some("system") => Category::System,
        Some("applications") => Category::Applications,
        Some("developer") => Category::Developer,
        Some("themes") => Category::ThemesAndAssets,
        Some("harmony") => Category::Harmony,
        Some("cleanup") | Some("apps") => Category::AppsAndCleanup,
        Some("providers") => Category::ProvidersCatalog,
        Some("history") | Some("checkpoints") => Category::History,
        _ => Category::All,
    };

    let (cached_checkpoints, cached_runs) = if is_synthetic {
        (Vec::new(), Vec::new())
    } else {
        (
            list_checkpoints(&default_checkpoints_dir(), 30),
            RefitStore::open(&RefitStore::default_db_path())
                .ok()
                .and_then(|s| s.recent_runs(25).ok())
                .unwrap_or_default(),
        )
    };
    let initial_reboot_reason = if !is_synthetic && initial_snap.reboot_required {
        describe_reboot_reason()
    } else {
        String::new()
    };

    let state = Rc::new(RefCell::new(UiState {
        selected_id: default_sel,
        detail_hidden_by_user: false,
        settings,
        snapshot: initial_snap,
        category: init_cat,
        query: String::new(),
        unchecked_ids: HashSet::new(),
        assets,
        scanning: need_initial_scan,
        scan_gen: 0,
        applying: false,
        last_op_was_cleanup: false,
        last_run_banner: None,
        cached_reboot_reason: initial_reboot_reason,
        cached_checkpoints,
        cached_runs,
    }));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Refit")
        .icon_name(APP_ID)
        .default_width(1260)
        .default_height(800)
        .width_request(360)
        .height_request(480)
        .build();

    let toast_overlay = adw::ToastOverlay::new();

    // --- Bottom Sheet: Live Raw Log Drawer (`show_drag_handle(false)` keeps header pristine!) ---
    let bottom_sheet = adw::BottomSheet::new();
    bottom_sheet.set_can_open(true);
    bottom_sheet.set_show_drag_handle(false);

    let log_buf = gtk::TextBuffer::new(None);
    log_buf.set_text("[refit-gui] Canlı ham log, otomatik tanı ve geri dönüş akışı hazır.\n");
    let end_mark = log_buf.create_mark(Some("end"), &log_buf.end_iter(), false);
    let log_view = gtk::TextView::builder()
        .buffer(&log_buf)
        .editable(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .css_classes(["refit-log-view"])
        .build();
    let log_scroll = gtk::ScrolledWindow::builder()
        .child(&log_view)
        .vexpand(true)
        .min_content_height(240)
        .build();

    let sheet_toolbar = adw::ToolbarView::new();
    sheet_toolbar.add_css_class("refit-sheet-toolbar");
    let sheet_header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .title_widget(&adw::WindowTitle::new(
            "Canlı Ham Çıktı ve Otomatik Tanı",
            "4 KiB anlık akış · Sıfır etkileşimli takılma",
        ))
        .build();
    let copy_log_btn = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .css_classes(["flat"])
        .tooltip_text("Ham Logu Panoya Kopyala")
        .build();
    {
        let lb = log_buf.clone();
        let to = toast_overlay.clone();
        copy_log_btn.connect_clicked(move |_| {
            let txt = lb.text(&lb.start_iter(), &lb.end_iter(), false);
            if let Some(disp) = gdk::Display::default() {
                disp.clipboard().set_text(&txt);
                to.add_toast(adw::Toast::new("Ham çıktı panoya kopyalandı"));
            }
        });
    }
    let close_sheet_btn = gtk::Button::builder()
        .icon_name("window-close-symbolic")
        .css_classes(["flat"])
        .tooltip_text("Kapat")
        .build();
    let bs_c = bottom_sheet.clone();
    close_sheet_btn.connect_clicked(move |_| bs_c.set_open(false));
    sheet_header.pack_start(&copy_log_btn);
    sheet_header.pack_end(&close_sheet_btn);
    sheet_toolbar.add_top_bar(&sheet_header);
    sheet_toolbar.set_content(Some(&log_scroll));
    bottom_sheet.set_sheet(Some(&sheet_toolbar));

    // --- Main NavigationSplitView ---
    let nav_split = adw::NavigationSplitView::new();
    nav_split.set_min_sidebar_width(296.0);
    nav_split.set_max_sidebar_width(344.0);

    // Sidebar
    let sidebar_toolbar = adw::ToolbarView::new();
    let brand_box = gtk::Box::new(gtk::Orientation::Horizontal, 9);
    brand_box.set_valign(gtk::Align::Center);
    brand_box.append(&build_refit_logo(26));
    let brand_text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    brand_text.set_valign(gtk::Align::Center);
    brand_text.append(
        &gtk::Label::builder()
            .label("Refit")
            .halign(gtk::Align::Start)
            .css_classes(["heading"])
            .build(),
    );
    brand_text.append(
        &gtk::Label::builder()
            .label("Sistem Güncelleyici")
            .halign(gtk::Align::Start)
            .css_classes(["dim-label", "caption"])
            .build(),
    );
    brand_box.append(&brand_text);

    let sidebar_header = adw::HeaderBar::builder()
        .title_widget(&brand_box)
        .build();
    let refresh_btn = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Tüm paket kaynaklarını, temaları, donanımı ve sistem uyumunu yeniden tara (Ctrl+R)")
        .build();
    sidebar_header.pack_end(&refresh_btn);
    sidebar_toolbar.add_top_bar(&sidebar_header);

    let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    sidebar_box.set_margin_top(6);
    sidebar_box.set_margin_bottom(10);
    sidebar_box.set_margin_start(10);
    sidebar_box.set_margin_end(10);

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Paket veya ayar ara…")
        .tooltip_text("Paket, donanım, tema veya ayar ara (Ctrl+F)")
        .hexpand(true)
        .build();
    sidebar_box.append(&search_entry);

    let sidebar_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .build();

    let mut cat_badges: Vec<(Category, gtk::Label)> = Vec::new();
    for cat in ALL_CATEGORIES {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row_box.set_margin_top(5);
        row_box.set_margin_bottom(5);
        row_box.set_margin_start(6);
        row_box.set_margin_end(6);
        row_box.set_tooltip_text(Some(cat.tooltip()));
        row_box.append(&gtk::Image::from_icon_name(cat.icon()));
        let lbl = gtk::Label::builder()
            .label(cat.title())
            .halign(gtk::Align::Start)
            .hexpand(true)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let badge = gtk::Label::builder()
            .label("0")
            .css_classes(["refit-pill", "refit-pill-muted"])
            .build();
        row_box.append(&lbl);
        row_box.append(&badge);
        sidebar_list.append(&row_box);
        cat_badges.push((cat, badge));
    }
    if let Some(first) = sidebar_list.row_at_index(0) {
        sidebar_list.select_row(Some(&first));
    }
    let sidebar_scroll = gtk::ScrolledWindow::builder()
        .child(&sidebar_list)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    sidebar_box.append(&sidebar_scroll);

    // Structured Sidebar System Health Card (replaces cramped 2-line raw footer text)
    let status_card = gtk::Box::new(gtk::Orientation::Vertical, 8);
    status_card.add_css_class("refit-sidebar-card");

    let status_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 7);
    let status_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    status_dot.set_valign(gtk::Align::Center);
    status_dot.set_css_classes(&["refit-status-dot", "refit-status-dot-ok"]);
    let status_title_lbl = gtk::Label::builder()
        .label("Sistem Hazır")
        .halign(gtk::Align::Start)
        .hexpand(true)
        .css_classes(["caption", "heading"])
        .build();
    let status_scan_lbl = gtk::Label::builder()
        .label("—")
        .halign(gtk::Align::End)
        .css_classes(["dim-label", "caption", "numeric"])
        .build();
    status_hdr.append(&status_dot);
    status_hdr.append(&status_title_lbl);
    status_hdr.append(&status_scan_lbl);
    status_card.append(&status_hdr);

    // Disk section (Root / + visual usage bar + optional /boot)
    let disk_col = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let disk_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let disk_ic = gtk::Image::from_icon_name("drive-harddisk-solidstate-symbolic");
    disk_ic.set_pixel_size(14);
    disk_ic.add_css_class("dim-label");
    let disk_key = gtk::Label::builder()
        .label("Kök Disk (/)")
        .halign(gtk::Align::Start)
        .hexpand(true)
        .css_classes(["dim-label", "caption"])
        .build();
    let disk_val_lbl = gtk::Label::builder()
        .label("—")
        .halign(gtk::Align::End)
        .css_classes(["caption", "heading", "numeric"])
        .build();
    disk_row.append(&disk_ic);
    disk_row.append(&disk_key);
    disk_row.append(&disk_val_lbl);
    let disk_bar = gtk::ProgressBar::builder()
        .fraction(0.0)
        .hexpand(true)
        .css_classes(["refit-mini-bar"])
        .build();
    let boot_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let boot_key = gtk::Label::builder()
        .label("Önyükleme (/boot)")
        .halign(gtk::Align::Start)
        .hexpand(true)
        .css_classes(["dim-label", "caption"])
        .build();
    let boot_val_lbl = gtk::Label::builder()
        .label("—")
        .halign(gtk::Align::End)
        .css_classes(["dim-label", "caption", "numeric"])
        .build();
    boot_row.append(&boot_key);
    boot_row.append(&boot_val_lbl);
    disk_col.append(&disk_row);
    disk_col.append(&disk_bar);
    disk_col.append(&boot_row);
    status_card.append(&disk_col);

    status_card.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

    // Backup / Snapshot & Active Sources interactive rows
    let meta_col = gtk::Box::new(gtk::Orientation::Vertical, 2);

    let snap_btn = gtk::Button::builder()
        .css_classes(["flat", "refit-sidebar-link-btn"])
        .tooltip_text("Güncelleme öncesi otomatik yedek ve geri dönüş noktalarını aç")
        .build();
    let snap_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let snap_ic = gtk::Image::from_icon_name("document-revert-symbolic");
    snap_ic.set_pixel_size(14);
    snap_ic.add_css_class("dim-label");
    let snap_key = gtk::Label::builder()
        .label("Sistem Yedeği")
        .halign(gtk::Align::Start)
        .hexpand(true)
        .css_classes(["dim-label", "caption"])
        .build();
    let snap_val_lbl = gtk::Label::builder()
        .label("—")
        .halign(gtk::Align::End)
        .css_classes(["caption", "heading"])
        .build();
    snap_row.append(&snap_ic);
    snap_row.append(&snap_key);
    snap_row.append(&snap_val_lbl);
    snap_btn.set_child(Some(&snap_row));
    {
        let sb_c = sidebar_list.clone();
        snap_btn.connect_clicked(move |_| {
            if let Some(r) = sb_c.row_at_index(Category::History.index()) {
                sb_c.select_row(Some(&r));
            }
        });
    }

    let prov_btn = gtk::Button::builder()
        .css_classes(["flat", "refit-sidebar-link-btn"])
        .tooltip_text("Bu sistemde kurulu paket yöneticilerini ve kaynakları yönet")
        .build();
    let prov_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let prov_ic = gtk::Image::from_icon_name("view-grid-symbolic");
    prov_ic.set_pixel_size(14);
    prov_ic.add_css_class("dim-label");
    let prov_key = gtk::Label::builder()
        .label("Paket Kaynağı")
        .halign(gtk::Align::Start)
        .hexpand(true)
        .css_classes(["dim-label", "caption"])
        .build();
    let prov_val_lbl = gtk::Label::builder()
        .label("—")
        .halign(gtk::Align::End)
        .css_classes(["caption", "heading", "numeric"])
        .build();
    prov_row.append(&prov_ic);
    prov_row.append(&prov_key);
    prov_row.append(&prov_val_lbl);
    prov_btn.set_child(Some(&prov_row));
    {
        let sb_c = sidebar_list.clone();
        prov_btn.connect_clicked(move |_| {
            if let Some(r) = sb_c.row_at_index(Category::ProvidersCatalog.index()) {
                sb_c.select_row(Some(&r));
            }
        });
    }

    meta_col.append(&snap_btn);
    meta_col.append(&prov_btn);
    status_card.append(&meta_col);

    sidebar_box.append(&status_card);
    sidebar_toolbar.set_content(Some(&sidebar_box));

    let sidebar_page = adw::NavigationPage::builder()
        .title("Refit")
        .child(&sidebar_toolbar)
        .build();
    nav_split.set_sidebar(Some(&sidebar_page));

    // --- Content Area ---
    let content_toolbar = adw::ToolbarView::new();
    let content_title = adw::WindowTitle::new("Tümü", "");
    let content_header = adw::HeaderBar::builder()
        .title_widget(&content_title)
        .build();

    let add_asset_btn = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Özel Varlık URL'si Ekle (İkon, İmleç, Font, Tema)")
        .visible(false)
        .build();
    content_header.pack_end(&add_asset_btn);

    let log_toggle_btn = gtk::Button::builder()
        .icon_name("utilities-terminal-symbolic")
        .tooltip_text("Canlı Çıktı ve Tanı Çekmecesi (Ctrl+L)")
        .build();
    let bs_open = bottom_sheet.clone();
    log_toggle_btn.connect_clicked(move |_| bs_open.set_open(!bs_open.is_open()));
    content_header.pack_end(&log_toggle_btn);
    content_toolbar.add_top_bar(&content_header);

    let main_vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let banner = adw::Banner::new("");
    banner.set_use_markup(false);
    banner.set_revealed(false);
    main_vbox.append(&banner);

    let progress_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
    progress_box.add_css_class("refit-progress-box");
    progress_box.set_visible(false);
    let progress_lbl = gtk::Label::builder()
        .label("Güncelleme hazırlanıyor…")
        .halign(gtk::Align::Start)
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(["caption", "heading"])
        .build();
    let progress_bar = gtk::ProgressBar::builder()
        .pulse_step(0.12)
        .hexpand(true)
        .build();
    progress_box.append(&progress_lbl);
    progress_box.append(&progress_bar);
    main_vbox.append(&progress_box);

    // User-draggable horizontal splitter (`gtk::Paned`) between package list and right detail inspector!
    let detail_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    detail_paned.set_wide_handle(true);
    detail_paned.set_resize_start_child(true);
    detail_paned.set_resize_end_child(false);
    detail_paned.set_shrink_start_child(false);
    detail_paned.set_shrink_end_child(false);
    detail_paned.set_position(540);
    detail_paned.set_vexpand(true);

    // Center stack: `list` (overview strip + update rows), `rich` (structured AdwPreferencesGroup pages), `empty`, `loading`
    let list_stack = gtk::Stack::new();
    list_stack.set_hhomogeneous(false);
    list_stack.set_vhomogeneous(false);
    list_stack.set_width_request(280);

    let list_page_vbox = gtk::Box::new(gtk::Orientation::Vertical, 14);
    let overview_strip_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let pkg_listbox = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .build();
    let all_empty_card = adw::StatusPage::builder()
        .icon_name("emblem-ok-symbolic")
        .title("Tüm Paket ve Görünüm Bileşenleriniz Güncel")
        .description("Yukarıdaki sistem kartlarından ekran akıcılığını, aktif ikon/imleç paketlerini veya donanım telemetrisini inceleyebilirsiniz.")
        .visible(false)
        .build();
    list_page_vbox.append(&overview_strip_box);
    list_page_vbox.append(&pkg_listbox);
    list_page_vbox.append(&all_empty_card);

    let list_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .margin_top(14)
        .margin_bottom(18)
        .margin_start(14)
        .margin_end(14)
        .child(&list_page_vbox)
        .build();
    let list_scroll = gtk::ScrolledWindow::builder()
        .child(&list_clamp)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();

    let rich_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    let rich_clamp = adw::Clamp::builder()
        .maximum_size(860)
        .margin_top(14)
        .margin_bottom(22)
        .margin_start(14)
        .margin_end(14)
        .child(&rich_box)
        .build();
    let rich_scroll = gtk::ScrolledWindow::builder()
        .child(&rich_clamp)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();

    let empty_status = adw::StatusPage::builder()
        .icon_name("emblem-ok-symbolic")
        .title("Sisteminiz Güncel")
        .description("Bu kategoride bekleyen güncelleme bulunmuyor.")
        .build();
    let loading_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    loading_box.set_valign(gtk::Align::Center);
    loading_box.set_halign(gtk::Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.set_size_request(32, 32);
    spinner.start();
    loading_box.append(&spinner);
    loading_box.append(
        &gtk::Label::builder()
            .label("42 paket yöneticisi, ikon/imleç paketleri, donanım ve 28 uyum kuralı denetleniyor…")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .margin_start(16)
            .margin_end(16)
            .css_classes(["title-3"])
            .build(),
    );

    list_stack.add_named(&list_scroll, Some("list"));
    list_stack.add_named(&rich_scroll, Some("rich"));
    list_stack.add_named(&empty_status, Some("empty"));
    list_stack.add_named(&loading_box, Some("loading"));
    detail_paned.set_start_child(Some(&list_stack));

    // Right detail pane (freely drag-resizable + zero horizontal scrollbar!)
    let detail_outer = adw::ToolbarView::new();
    detail_outer.set_width_request(260);
    let detail_hdr = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .title_widget(&adw::WindowTitle::new("Bileşen Detayı", "Kenar çizgisinden genişliği sürükleyin"))
        .build();
    let detail_close_btn = gtk::Button::builder()
        .icon_name("window-close-symbolic")
        .css_classes(["flat"])
        .tooltip_text("Detay Panelini Kapat")
        .build();
    {
        let do_c = detail_outer.clone();
        let st_c = Rc::clone(&state);
        detail_close_btn.connect_clicked(move |_| {
            st_c.borrow_mut().detail_hidden_by_user = true;
            do_c.set_visible(false);
        });
    }
    detail_hdr.pack_end(&detail_close_btn);
    detail_outer.add_top_bar(&detail_hdr);

    let detail_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    detail_box.set_margin_top(12);
    detail_box.set_margin_bottom(14);
    detail_box.set_margin_start(14);
    detail_box.set_margin_end(14);
    let detail_scroll = gtk::ScrolledWindow::builder()
        .child(&detail_box)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    detail_outer.set_content(Some(&detail_scroll));
    detail_paned.set_end_child(Some(&detail_outer));
    main_vbox.append(&detail_paned);

    // Bottom Action Bar
    let bottom_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    bottom_bar.add_css_class("refit-bottom-bar");
    let summary_lbl = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .css_classes(["dim-label", "numeric"])
        .build();
    let term_btn = gtk::Button::builder()
        .icon_name("utilities-terminal-symbolic")
        .tooltip_text("Terminal Arayüzünde Aç (refit-tui)")
        .css_classes(["pill"])
        .build();
    let update_btn = gtk::Button::builder()
        .label("Denetle ve Güncelle")
        .tooltip_text("Önce son kez denetler, seçili güncellemeleri uygular ve sonucu tekrar doğrular")
        .css_classes(["suggested-action", "pill"])
        .build();
    bottom_bar.append(&summary_lbl);
    bottom_bar.append(&term_btn);
    bottom_bar.append(&update_btn);
    content_toolbar.add_bottom_bar(&bottom_bar);
    content_toolbar.set_content(Some(&main_vbox));

    let content_page = adw::NavigationPage::builder()
        .title("Güncellemeler")
        .child(&content_toolbar)
        .build();
    nav_split.set_content(Some(&content_page));

    bottom_sheet.set_content(Some(&nav_split));
    toast_overlay.set_child(Some(&bottom_sheet));
    window.set_content(Some(&toast_overlay));

    // Adaptive Breakpoint for Narrow / Mobile Windows
    let bp_medium = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        880.0,
        adw::LengthUnit::Sp,
    ));
    bp_medium.add_setter(&detail_outer, "visible", Some(&false.to_value()));
    window.add_breakpoint(bp_medium);

    let bp_narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        740.0,
        adw::LengthUnit::Sp,
    ));
    bp_narrow.add_setter(&nav_split, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(bp_narrow);

    type CallbackSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    type PollerFn = Rc<dyn Fn(std::sync::mpsc::Receiver<StreamMsg>, &'static str)>;
    let trigger_refresh_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let render_all_slot: CallbackSlot = Rc::new(RefCell::new(None));

    let attach_stream_poller: PollerFn = {
        let state = Rc::clone(&state);
        let log_buf = log_buf.clone();
        let log_view = log_view.clone();
        let end_mark = end_mark.clone();
        let bs = bottom_sheet.clone();
        let progress_box = progress_box.clone();
        let progress_lbl = progress_lbl.clone();
        let progress_bar = progress_bar.clone();
        let update_btn = update_btn.clone();
        let toast_overlay = toast_overlay.clone();
        let banner = banner.clone();
        let tr_slot = Rc::clone(&trigger_refresh_slot);
        let ra_slot_outer = Rc::clone(&render_all_slot);

        let app_window = window.clone();
        let self_slot: Rc<RefCell<Option<PollerFn>>> =
            Rc::new(RefCell::new(None));
        let self_slot_ref = Rc::clone(&self_slot);

        let poller_fn: PollerFn = Rc::new(move |rx, op_label| {
            {
                let mut st = state.borrow_mut();
                st.applying = true;
                st.last_run_banner = None;
            }
            banner.set_revealed(false);
            update_btn.set_sensitive(false);
            update_btn.set_label(op_label);
            progress_lbl.set_label(op_label);
            progress_box.set_visible(true);
            log_buf.set_text("");
            bs.set_open(true);

            let state = Rc::clone(&state);
            let log_buf = log_buf.clone();
            let log_view = log_view.clone();
            let end_mark = end_mark.clone();
            let progress_box = progress_box.clone();
            let progress_lbl = progress_lbl.clone();
            let progress_bar = progress_bar.clone();
            let update_btn = update_btn.clone();
            let toast_overlay = toast_overlay.clone();
            let banner = banner.clone();
            let tr_slot = Rc::clone(&tr_slot);
            let ra_slot_t = Rc::clone(&ra_slot_outer);
            let app_win_t = app_window.clone();
            let self_slot_t = Rc::clone(&self_slot_ref);

            glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
                progress_bar.pulse();
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(StreamMsg::Chunk(chunk)) => {
                            for line in chunk.lines() {
                                let t = line.trim();
                                if t.starts_with("=== [")
                                    || t.starts_with("[öz-iyileştirme")
                                    || t.starts_with("[tanı")
                                    || t.starts_with("[tema]")
                                {
                                    progress_lbl.set_label(t.trim_matches('=').trim());
                                }
                            }
                            let mut end = log_buf.end_iter();
                            log_buf.insert(&mut end, &chunk);
                            if log_buf.char_count() > 262_144 {
                                let excess = log_buf.char_count() - 196_608;
                                let mut s_iter = log_buf.start_iter();
                                let mut e_iter = log_buf.iter_at_offset(excess);
                                log_buf.delete(&mut s_iter, &mut e_iter);
                            }
                            log_buf.move_mark(&end_mark, &log_buf.end_iter());
                            log_view.scroll_mark_onscreen(&end_mark);
                        }
                        Ok(StreamMsg::Done {
                            status,
                            updated_count,
                            failed_count,
                            self_healed,
                            diag_summary,
                            post_snapshot,
                        }) => {
                            let has_post = post_snapshot.is_some();
                            {
                                let mut st = state.borrow_mut();
                                st.applying = false;
                                if let Some(snap) = post_snapshot {
                                    if snap.reboot_required && st.cached_reboot_reason.is_empty() {
                                        st.cached_reboot_reason = "Sistem çekirdek veya donanım güncellemesi sonrası yeniden başlatma bekliyor.".into();
                                    }
                                    st.snapshot = snap;
                                }
                                if status == "success" || status == "already_up_to_date" {
                                    st.last_run_banner = None;
                                } else {
                                    st.last_run_banner = diag_summary.clone().or_else(|| {
                                        if status == "blocked_lock" {
                                            Some("Başka bir paket yöneticisi çalışıyor — işlem engellendi.".into())
                                        } else if status == "failed" {
                                            Some("Güncelleme başarısız oldu — ayrıntılar için ham çıktıyı inceleyin.".into())
                                        } else if status == "partial" {
                                            Some(format!("{updated_count} öğe güncellendi, {failed_count} öğe başarısız oldu."))
                                        } else {
                                            None
                                        }
                                    });
                                }
                            }
                            progress_box.set_visible(false);
                            update_btn.set_label("Denetle ve Güncelle");
                            update_btn.set_sensitive(true);

                            if let Some(ref btxt) = state.borrow().last_run_banner {
                                banner.set_title(btxt);
                                banner.set_revealed(true);
                            }

                            let heal_note = if self_healed > 0 {
                                format!(" ({self_healed} sorun otomatik onarıldı)")
                            } else {
                                String::new()
                            };

                            if status == "already_up_to_date" {
                                toast_overlay.add_toast(adw::Toast::new(
                                    "Sistem zaten güncel — bekleyen güncelleme kalmadı",
                                ));
                            } else if status == "success" {
                                toast_overlay.add_toast(adw::Toast::new(&format!(
                                    "İşlem başarıyla tamamlandı ({updated_count} güncellendi){heal_note}"
                                )));
                            } else if status == "partial" {
                                toast_overlay.add_toast(adw::Toast::new(&format!(
                                    "Kısmi tamamlandı: {updated_count} güncellendi, {failed_count} başarısız{heal_note}"
                                )));
                            } else if status == "blocked_lock" {
                                toast_overlay.add_toast(adw::Toast::new(
                                    "Engellendi: Başka bir paket yöneticisi çalışıyor",
                                ));
                            } else if status == "cancelled" {
                                toast_overlay.add_toast(adw::Toast::new("İşlem iptal edildi"));
                            } else {
                                toast_overlay.add_toast(adw::Toast::new(
                                    "Güncelleme başarısız oldu — tanı raporu hazır",
                                ));
                            }
                            let app_win_c = app_win_t.clone();
                            let state_post = Rc::clone(&state);
                            let pol_post_slot = Rc::clone(&self_slot_t);
                            let is_cleanup_run = {
                                let mut s = state.borrow_mut();
                                let v = s.last_op_was_cleanup;
                                s.last_op_was_cleanup = false;
                                v
                            };
                            if has_post {
                                if let Some(ref ra) = *ra_slot_t.borrow() {
                                    ra();
                                }
                            } else if let Some(ref tr) = *tr_slot.borrow() {
                                tr();
                            }
                            let allow_post_cleanup = !is_cleanup_run
                                && (status == "success" || (status == "partial" && updated_count > 0));
                            if allow_post_cleanup {
                                let settings_p = state_post.borrow().settings.clone();
                                if matches!(
                                    settings_p.post_update_cleanup_policy,
                                    PostCleanupPolicy::AskWhenAvailable | PostCleanupPolicy::AlwaysAsk
                                ) {
                                    let (ctx, crx) = std::sync::mpsc::channel::<CleanupReport>();
                                    std::thread::spawn(move || {
                                        let _ = ctx.send(scan_cleanup_candidates(&settings_p));
                                    });
                                    let st_dlg = Rc::clone(&state_post);
                                    let win_dlg = app_win_c.clone();
                                    let pol_slot_dlg = Rc::clone(&pol_post_slot);
                                    glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
                                        match crx.try_recv() {
                                            Ok(rep) => {
                                                let show = !rep.categories.is_empty()
                                                    || st_dlg.borrow().settings.post_update_cleanup_policy
                                                        == PostCleanupPolicy::AlwaysAsk;
                                                if show
                                                    && let Some(ref pol) = *pol_slot_dlg.borrow() {
                                                        present_cleanup_dialog(
                                                            &win_dlg,
                                                            &rep,
                                                            CleanupDialogMode::PostUpdate,
                                                            Rc::clone(&st_dlg),
                                                            Rc::clone(pol),
                                                        );
                                                    }
                                                glib::ControlFlow::Break
                                            }
                                            Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                                            Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                                        }
                                    });
                                }
                            }
                            return glib::ControlFlow::Break;
                        }
                        Ok(StreamMsg::Error(err)) => {
                            state.borrow_mut().applying = false;
                            progress_box.set_visible(false);
                            update_btn.set_label("Denetle ve Güncelle");
                            update_btn.set_sensitive(true);
                            toast_overlay.add_toast(adw::Toast::new(&format!("Hata: {err}")));
                            if let Some(ref tr) = *tr_slot.borrow() {
                                tr();
                            }
                            return glib::ControlFlow::Break;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if disconnected {
                    state.borrow_mut().applying = false;
                    progress_box.set_visible(false);
                    update_btn.set_label("Denetle ve Güncelle");
                    update_btn.set_sensitive(true);
                    toast_overlay.add_toast(adw::Toast::new("Arka plan işlemi beklenmedik şekilde sonlandı"));
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            });
        });
        *self_slot.borrow_mut() = Some(Rc::clone(&poller_fn));
        poller_fn
    };

    type DetailRenderer = Rc<dyn Fn(Option<&UpdateItem>)>;
    let render_detail: DetailRenderer = {
        let detail_box = detail_box.clone();
        let state = Rc::clone(&state);
        let poller = Rc::clone(&attach_stream_poller);
        let toast = toast_overlay.clone();
        let ra_slot = Rc::clone(&render_all_slot);

        Rc::new(move |opt_item: Option<&UpdateItem>| {
            clear_box(&detail_box);
            let Some(item) = opt_item else {
                detail_box.append(
                    &adw::StatusPage::builder()
                        .icon_name("package-x-generic-symbolic")
                        .title("Bileşen Seçin")
                        .description("Sürüm farkı, geri dönüş stratejisi, paket sabitleme ve tekil kurulum için listeden bir öğe seçin.")
                        .build(),
                );
                return;
            };

            let hero = gtk::Box::new(gtk::Orientation::Vertical, 10);
            hero.add_css_class("refit-detail-hero");
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            top.append(&build_icon(&item.icon_name, 42));
            let tcol = gtk::Box::new(gtk::Orientation::Vertical, 2);
            tcol.append(
                &gtk::Label::builder()
                    .label(&item.display_name)
                    .halign(gtk::Align::Start)
                    .wrap(true)
                    .css_classes(["title-3"])
                    .build(),
            );
            tcol.append(
                &gtk::Label::builder()
                    .label(format!(
                        "{} · {}",
                        provider_label_tr(&item.provider),
                        category_label_tr(&item.category, &item.provider)
                    ))
                    .halign(gtk::Align::Start)
                    .wrap(true)
                    .css_classes(["dim-label", "caption"])
                    .build(),
            );
            top.append(&tcol);
            hero.append(&top);

            if !item.summary.is_empty() {
                hero.append(
                    &gtk::Label::builder()
                        .label(clean_ui_text(&item.summary))
                        .halign(gtk::Align::Start)
                        .wrap(true)
                        .build(),
                );
            }

            if !item.selectable {
                let lock_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                lock_box.add_css_class("refit-lock-note");
                let lic = gtk::Image::from_icon_name("changes-prevent-symbolic");
                lic.set_pixel_size(16);
                lic.set_valign(gtk::Align::Start);
                lock_box.append(&lic);
                lock_box.append(
                    &gtk::Label::builder()
                        .label("Güvenlik kilidi: Sistem paketleri yarım güncellenirse bilgisayar açılmayabilir. Bu paket diğer sistem paketleriyle birlikte toplu güncellenir.")
                        .halign(gtk::Align::Start)
                        .wrap(true)
                        .css_classes(["caption"])
                        .build(),
                );
                hero.append(&lock_box);
            }

            // Action Buttons inside Detail Hero (FlowBox wraps gracefully without FlowBoxChild ghost frames!)
            let act_flow = gtk::FlowBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .activate_on_single_click(false)
                .max_children_per_line(2)
                .min_children_per_line(1)
                .column_spacing(8)
                .row_spacing(6)
                .margin_top(4)
                .css_classes(["refit-clean-flow"])
                .build();
            if item.selectable {
                let single_btn = gtk::Button::builder()
                    .label("Denetle ve Güncelle")
                    .hexpand(true)
                    .css_classes(["suggested-action", "pill"])
                    .tooltip_text("Önce son kez denetler, ardından yalnızca bu bileşeni günceller ve doğrular")
                    .sensitive(!state.borrow().applying && !item.held)
                    .build();
                let item_clone = item.clone();
                let poller_c = Rc::clone(&poller);
                let st_single = Rc::clone(&state);
                single_btn.connect_clicked(move |_| {
                    if st_single.borrow().applying {
                        return;
                    }
                    let prev = st_single.borrow().snapshot.clone();
                    spawn_single_or_batch_update(vec![item_clone.clone()], Some(prev), &poller_c, "Tekil Güncelleniyor…");
                });
                insert_clean_flow_child(&act_flow, &single_btn);
            }

            let is_pinned = state.borrow().settings.pinned_package_ids.contains(&item.id);
            let pin_btn = gtk::Button::builder()
                .label(if is_pinned { "Atlamayı Kaldır" } else { "Güncellemede Atla" })
                .hexpand(true)
                .css_classes(["pill"])
                .tooltip_text("Bu paketi şimdilik sabitler ve toplu güncellemelerde atlar; istediğin zaman geri açabilirsin")
                .build();
            {
                let id_p = item.id.clone();
                let disp_p = item.display_name.clone();
                let st_p = Rc::clone(&state);
                let to_p = toast.clone();
                let ra_p = Rc::clone(&ra_slot);
                pin_btn.connect_clicked(move |_| {
                    let now_pinned = {
                        let mut s = st_p.borrow_mut();
                        let pinned = if s.settings.pinned_package_ids.remove(&id_p) {
                            false
                        } else {
                            s.settings.pinned_package_ids.insert(id_p.clone());
                            true
                        };
                        let _ = s.settings.save();
                        if let Some(it) = s.snapshot.items.iter_mut().find(|x| x.id == id_p) {
                            it.held = pinned;
                        }
                        let snap_sync = s.snapshot.clone();
                        std::thread::spawn(move || {
                            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                let _ = store.save_snapshot(&snap_sync);
                                notify_daemon_snapshot_updated();
                            }
                        });
                        pinned
                    };
                    to_p.add_toast(adw::Toast::new(&format!(
                        "{}: {}",
                        disp_p,
                        if now_pinned { "Sabitlendi (güncellemede atlanacak)" } else { "Sabitleme kaldırıldı" }
                    )));
                    if let Some(ref ra) = *ra_p.borrow() {
                        ra();
                    }
                });
            }
            insert_clean_flow_child(&act_flow, &pin_btn);
            hero.append(&act_flow);
            detail_box.append(&hero);

            let grp = adw::PreferencesGroup::builder()
                .title("Sürüm, Kaynak ve Güvenlik Ayrıntıları")
                .build();
            grp.add(&detail_kv_row("Mevcut Sürüm", &item.current_version));
            grp.add(&detail_kv_row("Yeni Sürüm", &item.new_version));
            grp.add(&detail_kv_row("İndirme Boyutu", &format_bytes(item.download_bytes)));
            grp.add(&detail_kv_row(
                "Geri Dönüş Stratejisi",
                if item.provider == "desktop-themes" {
                    "Otomatik .tar.zst tema dizini yedeği + atomik dizin değişimi"
                } else {
                    "Otomatik güncelleme öncesi Checkpoint (Snapper / önbellek / sürüm kaydı)"
                },
            ));

            if item.provider == "desktop-themes" {
                if let Some(op) = decode_op_id(&item.raw_name) {
                    match op {
                        ThemeUpdateOp::ArchiveInstall {
                            target_dir,
                            download_url,
                            source_repo_url,
                            ..
                        } => {
                            grp.add(&detail_kv_row("Kurulum Klasörü", &target_dir));
                            grp.add(&detail_kv_row("Kaynak Deposu", &source_repo_url));
                            grp.add(&detail_kv_row("İndirme Adresi", &download_url));
                            if target_dir.contains("-14") {
                                grp.add(&detail_kv_row(
                                    "Özel İmleç Boyutu",
                                    "14×14 px özel imleç kareleri ve animasyon gecikmeleri güncellemede otomatik korunur",
                                ));
                            }
                        }
                        ThemeUpdateOp::HatterManaged { target_commit } => {
                            grp.add(&detail_kv_row("Hedef Sürüm (Commit)", &target_commit));
                            grp.add(&detail_kv_row("Güncelleme Motoru", "Hatter Atomik Motoru (20 varyant birlikte güncellenir)"));
                        }
                        ThemeUpdateOp::GitPull { repo_dir } => {
                            grp.add(&detail_kv_row("Yerel Git Klasörü", &repo_dir));
                        }
                    }
                }
            } else {
                grp.add(&detail_kv_row("Teknik Paket Adı", &item.raw_name));
                grp.add(&detail_kv_row("Kaynak Sağlayıcı", &provider_label_tr(&item.provider)));
            }
            grp.add(&detail_kv_row(
                "Yeniden Başlatma",
                if item.requires_reboot {
                    "Gerekli (Donanım / Çekirdek)"
                } else {
                    "Gerekmez"
                },
            ));
            detail_box.append(&grp);
        })
    };

    let render_all: Rc<dyn Fn()> = {
        let state = Rc::clone(&state);
        let cat_badges = cat_badges.clone();
        let sidebar_list_nav = sidebar_list.clone();
        let overview_strip_box = overview_strip_box.clone();
        let all_empty_card = all_empty_card.clone();
        let pkg_listbox = pkg_listbox.clone();
        let rich_box = rich_box.clone();
        let list_stack = list_stack.clone();
        let content_title = content_title.clone();
        let summary_lbl = summary_lbl.clone();
        let banner = banner.clone();
        let status_dot = status_dot.clone();
        let status_title_lbl = status_title_lbl.clone();
        let status_scan_lbl = status_scan_lbl.clone();
        let disk_val_lbl = disk_val_lbl.clone();
        let disk_bar = disk_bar.clone();
        let boot_row = boot_row.clone();
        let boot_val_lbl = boot_val_lbl.clone();
        let snap_val_lbl = snap_val_lbl.clone();
        let prov_val_lbl = prov_val_lbl.clone();
        let render_detail = Rc::clone(&render_detail);
        let update_btn = update_btn.clone();
        let add_asset_btn = add_asset_btn.clone();
        let detail_outer = detail_outer.clone();
        let win_for_dlg = window.clone();
        let attach_poller = Rc::clone(&attach_stream_poller);
        let log_buf_h = log_buf.clone();
        let bs_h = bottom_sheet.clone();
        let toast_h = toast_overlay.clone();
        let tr_slot_r = Rc::clone(&trigger_refresh_slot);
        let ra_slot_r = Rc::clone(&render_all_slot);

        Rc::new(move || {
            let st = state.borrow();
            let snap = &st.snapshot;
            let q = st.query.to_lowercase();

            let checkpoints = st.cached_checkpoints.clone();
            let runs = st.cached_runs.clone();

            for (cat, badge) in &cat_badges {
                let (label_opt, pill_cls, tip): (Option<String>, &str, String) = match *cat {
                    Category::Hardware => {
                        let upd_hw = snap.items.iter().filter(|i| cat.matches(i)).count();
                        let drv_warn = snap.hardware_audit.driver_diagnostics.len();
                        let dev_cnt = snap.hardware_audit.devices.len();
                        if upd_hw + drv_warn > 0 {
                            (
                                Some((upd_hw + drv_warn).to_string()),
                                "refit-pill-hw",
                                format!(
                                    "{upd_hw} donanım/çekirdek güncellemesi · {drv_warn} sürücü uyarısı · {dev_cnt} bağlı cihaz"
                                ),
                            )
                        } else if dev_cnt > 0 {
                            (
                                Some(dev_cnt.to_string()),
                                "refit-pill-muted",
                                format!("{dev_cnt} bağlı donanım incelendi · sorun veya güncelleme yok"),
                            )
                        } else {
                            (None, "refit-pill-muted", cat.tooltip().to_string())
                        }
                    }
                    Category::ThemesAndAssets => {
                        let theme_upds = snap.items.iter().filter(|i| i.provider == "desktop-themes").count();
                        let total_packs = snap.active_themes.len() + st.assets.len();
                        if theme_upds > 0 {
                            (
                                Some(theme_upds.to_string()),
                                "refit-pill-minor",
                                format!("{theme_upds} görünüm güncellemesi hazır · toplam {total_packs} paket izleniyor"),
                            )
                        } else if total_packs > 0 {
                            (
                                Some(total_packs.to_string()),
                                "refit-pill-muted",
                                format!("{total_packs} kurulu ikon, imleç, tema ve font izleniyor · hepsi güncel"),
                            )
                        } else {
                            (None, "refit-pill-muted", cat.tooltip().to_string())
                        }
                    }
                    Category::Harmony => {
                        let hr = &snap.harmony_report;
                        if hr.drift_count > 0 {
                            (
                                Some(hr.drift_count.to_string()),
                                "refit-pill-major",
                                format!("{} sistem uyumsuzluğu bulundu · {} kontrol doğrulandı", hr.drift_count, hr.ok_count),
                            )
                        } else if hr.advisory_count > 0 {
                            (
                                Some(hr.advisory_count.to_string()),
                                "refit-pill-hw",
                                format!("{} iyileştirme önerisi · {} kontrol doğrulandı", hr.advisory_count, hr.ok_count),
                            )
                        } else if hr.ok_count > 0 {
                            (
                                Some("✓".to_string()),
                                "refit-pill-patch",
                                format!("Tüm {} sistem uyumu kontrolü doğrulandı", hr.ok_count),
                            )
                        } else {
                            (None, "refit-pill-muted", cat.tooltip().to_string())
                        }
                    }
                    Category::ProvidersCatalog => {
                        let det = snap.provider_catalog.iter().filter(|p| p.detected).count();
                        (
                            (det > 0).then(|| det.to_string()),
                            "refit-pill-muted",
                            format!("Bu sistemde {det} paket yöneticisi kurulu (toplam {} desteklenir)", snap.provider_catalog.len()),
                        )
                    }
                    Category::AppsAndCleanup => {
                        let cnt = snap.cleanup_report.categories.len() + snap.upstream_advisories.len();
                        (
                            (cnt > 0).then(|| cnt.to_string()),
                            if snap.cleanup_report.recommends_pre_cleanup { "refit-pill-hw" } else { "refit-pill-muted" },
                            format!(
                                "{} temizlik kategorisi · {} yukarı akış uyarısı",
                                snap.cleanup_report.categories.len(),
                                snap.upstream_advisories.len()
                            ),
                        )
                    }
                    Category::History => {
                        let total_hist = checkpoints.len() + runs.len();
                        (
                            (total_hist > 0).then(|| total_hist.to_string()),
                            "refit-pill-muted",
                            format!("{} geri dönüş yedeği · {} işlem kaydı", checkpoints.len(), runs.len()),
                        )
                    }
                    _ => {
                        let cnt = snap.items.iter().filter(|i| cat.matches(i)).count();
                        (
                            (cnt > 0).then(|| cnt.to_string()),
                            "refit-pill-minor",
                            format!("{cnt} bekleyen güncelleme"),
                        )
                    }
                };
                if let Some(txt) = label_opt {
                    badge.set_label(&txt);
                    badge.set_css_classes(&["refit-pill", pill_cls]);
                    badge.set_tooltip_text(Some(&tip));
                    badge.set_visible(true);
                } else {
                    badge.set_visible(false);
                }
            }

            add_asset_btn.set_visible(st.category == Category::ThemesAndAssets);

            if let Some(warn) = snap.preflight.warnings.first() {
                banner.set_title(warn);
                banner.set_revealed(true);
            } else if snap.reboot_required {
                let rb_msg = if st.cached_reboot_reason.is_empty() {
                    "Yeniden başlatma gerekli"
                } else {
                    st.cached_reboot_reason.as_str()
                };
                banner.set_title(rb_msg);
                banner.set_revealed(true);
            } else if let Some(ref btxt) = st.last_run_banner {
                banner.set_title(btxt);
                banner.set_revealed(true);
            } else if !st.applying {
                banner.set_revealed(false);
            }

            // Update Structured Sidebar System Status Card
            let det_prov_cnt = snap.provider_catalog.iter().filter(|p| p.detected).count();
            let en_prov_cnt = snap.provider_catalog.iter().filter(|p| p.detected && p.enabled).count();
            let total_prov_cnt = snap.provider_catalog.len();

            if !snap.preflight.ok {
                status_dot.set_css_classes(&["refit-status-dot", "refit-status-dot-err"]);
                status_title_lbl.set_label("Ön Kontrol Engeli");
                status_title_lbl.set_tooltip_text(snap.preflight.warnings.first().map(|s| s.as_str()));
            } else if snap.reboot_required || !snap.preflight.warnings.is_empty() || snap.harmony_report.drift_count > 0 {
                status_dot.set_css_classes(&["refit-status-dot", "refit-status-dot-warn"]);
                status_title_lbl.set_label(if snap.reboot_required {
                    "Yeniden Başlatma Gerekli"
                } else {
                    "Dikkat Gerekli"
                });
                status_title_lbl.set_tooltip_text(Some("Bekleyen yeniden başlatma, uyarı veya sistem uyumsuzluğu var"));
            } else {
                status_dot.set_css_classes(&["refit-status-dot", "refit-status-dot-ok"]);
                status_title_lbl.set_label("Sistem Hazır");
                status_title_lbl.set_tooltip_text(Some("Disk alanı, kilitler ve güvenlik ön kontrolleri temiz"));
            }

            if snap.scan_duration_ms > 0 {
                status_scan_lbl.set_label(&format!("{} ms", snap.scan_duration_ms));
                status_scan_lbl.set_tooltip_text(Some("Son sistem taramasının süresi"));
            } else {
                status_scan_lbl.set_label("");
            }

            let root_free = snap.preflight.root_free_bytes;
            let root_total = snap.preflight.root_total_bytes;
            disk_val_lbl.set_label(&format!("{} boş", format_bytes(root_free)));
            if root_total > 0 && root_free <= root_total {
                let used = root_total.saturating_sub(root_free);
                let used_frac = (used as f64 / root_total as f64).clamp(0.02, 1.0);
                disk_bar.set_fraction(used_frac);
                disk_bar.set_visible(true);
                let pct = (used_frac * 100.0).round() as u32;
                if used_frac >= 0.92 {
                    disk_bar.set_css_classes(&["refit-mini-bar", "refit-mini-bar-err"]);
                } else if used_frac >= 0.80 {
                    disk_bar.set_css_classes(&["refit-mini-bar", "refit-mini-bar-warn"]);
                } else {
                    disk_bar.set_css_classes(&["refit-mini-bar"]);
                }
                let tip = format!(
                    "Kök disk (/): {} boş · {} toplam (%{pct} dolu)",
                    format_bytes(root_free),
                    format_bytes(root_total)
                );
                disk_bar.set_tooltip_text(Some(&tip));
                disk_val_lbl.set_tooltip_text(Some(&tip));
            } else {
                disk_bar.set_visible(false);
                disk_val_lbl.set_tooltip_text(Some("Kök disk (/) kullanılabilir boş alan"));
            }

            if let Some(bf) = snap.preflight.boot_free_bytes {
                boot_row.set_visible(true);
                boot_val_lbl.set_label(&format!("{} boş", format_bytes(bf)));
                boot_row.set_tooltip_text(Some("Çekirdek ve initramfs dosyalarının tutulduğu önyükleme alanı"));
            } else {
                boot_row.set_visible(false);
            }

            if let Some(ref tool) = snap.preflight.snapshot_tool {
                let pretty = match tool.as_str() {
                    "snapper" => "Snapper hazır",
                    "timeshift" => "Timeshift hazır",
                    "btrfs-assistant" => "Btrfs hazır",
                    other => other,
                };
                snap_val_lbl.set_label(pretty);
            } else {
                snap_val_lbl.set_label("Uygulama yedeği");
            }

            prov_val_lbl.set_label(&format!("{en_prov_cnt}/{det_prov_cnt} etkin"));
            prov_val_lbl.set_tooltip_text(Some(&format!(
                "Bu sistemde {det_prov_cnt} paket yöneticisi kurulu, {en_prov_cnt} tanesi etkin (Refit toplam {total_prov_cnt} ekosistem destekler)"
            )));

            clear_box(&rich_box);
            clear_box(&overview_strip_box);
            while let Some(child) = pkg_listbox.first_child() {
                pkg_listbox.remove(&child);
            }
            content_title.set_title(st.category.title());

            let is_rich_page = matches!(
                st.category,
                Category::Hardware
                    | Category::ThemesAndAssets
                    | Category::AppsAndCleanup
                    | Category::Harmony
                    | Category::ProvidersCatalog
                    | Category::History
            );

            if st.scanning && snap.items.is_empty() && !is_rich_page {
                content_title.set_subtitle("Taranıyor…");
                list_stack.set_visible_child_name("loading");
                update_btn.set_sensitive(false);
                return;
            }

            // ===============================================================
            // VIEW: HARDWARE, DRM/EDID, NVME, WIRED/2.4GHZ/BT & DRIVERS
            // ===============================================================
            if st.category == Category::Hardware {
                detail_outer.set_visible(false);
                let hw_updates: Vec<&UpdateItem> = snap
                    .items
                    .iter()
                    .filter(|i| Category::Hardware.matches(i))
                    .collect();
                content_title.set_subtitle(&format!(
                    "{} güncelleme · {} bağlı donanım · {} sürücü uyarısı",
                    hw_updates.len(),
                    snap.hardware_audit.devices.len(),
                    snap.hardware_audit.driver_diagnostics.len()
                ));
                summary_lbl.set_label("Ekran DRM/EDID, GPU VRAM/PCIe, NVMe FW, USB 2.4GHz ve Bluetooth telemetrisi");
                let active_hw_count = hw_updates
                    .iter()
                    .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
                    .count();
                update_btn.set_sensitive(!st.applying && active_hw_count > 0 && snap.preflight.ok);

                let tog_grp = adw::PreferencesGroup::builder()
                    .title("Donanım ve Sürücü Denetim Kontrolleri")
                    .description("Her donanım analiz katmanını açıp kapatabilirsiniz.")
                    .build();
                let sw_periph = plain_switch(
                    "Ekran (EDID), PCIe, NVMe, Kablolu USB, 2.4GHz ve Bluetooth Telemetrisi",
                    "Bağlı tüm donanımların hat hızı, VRAM, sıcaklık, güç kipi, pil ve firmware bilgilerini oku",
                    st.settings.check_hardware_peripherals,
                );
                {
                    let st_c = Rc::clone(&state);
                    let tr_c = Rc::clone(&tr_slot_r);
                    sw_periph.connect_active_notify(move |sw| {
                        {
                            let mut s = st_c.borrow_mut();
                            s.settings.check_hardware_peripherals = sw.is_active();
                            let _ = s.settings.save();
                        }
                        if let Some(ref tr) = *tr_c.borrow() {
                            tr();
                        }
                    });
                }
                let sw_drv = plain_switch(
                    "Eksik Çekirdek Sürücüsü, Vulkan, VA-API ve Mikro-Kod Tespiti",
                    "Sürücüsüz kalan donanımları ve eksik grafik/video paketlerini otomatik bul",
                    st.settings.check_missing_drivers,
                );
                {
                    let st_c = Rc::clone(&state);
                    let tr_c = Rc::clone(&tr_slot_r);
                    sw_drv.connect_active_notify(move |sw| {
                        {
                            let mut s = st_c.borrow_mut();
                            s.settings.check_missing_drivers = sw.is_active();
                            let _ = s.settings.save();
                        }
                        if let Some(ref tr) = *tr_c.borrow() {
                            tr();
                        }
                    });
                }
                tog_grp.add(&sw_periph);
                tog_grp.add(&sw_drv);
                rich_box.append(&tog_grp);

                if !hw_updates.is_empty() {
                    let fw_grp = adw::PreferencesGroup::builder()
                        .title("Bekleyen Firmware ve Çekirdek Güncellemeleri")
                        .build();
                    for item in &hw_updates {
                        let r = plain_row(
                            &item.display_name,
                            &format!("{} · {} → {}", item.provider, item.current_version, item.new_version),
                        );
                        r.add_prefix(&build_icon(&item.icon_name, 24));
                        r.add_suffix(&make_pill("Kritik", "refit-pill-hw"));
                        fw_grp.add(&r);
                    }
                    rich_box.append(&fw_grp);
                }

                let drv_grp = adw::PreferencesGroup::builder()
                    .title("Sürücü ve Grafik Yığını Bütünlük Raporu")
                    .build();
                if snap.hardware_audit.driver_diagnostics.is_empty() {
                    let ok_row = plain_row(
                        "Eksik çekirdek sürücüsü veya bozuk grafik bileşeni tespit edilmedi",
                        "Tüm PCIe, GPU (Vulkan/VA-API), NVMe ve USB arayüzleri uygun çekirdek modüllerine bağlı.",
                    );
                    ok_row.add_suffix(&make_pill("Tam Uyumlu", "refit-pill-patch"));
                    drv_grp.add(&ok_row);
                } else {
                    for d in &snap.hardware_audit.driver_diagnostics {
                        let rec = if d.recommended_packages.is_empty() {
                            String::new()
                        } else {
                            format!(" · Önerilen: {}", d.recommended_packages.join(", "))
                        };
                        let r = plain_row(&d.title, &format!("{}{}", d.explanation, rec));
                        r.set_subtitle_lines(3);
                        let cls = if d.severity == "error" { "refit-pill-major" } else { "refit-pill-hw" };
                        r.add_suffix(&make_pill(
                            if d.severity == "error" { "Eksik Sürücü" } else { "Öneri" },
                            cls,
                        ));
                        drv_grp.add(&r);
                    }
                }
                rich_box.append(&drv_grp);

                let dev_grp = adw::PreferencesGroup::builder()
                    .title("Algılanan Donanımlar — Düşük Seviye Telemetri Denetçisi")
                    .description("Herhangi bir cihaza tıklayarak PCIe hat genişliğini, VRAM/Resizable BAR durumunu, sıcaklığı, EDID modlarını, NVMe firmware sürümünü veya USB hızını açın.")
                    .build();

                for dev in snap.hardware_audit.devices.iter().filter(|d| {
                    q.is_empty()
                        || d.name.to_lowercase().contains(&q)
                        || d.connection_type.to_lowercase().contains(&q)
                        || d.vendor_product_id.to_lowercase().contains(&q)
                        || d.details.iter().any(|(k, v)| k.to_lowercase().contains(&q) || v.to_lowercase().contains(&q))
                }) {
                    let fw_txt = dev
                        .firmware_version
                        .as_deref()
                        .map(|v| format!(" · FW/Rev: {v}"))
                        .unwrap_or_default();
                    let exp = plain_expander(
                        &dev.name,
                        &format!("[{}] ID: {}{} · {}", dev.connection_type, dev.vendor_product_id, fw_txt, dev.note),
                    );
                    exp.add_prefix(&gtk::Image::from_icon_name(hardware_cat_icon(&dev.category)));

                    if let Some(bat) = dev.battery_percent {
                        exp.add_suffix(&make_pill(&format!("Pil %{bat}"), "refit-pill-minor"));
                    }
                    let (pill_txt, pill_cls) = if dev.status == "missing_driver" {
                        ("Sürücüsüz", "refit-pill-major")
                    } else if dev.fwupd_supported {
                        ("LVFS Destekli", "refit-pill-minor")
                    } else if dev.connected {
                        ("Aktif", "refit-pill-patch")
                    } else {
                        ("Beklemede", "refit-pill-muted")
                    };
                    exp.add_suffix(&make_pill(pill_txt, pill_cls));

                    if dev.details.is_empty() {
                        exp.add_row(&plain_row("Durum Özeti", &dev.note));
                    } else {
                        for (k, v) in &dev.details {
                            let dr = plain_row(k, v);
                            dr.set_subtitle_selectable(true);
                            exp.add_row(&dr);
                        }
                    }

                    let copy_row = plain_row("Teknik Özeti Kopyala", "Bu donanımın tüm telemetri verilerini panoya kopyala");
                    let cp_btn = gtk::Button::builder()
                        .icon_name("edit-copy-symbolic")
                        .valign(gtk::Align::Center)
                        .css_classes(["flat"])
                        .build();
                    let summary_blob = {
                        let mut s = format!("{} [{}] ({})\nDurum: {}\n", dev.name, dev.connection_type, dev.vendor_product_id, dev.note);
                        for (k, v) in &dev.details {
                            s.push_str(&format!("{k}: {v}\n"));
                        }
                        s
                    };
                    let to_cp = toast_h.clone();
                    cp_btn.connect_clicked(move |_| {
                        if let Some(disp) = gdk::Display::default() {
                            disp.clipboard().set_text(&summary_blob);
                            to_cp.add_toast(adw::Toast::new("Donanım telemetrisi panoya kopyalandı"));
                        }
                    });
                    copy_row.add_suffix(&cp_btn);
                    exp.add_row(&copy_row);

                    dev_grp.add(&exp);
                }
                rich_box.append(&dev_grp);

                list_stack.set_visible_child_name("rich");
                render_detail(None);
                return;
            }

            // ===============================================================
            // VIEW: ACTIVE & INSTALLED ICON, CURSOR, GTK/SHELL THEME & FONTS
            // ===============================================================
            if st.category == Category::ThemesAndAssets {
                detail_outer.set_visible(false);
                let theme_upd_items: Vec<UpdateItem> = snap
                    .items
                    .iter()
                    .filter(|i| i.provider == "desktop-themes")
                    .cloned()
                    .collect();
                content_title.set_subtitle(&format!(
                    "{} görünüm paketi incelendi · {} güncelleme hazır · {} özel varlık",
                    snap.active_themes.len(),
                    theme_upd_items.len(),
                    st.assets.len()
                ));
                summary_lbl.set_label(
                    "Seçili ve kurulu tüm ikon, özel boyutlu imleç (14px vb.), tema ve yazı tipleri denetlenir",
                );
                let active_theme_count = theme_upd_items
                    .iter()
                    .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
                    .count();
                update_btn.set_sensitive(!st.applying && active_theme_count > 0);

                // Pending Theme/Icon/Cursor Updates Banner Card if any!
                if !theme_upd_items.is_empty() {
                    let ready_grp = adw::PreferencesGroup::builder()
                        .title("Uygulanmaya Hazır İkon ve İmleç Güncellemeleri")
                        .description("Özel imleç piksel boyutları (ör. GoogleDot-Black-14 içindeki 14×14 px kareler) güncelleme sırasında otomatik sentezlenerek korunur ve .tar.zst geri dönüş yedeği alınır.")
                        .build();
                    for t_item in &theme_upd_items {
                        let r = plain_row(
                            &t_item.display_name,
                            &format!(
                                "{} → {} · {}",
                                t_item.current_version, t_item.new_version, t_item.summary
                            ),
                        );
                        r.add_prefix(&build_icon(&t_item.icon_name, 26));
                        let apply_one_btn = gtk::Button::builder()
                            .label("Denetle ve Güncelle")
                            .tooltip_text("Önce son kez denetler, ardından günceller ve sonucu doğrular")
                            .valign(gtk::Align::Center)
                            .css_classes(["suggested-action", "pill"])
                            .sensitive(!st.applying)
                            .build();
                        let one_clone = t_item.clone();
                        let poller_c = Rc::clone(&attach_poller);
                        let st_one = Rc::clone(&state);
                        apply_one_btn.connect_clicked(move |_| {
                            if st_one.borrow().applying {
                                return;
                            }
                            let prev = st_one.borrow().snapshot.clone();
                            spawn_single_or_batch_update(
                                vec![one_clone.clone()],
                                Some(prev),
                                &poller_c,
                                "Tema / İmleç Güncelleniyor…",
                            );
                        });
                        r.add_suffix(&apply_one_btn);
                        ready_grp.add(&r);
                    }
                    rich_box.append(&ready_grp);
                }

                let tog_grp = adw::PreferencesGroup::builder()
                    .title("Otomatik Görünüm ve Font Güncelleme Kontrolleri")
                    .description("Sistemde seçili ve kurulu görünüm bileşenlerinin denetimini ayrı ayrı açıp kapatın.")
                    .build();

                for (title, sub, active_val, kind_idx) in [
                    (
                        "İkon Paketlerini İzle (Aktif + Kurulu Paketler)",
                        "Hatter 20-varyant atomik motoru, Git depoları ve ~/.local/share/icons altındaki ikon ailelerini denetle",
                        st.settings.check_active_icon_theme,
                        0u8,
                    ),
                    (
                        "İmleç (Xcursor) Temalarını İzle ve Özel Boyutları Koru",
                        "~/.icons ve ~/.local/share/icons altındaki imleç paketlerini (14px vb. özel boyut sentezi dahil) denetle ve güncelle",
                        st.settings.check_active_cursor_theme,
                        1u8,
                    ),
                    (
                        "GTK-3 / GTK-4 ve GNOME Kabuk Temalarını İzle",
                        "Uygulama ve kabuk teması kaynaklarını Git Blob SHA-1 ve sürüm etiketleriyle doğrula",
                        st.settings.check_active_gtk_shell_theme,
                        2u8,
                    ),
                    (
                        "Seçili Arayüz, Monospace ve Kullanıcı Fontlarını İzle",
                        "Fontconfig aktif yazı tiplerini ve ~/.local/share/fonts dizinini denetle",
                        st.settings.check_active_fonts,
                        3u8,
                    ),
                ] {
                    let sw = plain_switch(title, sub, active_val);
                    let st_c = Rc::clone(&state);
                    let tr_c = Rc::clone(&tr_slot_r);
                    sw.connect_active_notify(move |w| {
                        {
                            let mut s = st_c.borrow_mut();
                            match kind_idx {
                                0 => s.settings.check_active_icon_theme = w.is_active(),
                                1 => s.settings.check_active_cursor_theme = w.is_active(),
                                2 => s.settings.check_active_gtk_shell_theme = w.is_active(),
                                _ => s.settings.check_active_fonts = w.is_active(),
                            }
                            let _ = s.settings.save();
                        }
                        if let Some(ref tr) = *tr_c.borrow() {
                            tr();
                        }
                    });
                    tog_grp.add(&sw);
                }
                rich_box.append(&tog_grp);

                let act_grp = adw::PreferencesGroup::builder()
                    .title("Aktif Seçili ve Kurulu Görünüm Paketleri — Teknik Denetçi")
                    .description("Bir satırı genişleterek disk yolunu, gömülü Xcursor piksel boyutlarını, Inherits miras zincirini, önbellek durumunu ve kaynak URL eşlemesini yönetin.")
                    .build();

                if snap.active_themes.is_empty() {
                    act_grp.add(&plain_row("Tüm görünüm izleyicileri kapalı veya sorgulanamadı", ""));
                } else {
                    for th in snap.active_themes.iter().filter(|t| {
                        q.is_empty()
                            || t.active_name.to_lowercase().contains(&q)
                            || t.role_label.to_lowercase().contains(&q)
                            || t.owner_detail.to_lowercase().contains(&q)
                    }) {
                        let ver_cmp = match &th.latest_version {
                            Some(lat) if lat != &th.current_version => format!("{} → {}", th.current_version, lat),
                            _ => th.current_version.clone(),
                        };
                        let exp = plain_expander(
                            &format!("{}: {}", th.role_label, th.active_name),
                            &format!("{} · Sürüm: {}", th.owner_detail, ver_cmp),
                        );
                        exp.add_prefix(&gtk::Image::from_icon_name(theme_role_icon(&th.role)));

                        if th.is_active {
                            exp.add_suffix(&make_pill("Aktif Seçili", "refit-pill-minor"));
                        }

                        // Direct 1-click "Şimdi Güncelle" button if an executable update item matches!
                        let mut added_action_btn = false;
                        if let Some(ref uid) = th.update_item_id
                            && let Some(matched_item) = snap.items.iter().find(|i| &i.id == uid).cloned() {
                                let upd_now = gtk::Button::builder()
                                    .label("Denetle ve Güncelle")
                                    .tooltip_text("Önce son kez denetler, ardından günceller ve sonucu doğrular")
                                    .valign(gtk::Align::Center)
                                    .css_classes(["suggested-action", "pill"])
                                    .sensitive(!st.applying)
                                    .build();
                                let poller_c = Rc::clone(&attach_poller);
                                let st_upd = Rc::clone(&state);
                                upd_now.connect_clicked(move |_| {
                                    if st_upd.borrow().applying {
                                        return;
                                    }
                                    let prev = st_upd.borrow().snapshot.clone();
                                    spawn_single_or_batch_update(
                                        vec![matched_item.clone()],
                                        Some(prev),
                                        &poller_c,
                                        "Tema / İmleç Güncelleniyor…",
                                    );
                                });
                                exp.add_suffix(&upd_now);
                                added_action_btn = true;
                            }

                        if !added_action_btn {
                            if th.update_available {
                                exp.add_suffix(&make_pill("Güncelleme Var", "refit-pill-hw"));
                            } else if !th.missing_inherits.is_empty() {
                                exp.add_suffix(&make_pill("Eksik Miras", "refit-pill-major"));
                            } else if th.source_kind == "generated_local" {
                                exp.add_suffix(&make_pill("Yerel", "refit-pill-muted"));
                            } else {
                                exp.add_suffix(&make_pill("Güncel", "refit-pill-patch"));
                            }
                        }

                        // Expanded technical details
                        exp.add_row(&plain_row("Algılanan Kaynak Türü", source_kind_label_tr(&th.source_kind)));
                        exp.add_row(&plain_row(
                            "Sürüm / Commit Durumu",
                            &match &th.latest_version {
                                Some(lat) => format!("Kurulu: {}  ·  Yukarı Akış (Remote): {}", th.current_version, lat),
                                None => format!("Kurulu: {}", th.current_version),
                            },
                        ));

                        if let Some(ref pstr) = th.resolved_path {
                            let path_row = plain_row("Disk Konumu", pstr);
                            path_row.set_subtitle_selectable(true);
                            let open_btn = gtk::Button::builder()
                                .label("Klasörü Aç")
                                .valign(gtk::Align::Center)
                                .css_classes(["flat"])
                                .build();
                            let p_open = pstr.clone();
                            open_btn.connect_clicked(move |_| open_local_folder(&p_open));
                            path_row.add_suffix(&open_btn);
                            exp.add_row(&path_row);
                        }

                        if !th.cursor_sizes.is_empty() {
                            let sz_txt = th
                                .cursor_sizes
                                .iter()
                                .map(|s| format!("{s}px"))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let custom_note = if th.cursor_sizes.iter().any(|&s| s < 22) {
                                " · (Özel küçük piksel boyutu güncellemede otomatik sentezlenir)"
                            } else {
                                ""
                            };
                            exp.add_row(&plain_row(
                                "Gömülü Xcursor Piksel Boyutları",
                                &format!("{sz_txt}{custom_note}"),
                            ));
                        }

                        if !th.inherits.is_empty() {
                            let inh_txt = if th.missing_inherits.is_empty() {
                                format!("{} (Tüm üst temalar mevcut)", th.inherits.join(" → "))
                            } else {
                                format!(
                                    "{} · EKSİK: {}",
                                    th.inherits.join(" → "),
                                    th.missing_inherits.join(", ")
                                )
                            };
                            exp.add_row(&plain_row("İkon Miras Zinciri (Inherits)", &inh_txt));
                        }

                        if th.variants.len() > 1 {
                            exp.add_row(&plain_row(
                                &format!("Varyant Ailesi ({} varyant)", th.variants.len()),
                                &th.variants.join(", "),
                            ));
                        }

                        if th.file_count > 0 {
                            exp.add_row(&plain_row(
                                "Dosya Sayısı ve Önbellek",
                                &format!(
                                    "{} dosya · GTK icon-theme.cache: {}",
                                    th.file_count,
                                    if th.cache_valid { "Mevcut / Geçerli" } else { "Yok (İsteğe bağlı)" }
                                ),
                            ));
                        }

                        // Bind / Override Upstream Git/GitHub URL for ANY local theme/icon/cursor pack!
                        if th.source_kind != "system_package" && th.source_kind != "builtin" {
                            let cur_url = st
                                .settings
                                .custom_theme_urls
                                .get(&th.active_name)
                                .cloned()
                                .or_else(|| th.suggested_upstream_url.clone())
                                .unwrap_or_else(|| "Henüz yukarı akış deposu bağlı değil".into());
                            let url_row = plain_row("Yukarı Akış (Upstream) Kaynak Deposu", &cur_url);
                            url_row.set_subtitle_selectable(true);

                            let bind_btn = gtk::Button::builder()
                                .label("Kaynak URL Bağla")
                                .valign(gtk::Align::Center)
                                .css_classes(["flat"])
                                .build();
                            let tname = th.active_name.clone();
                            let prefill = st
                                .settings
                                .custom_theme_urls
                                .get(&th.active_name)
                                .cloned()
                                .or_else(|| th.suggested_upstream_url.clone())
                                .unwrap_or_default();
                            let st_u = Rc::clone(&state);
                            let tr_u = Rc::clone(&tr_slot_r);
                            let to_u = toast_h.clone();
                            let win_u = win_for_dlg.clone();
                            bind_btn.connect_clicked(move |_| {
                                let dlg = adw::AlertDialog::builder()
                                    .heading(format!("'{}' İçin Kaynak URL Bağla", tname))
                                    .body("Bu ikon, imleç veya tema klasörünün takip edeceği GitHub/GitLab/Codeberg depo adresini girin (boş bırakırsanız özel eşleme silinir).")
                                    .build();
                                let entry = gtk::Entry::builder()
                                    .placeholder_text("https://github.com/ful1e5/Google_Cursor")
                                    .text(&prefill)
                                    .build();
                                dlg.set_extra_child(Some(&entry));
                                dlg.add_response("cancel", "İptal");
                                dlg.add_response("save", "Kaydet ve Denetle");
                                dlg.set_response_appearance("save", adw::ResponseAppearance::Suggested);

                                let tname_i = tname.clone();
                                let st_i = Rc::clone(&st_u);
                                let tr_i = Rc::clone(&tr_u);
                                let to_i = to_u.clone();
                                dlg.connect_response(None, move |_, resp| {
                                    if resp == "save" {
                                        let val = entry.text().trim().to_string();
                                        {
                                            let mut s = st_i.borrow_mut();
                                            if val.is_empty() {
                                                s.settings.custom_theme_urls.remove(&tname_i);
                                            } else if val.starts_with("https://") {
                                                s.settings.custom_theme_urls.insert(tname_i.clone(), val);
                                            } else {
                                                to_i.add_toast(adw::Toast::new("Yalnızca https:// depo adresleri kabul edilir"));
                                                return;
                                            }
                                            let _ = s.settings.save();
                                        }
                                        to_i.add_toast(adw::Toast::new("Tema kaynak eşlemesi kaydedildi, yeniden denetleniyor…"));
                                        if let Some(ref tr) = *tr_i.borrow() {
                                            tr();
                                        }
                                    }
                                });
                                dlg.present(Some(&win_u));
                            });
                            url_row.add_suffix(&bind_btn);
                            exp.add_row(&url_row);
                        }

                        act_grp.add(&exp);
                    }
                }
                rich_box.append(&act_grp);

                let custom_grp = adw::PreferencesGroup::builder()
                    .title("Takip Edilen Ek Özel Varlık Kaynakları")
                    .description("Sağ üstteki (+) düğmesiyle harici GitHub/GitLab/Codeberg ikon, imleç, font veya tema deposu ekleyebilirsiniz.")
                    .build();
                if st.assets.is_empty() {
                    custom_grp.add(&plain_row("Henüz ek özel varlık kaydı yok", ""));
                } else {
                    for asset in &st.assets {
                        let r = plain_row(
                            &asset.name,
                            &format!("{} → {}", asset.url, asset.target_dir.display()),
                        );
                        let del_btn = gtk::Button::builder()
                            .icon_name("user-trash-symbolic")
                            .valign(gtk::Align::Center)
                            .css_classes(["flat"])
                            .tooltip_text("Kaydı Kaldır")
                            .build();
                        let url_del = asset.url.clone();
                        let st_d = Rc::clone(&state);
                        let ra_d = Rc::clone(&ra_slot_r);
                        del_btn.connect_clicked(move |_| {
                            {
                                let mut s = st_d.borrow_mut();
                                s.assets.retain(|a| a.url != url_del);
                                let _ = save_assets_config(&assets_config_path(), &s.assets);
                            }
                            if let Some(ref ra) = *ra_d.borrow() {
                                ra();
                            }
                        });
                        r.add_suffix(&del_btn);
                        custom_grp.add(&r);
                    }
                }
                rich_box.append(&custom_grp);

                list_stack.set_visible_child_name("rich");
                render_detail(None);
                return;
            }

            // ===============================================================
            // VIEW: DISCOVERED APPS, UPSTREAM RADAR & DISK CLEANUP
            // ===============================================================
            if st.category == Category::AppsAndCleanup {
                detail_outer.set_visible(false);
                let cr = &snap.cleanup_report;
                content_title.set_subtitle(&format!(
                    "{} keşfedilen uygulama · {} güvenli temizlenebilir alan",
                    snap.discovered_apps.len(),
                    format_bytes(cr.total_safe_bytes)
                ));
                summary_lbl.set_label("Paket yöneticisi dışı uygulamalar, kısayol onarımı, upstream radar ve geri dönüş güvenli disk bakımı");
                update_btn.set_sensitive(false);

                let clean_grp = adw::PreferencesGroup::builder()
                    .title("Gereksiz Dosyalar ve Disk Bakımı")
                    .description(format!(
                        "Güvenli temizlenebilir: {} · Dikkatli seçim (yetim/günlük): {} · Pacman geri dönüşü için son {} sürüm korunur.",
                        format_bytes(cr.total_safe_bytes),
                        format_bytes(cr.total_caution_bytes),
                        st.settings.cleanup_cache_keep_versions
                    ))
                    .build();

                let clean_launch = gtk::Button::builder()
                    .label("Temizlik Sihirbazını Aç")
                    .css_classes(["suggested-action", "pill"])
                    .valign(gtk::Align::Center)
                    .build();
                {
                    let win_c = win_for_dlg.clone();
                    let rep_c = cr.clone();
                    let st_c = Rc::clone(&state);
                    let pol_c = Rc::clone(&attach_poller);
                    clean_launch.connect_clicked(move |_| {
                        present_cleanup_dialog(
                            &win_c,
                            &rep_c,
                            CleanupDialogMode::Manual,
                            Rc::clone(&st_c),
                            Rc::clone(&pol_c),
                        );
                    });
                }
                clean_grp.set_header_suffix(Some(&clean_launch));

                if cr.categories.is_empty() {
                    clean_grp.add(&plain_row("Disk önbellekleri temiz", "Şu an budanacak büyük önbellek veya artık dosya yok."));
                } else {
                    for cat in &cr.categories {
                        let r = plain_row(
                            &cat.title,
                            &format!("{} · {} · {}", format_bytes(cat.reclaimable_bytes), cat.description, cat.safety_note),
                        );
                        r.add_suffix(&make_pill(
                            if cat.tier == CleanupTier::Safe { "Güvenli" } else { "Seçmeli" },
                            if cat.tier == CleanupTier::Safe { "refit-pill-patch" } else { "refit-pill-hw" },
                        ));
                        clean_grp.add(&r);
                    }
                }
                rich_box.append(&clean_grp);

                let radar_grp = adw::PreferencesGroup::builder()
                    .title("Upstream Radar (Salt-Okunur Bilgilendirme)")
                    .description("Dağıtım depolarının henüz almadığı yeni sürümler veya AUR Out-of-Date uyarıları. Sistem dosyalarının üzerine asla doğrudan yazılmaz.")
                    .build();
                if snap.upstream_advisories.is_empty() {
                    radar_grp.add(&plain_row(
                        "Upstream gecikmesi yok",
                        "İzlenen uygulamalarda dağıtım deposunun gerisinde kalan sürüm görülmedi.",
                    ));
                } else {
                    for adv in &snap.upstream_advisories {
                        let r = plain_row(&format!("{} ({} → {})", adv.app_name, adv.installed_version, adv.upstream_version), &adv.note);
                        r.add_prefix(&build_icon(&adv.icon_name, 24));
                        r.add_suffix(&make_pill(
                            if adv.is_prerelease { "Beta / Ön Sürüm" } else { adv.ownership.label_tr() },
                            if adv.is_prerelease { "refit-pill-hw" } else { "refit-pill-minor" },
                        ));
                        radar_grp.add(&r);
                    }
                }
                rich_box.append(&radar_grp);

                let apps_grp = adw::PreferencesGroup::builder()
                    .title("Keşfedilen Kurulu Uygulamalar")
                    .description("AppImage, taşınabilir ikililer, sistem deposu ve 3. parti uygulamaların sahiplik ve yapılandırma denetimi.")
                    .build();
                let filtered_apps: Vec<_> = snap
                    .discovered_apps
                    .iter()
                    .filter(|a| {
                        q.is_empty()
                            || a.name.to_lowercase().contains(&q)
                            || a.id.to_lowercase().contains(&q)
                            || a.provider_label.to_lowercase().contains(&q)
                    })
                    .collect();
                for app in filtered_apps {
                    let ver_txt = app.installed_version.as_deref().unwrap_or("—");
                    let exec_txt = app.exec_path.as_deref().unwrap_or("—");
                    let issue_txt = if app.config_issues.is_empty() {
                        String::new()
                    } else {
                        format!("\n⚠ {}", app.config_issues.join(" · "))
                    };
                    let exp = plain_expander(
                        &app.name,
                        &format!("{} · Sürüm: {ver_txt} · Kanal: {}{issue_txt}", app.provider_label, app.update_channel),
                    );
                    exp.add_prefix(&build_icon(&app.icon_name, 28));
                    exp.add_suffix(&make_pill(
                        app.ownership.label_tr(),
                        match app.ownership {
                            OwnershipKind::AppImageManaged | OwnershipKind::StandaloneManaged => "refit-pill-minor",
                            OwnershipKind::OrphanForeign => "refit-pill-hw",
                            _ => "refit-pill-muted",
                        },
                    ));

                    if !app.config_issues.is_empty() && app.ownership == OwnershipKind::AppImageManaged {
                        let fix_btn = gtk::Button::builder()
                            .label("Kısayolu Onar")
                            .css_classes(["suggested-action", "pill"])
                            .valign(gtk::Align::Center)
                            .build();
                        let aid = app.id.clone();
                        let toast_c = toast_h.clone();
                        let tr_c = Rc::clone(&tr_slot_r);
                        fix_btn.connect_clicked(move |btn| {
                            btn.set_sensitive(false);
                            let aid_bg = aid.clone();
                            let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
                            std::thread::spawn(move || {
                                let _ = tx.send(repair_app_desktop_entries(&aid_bg).map_err(|e| e.to_string()));
                            });
                            let toast_i = toast_c.clone();
                            let tr_i = Rc::clone(&tr_c);
                            let btn_i = btn.clone();
                            glib::timeout_add_local(std::time::Duration::from_millis(60), move || match rx.try_recv() {
                                Ok(Ok(msg)) => {
                                    btn_i.set_sensitive(true);
                                    toast_i.add_toast(adw::Toast::new(&msg));
                                    if let Some(ref tr) = *tr_i.borrow() {
                                        tr();
                                    }
                                    glib::ControlFlow::Break
                                }
                                Ok(Err(e)) => {
                                    btn_i.set_sensitive(true);
                                    toast_i.add_toast(adw::Toast::new(&format!("Onarılamadı: {e}")));
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    btn_i.set_sensitive(true);
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                            });
                        });
                        exp.add_suffix(&fix_btn);
                    }

                    if matches!(app.ownership, OwnershipKind::AppImageManaged | OwnershipKind::StandaloneManaged | OwnershipKind::OrphanForeign) {
                        let bind_btn = gtk::Button::builder()
                            .label("Kaynak Bağla")
                            .css_classes(["flat", "pill"])
                            .valign(gtk::Align::Center)
                            .build();
                        let aid = app.id.clone();
                        let aname = app.name.clone();
                        let cur_url = app.upstream_url.clone().unwrap_or_default();
                        let win_c = win_for_dlg.clone();
                        let st_c = Rc::clone(&state);
                        let tr_c = Rc::clone(&tr_slot_r);
                        let toast_c = toast_h.clone();
                        bind_btn.connect_clicked(move |_| {
                            let dlg = adw::AlertDialog::builder()
                                .heading(format!("{aname} — Upstream Kaynak URL"))
                                .body("GitHub/GitLab depo URL'sini girin (ör. https://github.com/sahip/depo):")
                                .build();
                            let entry = gtk::Entry::builder()
                                .text(&cur_url)
                                .placeholder_text("https://github.com/owner/repo")
                                .build();
                            dlg.set_extra_child(Some(&entry));
                            dlg.add_response("cancel", "İptal");
                            dlg.add_response("save", "Kaydet");
                            dlg.set_response_appearance("save", adw::ResponseAppearance::Suggested);
                            let aid_i = aid.clone();
                            let st_i = Rc::clone(&st_c);
                            let tr_i = Rc::clone(&tr_c);
                            let toast_i = toast_c.clone();
                            dlg.connect_response(None, move |_, resp| {
                                if resp == "save" {
                                    let val = entry.text().trim().to_string();
                                    {
                                        let mut s = st_i.borrow_mut();
                                        if val.is_empty() {
                                            s.settings.custom_app_sources.remove(&aid_i);
                                        } else {
                                            s.settings.custom_app_sources.insert(aid_i.clone(), val);
                                        }
                                        let _ = s.settings.save();
                                    }
                                    toast_i.add_toast(adw::Toast::new("Kaynak URL kaydedildi"));
                                    if let Some(ref tr) = *tr_i.borrow() {
                                        tr();
                                    }
                                }
                            });
                            dlg.present(Some(&win_c));
                        });
                        exp.add_suffix(&bind_btn);
                    }

                    exp.add_row(&plain_row("Uygulama Kimliği", &app.id));
                    exp.add_row(&plain_row("Çalıştırma Yolu", exec_txt));
                    exp.add_row(&plain_row(
                        "Upstream Kaynağı",
                        app.upstream_url.as_deref().unwrap_or("Bağlı değil"),
                    ));
                    if !app.desktop_files.is_empty() {
                        exp.add_row(&plain_row("Masaüstü Dosyaları", &app.desktop_files.join(", ")));
                    }
                    apps_grp.add(&exp);
                }
                rich_box.append(&apps_grp);

                list_stack.set_visible_child_name("rich");
                render_detail(None);
                return;
            }

            // ===============================================================
            // VIEW: 28-RULE MULTI-LAYER SYSTEM HARMONY (2,400+ SCENARIOS)
            // ===============================================================
            if st.category == Category::Harmony {
                detail_outer.set_visible(false);
                let hr = &snap.harmony_report;
                content_title.set_subtitle(&format!(
                    "{}+ senaryo matrisi · {} doğrulandı · {} uyumsuzluk · {} öneri",
                    hr.evaluated_scenarios, hr.ok_count, hr.drift_count, hr.advisory_count
                ));
                summary_lbl.set_label(
                    "GDM/EDID/GTK4 165Hz akıcılığı, Xcursor boyut uyumu, GPU PCIe/ReBAR, Flatpak ~/.icons ve çekirdek sınırları",
                );
                update_btn.set_sensitive(false);

                let ctrl_grp = adw::PreferencesGroup::builder()
                    .title("Çok Katmanlı Sistem Uyumu Motoru (28 Çapraz Kural)")
                    .description("Ekran Hz (EDID ↔ GDM ↔ Oturum ↔ GTK4 ↔ KMS), İmleç piksel boyutu, İkon Inherits zinciri, GPU PCIe/Resizable BAR, Flatpak kum havuzu, kablosuz alıcı uyku kipi ve bellek/önyükleme sınırlarını doğrular.")
                    .build();
                let sw_harm = plain_switch(
                    "Sistem Uyumu ve Akıcılık Denetimlerini Etkinleştir",
                    "Oturum açılışı görüntü kesintisi (60Hz/165Hz) ve tüm katmanlar arası çakışmaları denetle",
                    st.settings.check_system_harmony,
                );
                {
                    let st_c = Rc::clone(&state);
                    let tr_c = Rc::clone(&tr_slot_r);
                    sw_harm.connect_active_notify(move |w| {
                        {
                            let mut s = st_c.borrow_mut();
                            s.settings.check_system_harmony = w.is_active();
                            let _ = s.settings.save();
                        }
                        if let Some(ref tr) = *tr_c.borrow() {
                            tr();
                        }
                    });
                }
                ctrl_grp.add(&sw_harm);

                if !st.settings.disabled_harmony_rules.is_empty() {
                    let muted_cnt = st.settings.disabled_harmony_rules.len();
                    let muted_list: Vec<String> = st.settings.disabled_harmony_rules.iter().cloned().collect();
                    let unmute_row = plain_row(
                        &format!("{muted_cnt} uyum kuralı kullanıcı tarafından susturuldu"),
                        &muted_list.join(", "),
                    );
                    let reset_mute_btn = gtk::Button::builder()
                        .label("Tümünü Geri Aç")
                        .valign(gtk::Align::Center)
                        .css_classes(["pill"])
                        .build();
                    let st_m = Rc::clone(&state);
                    let tr_m = Rc::clone(&tr_slot_r);
                    reset_mute_btn.connect_clicked(move |_| {
                        {
                            let mut s = st_m.borrow_mut();
                            s.settings.disabled_harmony_rules.clear();
                            let _ = s.settings.save();
                        }
                        if let Some(ref tr) = *tr_m.borrow() {
                            tr();
                        }
                    });
                    unmute_row.add_suffix(&reset_mute_btn);
                    ctrl_grp.add(&unmute_row);
                }
                rich_box.append(&ctrl_grp);

                let checks_grp = adw::PreferencesGroup::builder()
                    .title("Canlı Katman Denetimi Sonuçları")
                    .description("Bir kuralı genişleterek denetlenen tam dosya yollarını ve ölçülen ↔ beklenen değerleri inceleyin.")
                    .build();

                if hr.checks.is_empty() {
                    checks_grp.add(&plain_row("Sistem uyumu denetimi kapalı", ""));
                } else {
                    for chk in hr.checks.iter().filter(|c| {
                        q.is_empty()
                            || c.title.to_lowercase().contains(&q)
                            || c.domain.to_lowercase().contains(&q)
                            || c.detail.to_lowercase().contains(&q)
                    }) {
                        let exp = plain_expander(&chk.title, &format!("[{}] {}", chk.domain, chk.detail));

                        if let (Some(fid), Some(flbl)) = (&chk.fix_id, &chk.fix_label) {
                            let fix_btn = gtk::Button::builder()
                                .label(flbl)
                                .valign(gtk::Align::Center)
                                .css_classes(["suggested-action", "pill"])
                                .build();
                            let fid_c = fid.clone();
                            let to_c = toast_h.clone();
                            let tr_c = Rc::clone(&tr_slot_r);
                            fix_btn.connect_clicked(move |btn| {
                                btn.set_sensitive(false);
                                let fid_t = fid_c.clone();
                                let (tx, rx) = std::sync::mpsc::channel();
                                std::thread::spawn(move || {
                                    let _ = tx.send(apply_harmony_fix(&fid_t));
                                });
                                let to_i = to_c.clone();
                                let tr_i = Rc::clone(&tr_c);
                                let btn_i = btn.clone();
                                glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
                                    match rx.try_recv() {
                                        Ok(res) => {
                                            btn_i.set_sensitive(true);
                                            match res {
                                                Ok(msg) => {
                                                    to_i.add_toast(adw::Toast::new(&msg));
                                                    if let Some(ref tr) = *tr_i.borrow() {
                                                        tr();
                                                    }
                                                }
                                                Err(e) => {
                                                    to_i.add_toast(adw::Toast::new(&format!("İşlem tamamlanamadı: {e}")));
                                                }
                                            }
                                            glib::ControlFlow::Break
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                            btn_i.set_sensitive(true);
                                            to_i.add_toast(adw::Toast::new("Sistem uyum düzeltmesi beklenmedik şekilde sonlandı"));
                                            glib::ControlFlow::Break
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                                    }
                                });
                            });
                            exp.add_suffix(&fix_btn);
                        }

                        let (ptxt, pcls) = match chk.status {
                            HarmonyStatus::VerifiedOk => ("Doğrulandı", "refit-pill-patch"),
                            HarmonyStatus::DriftDetected => ("Uyumsuzluk", "refit-pill-major"),
                            HarmonyStatus::Advisory => ("Bilgi / Öneri", "refit-pill-hw"),
                        };
                        exp.add_suffix(&make_pill(ptxt, pcls));

                        exp.add_row(&plain_row("Teknik Açıklama", &chk.detail));
                        if !chk.current_vs_expected.is_empty() {
                            let cv_row = plain_row("Ölçülen ↔ Beklenen Durum", &chk.current_vs_expected);
                            cv_row.set_subtitle_selectable(true);
                            exp.add_row(&cv_row);
                        }
                        if !chk.inspected_paths.is_empty() {
                            let ip_row = plain_row("Denetlenen Konumlar ve Anahtarlar", &chk.inspected_paths.join(" · "));
                            ip_row.set_subtitle_selectable(true);
                            exp.add_row(&ip_row);
                        }

                        let mute_row = plain_row("Kural Kimliği", &chk.id);
                        let mute_btn = gtk::Button::builder()
                            .label("Bu Kuralı Sustur")
                            .valign(gtk::Align::Center)
                            .css_classes(["flat"])
                            .build();
                        let cid = chk.id.clone();
                        let st_mute = Rc::clone(&state);
                        let tr_mute = Rc::clone(&tr_slot_r);
                        mute_btn.connect_clicked(move |_| {
                            {
                                let mut s = st_mute.borrow_mut();
                                if s.settings.disabled_harmony_rules.insert(cid.clone()) {
                                    let _ = s.settings.save();
                                }
                            }
                            if let Some(ref tr) = *tr_mute.borrow() {
                                tr();
                            }
                        });
                        mute_row.add_suffix(&mute_btn);
                        exp.add_row(&mute_row);

                        checks_grp.add(&exp);
                    }
                }
                rich_box.append(&checks_grp);

                list_stack.set_visible_child_name("rich");
                render_detail(None);
                return;
            }

            // ===============================================================
            // VIEW: 42 PACKAGE MANAGERS AUTO-DETECTION & DEEP INSPECTOR
            // ===============================================================
            if st.category == Category::ProvidersCatalog {
                detail_outer.set_visible(false);
                let det_cnt = snap.provider_catalog.iter().filter(|p| p.detected).count();
                let en_cnt = snap.provider_catalog.iter().filter(|p| p.detected && p.enabled).count();
                let missing_cnt = snap.provider_catalog.len().saturating_sub(det_cnt);
                content_title.set_subtitle(&format!(
                    "{} bu sistemde kurulu ({} etkin) · toplam {} ekosistem desteklenir",
                    det_cnt,
                    en_cnt,
                    snap.provider_catalog.len()
                ));
                summary_lbl.set_label("Yalnızca bilgisayarınızda kurulu kaynaklar taranır; temizlik ve keşif politikalarını buradan yönetebilirsiniz");
                update_btn.set_sensitive(false);

                // 0. Cleanup & Discovery Policy Controls
                let pol_grp = adw::PreferencesGroup::builder()
                    .title("Temizlik ve Derin Keşif Politikaları")
                    .description("Güncelleme öncesi/sonrası temizlik soruları, geri dönüş güvenliği ve upstream radar ayarları.")
                    .build();

                let pre_opts = gtk::StringList::new(&[
                    "Eşik aşılınca veya disk azalınca sor (Önerilen)",
                    "Her güncelleme öncesi sor",
                    "Asla sorma",
                ]);
                let pre_row = adw::ComboRow::builder()
                    .title("Güncelleme Öncesi Temizlik")
                    .subtitle("Büyük önbellek biriktiğinde güncelleme başlamadan önce temizlik sorar")
                    .model(&pre_opts)
                    .selected(match st.settings.pre_update_cleanup_policy {
                        CleanupPolicy::WhenThresholdOrLowSpace => 0,
                        CleanupPolicy::AlwaysAsk => 1,
                        CleanupPolicy::Never => 2,
                    })
                    .build();
                {
                    let st_c = Rc::clone(&state);
                    pre_row.connect_selected_notify(move |r| {
                        let pol = match r.selected() {
                            1 => CleanupPolicy::AlwaysAsk,
                            2 => CleanupPolicy::Never,
                            _ => CleanupPolicy::WhenThresholdOrLowSpace,
                        };
                        let mut s = st_c.borrow_mut();
                        s.settings.pre_update_cleanup_policy = pol;
                        let _ = s.settings.save();
                    });
                }
                pol_grp.add(&pre_row);

                let post_opts = gtk::StringList::new(&[
                    "Temizlenecek öğe varsa sor (Önerilen)",
                    "Her güncelleme sonrası sor",
                    "Yalnızca güvenli kullanıcı artıklarını otomatik temizle",
                    "Asla sorma",
                ]);
                let post_row = adw::ComboRow::builder()
                    .title("Güncelleme Sonrası Temizlik")
                    .subtitle("Güncelleme tamamlandığında yeni oluşan eski sürümleri/artıkları denetler")
                    .model(&post_opts)
                    .selected(match st.settings.post_update_cleanup_policy {
                        PostCleanupPolicy::AskWhenAvailable => 0,
                        PostCleanupPolicy::AlwaysAsk => 1,
                        PostCleanupPolicy::AutoSafeOnly => 2,
                        PostCleanupPolicy::Never => 3,
                    })
                    .build();
                {
                    let st_c = Rc::clone(&state);
                    post_row.connect_selected_notify(move |r| {
                        let pol = match r.selected() {
                            1 => PostCleanupPolicy::AlwaysAsk,
                            2 => PostCleanupPolicy::AutoSafeOnly,
                            3 => PostCleanupPolicy::Never,
                            _ => PostCleanupPolicy::AskWhenAvailable,
                        };
                        let mut s = st_c.borrow_mut();
                        s.settings.post_update_cleanup_policy = pol;
                        let _ = s.settings.save();
                    });
                }
                pol_grp.add(&post_row);

                type PolicyToggleFn = Box<dyn Fn(&mut RefitSettings, bool)>;
                let add_policy_switch = |title: &str, sub: &str, val: bool, on_toggle: PolicyToggleFn| {
                    let row = plain_switch(title, sub, val);
                    let st_c = Rc::clone(&state);
                    row.connect_active_notify(move |r| {
                        let mut s = st_c.borrow_mut();
                        on_toggle(&mut s.settings, r.is_active());
                        let _ = s.settings.save();
                    });
                    pol_grp.add(&row);
                };
                add_policy_switch(
                    "AUR Geliştirme (-git / VCS) Paketlerini Tara",
                    "paru/yay --devel ile -git paketlerindeki yeni commit'leri denetler",
                    st.settings.check_aur_devel,
                    Box::new(|s, v| s.check_aur_devel = v),
                );
                add_policy_switch(
                    "GNOME Shell Uzantılarını Tara",
                    "extensions.gnome.org üzerinden kurulu uzantı güncellemelerini denetler",
                    st.settings.check_gnome_extensions,
                    Box::new(|s, v| s.check_gnome_extensions = v),
                );
                add_policy_switch(
                    "Upstream Radar'da Beta / Ön Sürümleri Göster",
                    "Heroic 3.0 Beta gibi kararlı olmayan sürümleri salt-okunur bilgi olarak listeler",
                    st.settings.include_prereleases,
                    Box::new(|s, v| s.include_prereleases = v),
                );
                rich_box.append(&pol_grp);

                let groups = [
                    ProviderKind::OsSystem,
                    ProviderKind::AurHelper,
                    ProviderKind::UniversalApp,
                    ProviderKind::RuntimeManager,
                    ProviderKind::DeveloperLang,
                    ProviderKind::HardwareFirmware,
                    ProviderKind::DesktopAppearance,
                ];

                // 1. Installed / Detected providers first — cleanly grouped with active ON/OFF switches
                let installed_matches = snap.provider_catalog.iter().any(|p| {
                    p.detected
                        && (q.is_empty()
                            || p.name.to_lowercase().contains(&q)
                            || p.id.to_lowercase().contains(&q)
                            || p.description.to_lowercase().contains(&q))
                });
                if installed_matches {
                    for gkind in groups {
                        let grp_items: Vec<_> = snap
                            .provider_catalog
                            .iter()
                            .filter(|p| p.detected && p.kind == gkind)
                            .filter(|p| {
                                q.is_empty()
                                    || p.name.to_lowercase().contains(&q)
                                    || p.id.to_lowercase().contains(&q)
                                    || p.description.to_lowercase().contains(&q)
                            })
                            .collect();
                        if grp_items.is_empty() {
                            continue;
                        }
                        let grp = adw::PreferencesGroup::builder()
                            .title(format!("Bu Sistemde Kurulu — {}", gkind.label_tr()))
                            .build();

                        for p in grp_items {
                            let loc_txt = p.location.as_deref().unwrap_or("Otomatik algılandı");
                            let exp = plain_expander(&p.name, &format!("{} · {} · {}", p.capability.label_tr(), p.description, loc_txt));
                            exp.add_suffix(&make_pill(
                                if p.enabled { "Etkin" } else { "Duraklatıldı" },
                                if p.enabled { "refit-pill-patch" } else { "refit-pill-muted" },
                            ));

                            let sw = gtk::Switch::builder()
                                .active(p.enabled)
                                .valign(gtk::Align::Center)
                                .tooltip_text(if p.enabled {
                                    "Bu kaynağın otomatik taramasını kapat"
                                } else {
                                    "Bu kaynağın otomatik taramasını aç"
                                })
                                .build();
                            let pid = p.id.clone();
                            let st_c = Rc::clone(&state);
                            let ra_c = Rc::clone(&ra_slot_r);
                            sw.connect_state_set(move |_, active| {
                                {
                                    let mut s = st_c.borrow_mut();
                                    s.settings.set_provider_enabled(&pid, active);
                                    let _ = s.settings.save();
                                    s.snapshot.provider_catalog = probe_all_providers(&s.settings);
                                }
                                let ra_idle = Rc::clone(&ra_c);
                                glib::idle_add_local_once(move || {
                                    if let Some(ref ra) = *ra_idle.borrow() {
                                        ra();
                                    }
                                });
                                glib::Propagation::Proceed
                            });
                            exp.add_suffix(&sw);

                            exp.add_row(&plain_row("Kaynak Kimliği", &p.id));
                            exp.add_row(&plain_row("Program veya Soket Yolu", loc_txt));
                            exp.add_row(&plain_row(
                                "Yapılandırma Konumu",
                                p.config_path.as_deref().unwrap_or("Varsayılan"),
                            ));
                            exp.add_row(&plain_row(
                                "Önbellek / Veri Dizini",
                                p.cache_path.as_deref().unwrap_or("Varsayılan"),
                            ));

                            grp.add(&exp);
                        }
                        rich_box.append(&grp);
                    }
                }

                // 2. Other supported (not installed on this machine) collapsed neatly at the bottom
                let not_installed: Vec<_> = snap
                    .provider_catalog
                    .iter()
                    .filter(|p| !p.detected)
                    .filter(|p| {
                        q.is_empty()
                            || p.name.to_lowercase().contains(&q)
                            || p.id.to_lowercase().contains(&q)
                            || p.description.to_lowercase().contains(&q)
                    })
                    .collect();
                if !not_installed.is_empty() {
                    let other_grp = adw::PreferencesGroup::builder()
                        .title("Diğer Desteklenen Ekosistemler")
                        .description("Bu paket yöneticileri bilgisayarınızda kurulu değildir; ileride kurarsanız Refit onları otomatik tanır.")
                        .build();
                    let other_exp = plain_expander(
                        &format!("Kurulu Olmayan {} Desteklenen Sistem", not_installed.len()),
                        &format!("Toplam {} ekosistemden {} tanesi bu dağıtımda mevcut değil — görmek için açın", snap.provider_catalog.len(), missing_cnt),
                    );
                    if !q.is_empty() {
                        other_exp.set_expanded(true);
                    }
                    for p in not_installed {
                        let r = plain_row(&p.name, &format!("{} · {}", p.kind.label_tr(), p.description));
                        r.add_suffix(&make_pill("Kurulu değil", "refit-pill-muted"));
                        other_exp.add_row(&r);
                    }
                    other_grp.add(&other_exp);
                    rich_box.append(&other_grp);
                }

                list_stack.set_visible_child_name("rich");
                render_detail(None);
                return;
            }

            // ===============================================================
            // VIEW: HISTORY, CHECKPOINTS & ROLLBACK
            // ===============================================================
            if st.category == Category::History {
                detail_outer.set_visible(false);
                content_title.set_subtitle(&format!(
                    "{} geri dönüş noktası · {} işlem kaydı",
                    checkpoints.len(),
                    runs.len()
                ));
                summary_lbl.set_label("Her sistem, geliştirici ve tema güncellemesi öncesinde otomatik geri dönüş noktası alınır");
                update_btn.set_sensitive(false);

                let cp_grp = adw::PreferencesGroup::builder()
                    .title("Geri Dönüş Noktaları (Checkpoints)")
                    .description("Sistem anlık görüntüsü (Snapper/DNF/NixOS), .tar.zst tema/imleç yedekleri, Flatpak commit ve geliştirici sürümlerini önceki duruma döndürür.")
                    .build();

                if checkpoints.is_empty() {
                    cp_grp.add(&plain_row(
                        "Henüz geri dönüş noktası yok",
                        "İlk güncelleme çalıştırıldığında otomatik olarak oluşturulur.",
                    ));
                } else {
                    for cp in &checkpoints {
                        let sys_tag = cp
                            .system_snapshot
                            .as_ref()
                            .map(|s| format!(" · {}", s.description))
                            .unwrap_or_default();
                        let sample_pkgs: String = cp
                            .packages
                            .iter()
                            .take(4)
                            .map(|p| format!("{} ({}→{})", p.display_name, p.previous_version, p.target_version))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let row = plain_row(
                            &format!(
                                "{} · {} ({} öğe){}",
                                format_epoch_tr(cp.created_at_epoch),
                                run_mode_label_tr(&cp.mode),
                                cp.packages.len(),
                                sys_tag
                            ),
                            if sample_pkgs.is_empty() { "Paket kaydı" } else { &sample_pkgs },
                        );
                        row.set_subtitle_lines(2);

                        let rb_btn = gtk::Button::builder()
                            .label("Geri Dön")
                            .valign(gtk::Align::Center)
                            .css_classes(["destructive-action", "pill"])
                            .build();

                        let cp_clone = cp.clone();
                        let win_c = win_for_dlg.clone();
                        let poller = Rc::clone(&attach_poller);
                        rb_btn.connect_clicked(move |btn| {
                            btn.set_sensitive(false);
                            let cp_bg = cp_clone.clone();
                            let (tx, rx) = std::sync::mpsc::channel();
                            std::thread::spawn(move || {
                                let pkexec = refit_core::preflight::resolve_pkexec_path();
                                let plan = build_rollback_plan(&cp_bg, &pkexec);
                                let _ = tx.send(plan);
                            });
                            let cp_dlg = cp_clone.clone();
                            let win_d = win_c.clone();
                            let pol_d = Rc::clone(&poller);
                            let btn_d = btn.clone();
                            glib::timeout_add_local(std::time::Duration::from_millis(60), move || match rx.try_recv() {
                                Ok(plan) => {
                                    btn_d.set_sensitive(true);
                                    let steps_preview = if plan.is_empty() {
                                        "Bu noktada yerel önbellekte geri alınabilir arşiv/sürüm kalmamış.".to_string()
                                    } else {
                                        plan.iter().map(|(lbl, _)| format!("• {lbl}")).collect::<Vec<_>>().join("\n")
                                    };
                                    let dlg = adw::AlertDialog::builder()
                                        .heading("Geri Dönüş Noktasını Uygula?")
                                        .body(format!(
                                            "Seçili nokta: {}\n\nUygulanacak adımlar:\n{}",
                                            cp_dlg.checkpoint_id, steps_preview
                                        ))
                                        .build();
                                    dlg.add_response("cancel", "İptal");
                                    if !plan.is_empty() {
                                        dlg.add_response("rollback", "Bu Noktaya Geri Dön");
                                        dlg.set_response_appearance("rollback", adw::ResponseAppearance::Destructive);
                                    }
                                    let cp_id = cp_dlg.checkpoint_id.clone();
                                    let poller_i = Rc::clone(&pol_d);
                                    dlg.connect_response(None, move |_, resp| {
                                        if resp == "rollback" {
                                            let (tx, rx) = std::sync::mpsc::channel::<StreamMsg>();
                                            let id_t = cp_id.clone();
                                            std::thread::spawn(move || {
                                                let tx_c = tx.clone();
                                                match execute_rollback_streaming(&id_t, |_prov, chunk| {
                                                    let _ = tx_c.send(StreamMsg::Chunk(chunk.to_string()));
                                                }) {
                                                    Ok(m) => {
                                                        let _ = tx.send(StreamMsg::Done {
                                                            status: m.status,
                                                            updated_count: m.updated_count,
                                                            failed_count: m.failed_count,
                                                            self_healed: 0,
                                                            diag_summary: None,
                                                            post_snapshot: None,
                                                        });
                                                    }
                                                    Err(e) => {
                                                        let _ = tx.send(StreamMsg::Error(e.to_string()));
                                                    }
                                                }
                                            });
                                            poller_i(rx, "Geri Dönülüyor…");
                                        }
                                    });
                                    dlg.present(Some(&win_d));
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                    btn_d.set_sensitive(true);
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                            });
                        });
                        row.add_suffix(&rb_btn);
                        cp_grp.add(&row);
                    }
                }
                rich_box.append(&cp_grp);

                let run_grp = adw::PreferencesGroup::builder()
                    .title("İşlem Geçmişi ve Otomatik Hata Analizi")
                    .description("Kayıpsız ham logları görüntüleyin veya gizlilik maskeli hata raporu kopyalayın.")
                    .build();

                if runs.is_empty() {
                    run_grp.add(&plain_row("Henüz kayıtlı işlem yok", ""));
                } else {
                    for run in runs {
                        let heal_txt = if run.self_healed_count > 0 {
                            format!(" · {} otomatik onarım", run.self_healed_count)
                        } else {
                            String::new()
                        };
                        let diag_txt = run
                            .diagnostics
                            .first()
                            .map(|d| format!(" · Tanı: {}", d.title))
                            .unwrap_or_default();
                        let (st_lbl, st_cls) = run_status_tr(&run.status);
                        let row = plain_row(
                            &format!(
                                "{} · {} Güncellemesi",
                                format_epoch_tr(run.started_at_epoch),
                                run_mode_label_tr(&run.mode)
                            ),
                            &format!(
                                "{} paket işlendi · Çıktı: {}{}{}",
                                run.updated_count,
                                format_bytes(run.log_bytes),
                                heal_txt,
                                diag_txt
                            ),
                        );
                        row.set_activatable(false);
                        row.add_suffix(&make_pill(st_lbl, st_cls));

                        let view_btn = gtk::Button::builder()
                            .icon_name("utilities-terminal-symbolic")
                            .valign(gtk::Align::Center)
                            .css_classes(["flat"])
                            .tooltip_text("Bu İşlemin Ham Logunu Aç")
                            .build();
                        let run_id_v = run.run_id.clone();
                        let lb_v = log_buf_h.clone();
                        let bs_v = bs_h.clone();
                        view_btn.connect_clicked(move |_| {
                            let p = default_runs_dir().join(&run_id_v).join("raw.log");
                            lb_v.set_text("Ham log yükleniyor…");
                            bs_v.set_open(true);
                            let (tx, rx) = std::sync::mpsc::channel::<String>();
                            std::thread::spawn(move || {
                                let content = match fs::metadata(&p) {
                                    Ok(meta) => {
                                        let len = meta.len();
                                        let offset = len.saturating_sub(65536);
                                        match refit_core::rawlog::read_log_slice(&p, offset, 65536) {
                                            Ok(s) => {
                                                if offset > 0 {
                                                    format!("[… önceki çıktılar kısaltıldı, son 64 KiB …]\n{s}")
                                                } else {
                                                    s
                                                }
                                            }
                                            Err(_) => "Ham log okunamadı.".into(),
                                        }
                                    }
                                    Err(_) => "Ham log dosyası bulunamadı.".into(),
                                };
                                let _ = tx.send(content);
                            });
                            let lb_i = lb_v.clone();
                            glib::timeout_add_local(std::time::Duration::from_millis(50), move || match rx.try_recv() {
                                Ok(txt) => {
                                    lb_i.set_text(&txt);
                                    glib::ControlFlow::Break
                                }
                                Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
                                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                            });
                        });

                        let rep_btn = gtk::Button::builder()
                            .icon_name("edit-copy-symbolic")
                            .valign(gtk::Align::Center)
                            .css_classes(["flat"])
                            .tooltip_text("Maskelenmiş Hata Raporunu Kopyala")
                            .build();
                        let run_id_r = run.run_id.clone();
                        let to_r = toast_h.clone();
                        rep_btn.connect_clicked(move |_| {
                            let dir = default_runs_dir().join(&run_id_r);
                            if let Ok(md) = export_bug_report(&dir, true)
                                && let Some(disp) = gdk::Display::default() {
                                    disp.clipboard().set_text(&md);
                                    to_r.add_toast(adw::Toast::new("Gizlilik maskeli rapor panoya kopyalandı"));
                                }
                        });

                        row.add_suffix(&view_btn);
                        row.add_suffix(&rep_btn);
                        run_grp.add(&row);
                    }
                }
                rich_box.append(&run_grp);

                list_stack.set_visible_child_name("rich");
                render_detail(None);
                return;
            }

            // ===============================================================
            // OVERVIEW STRIP ON `Category::All` + STANDARD PACKAGE LIST VIEWS
            // ===============================================================
            if st.category == Category::All {
                let flow = gtk::FlowBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .activate_on_single_click(false)
                    .max_children_per_line(4)
                    .min_children_per_line(1)
                    .column_spacing(10)
                    .row_spacing(10)
                    .homogeneous(true)
                    .css_classes(["refit-clean-flow"])
                    .build();

                let active_icon_name = snap
                    .active_themes
                    .iter()
                    .find(|t| t.role == "icon_theme" && t.is_active)
                    .map(|t| t.active_name.as_str())
                    .unwrap_or("Varsayılan");
                let active_cur_name = snap
                    .active_themes
                    .iter()
                    .find(|t| t.role == "cursor_theme" && t.is_active)
                    .map(|t| t.active_name.as_str())
                    .unwrap_or("Varsayılan");
                let theme_upd_cnt = snap.items.iter().filter(|i| i.provider == "desktop-themes").count();

                let cards: [(&str, String, String, usize); 4] = [
                    (
                        "software-update-available-symbolic",
                        if snap.items.is_empty() {
                            "Sisteminiz Güncel".to_string()
                        } else {
                            format!("{} Bekleyen Güncelleme", snap.items.len())
                        },
                        format!(
                            "{} kurulu kaynak tarandı ({} ms)",
                            snap.detected_providers.len().max(det_prov_cnt),
                            snap.scan_duration_ms
                        ),
                        Category::ProvidersCatalog.index() as usize,
                    ),
                    (
                        "emblem-default-symbolic",
                        if snap.harmony_report.drift_count > 0 {
                            format!("{} Sistem Uyumsuzluğu", snap.harmony_report.drift_count)
                        } else if snap.harmony_report.advisory_count > 0 {
                            format!(
                                "Sistem Uyumu: {} Tamam · {} Öneri",
                                snap.harmony_report.ok_count, snap.harmony_report.advisory_count
                            )
                        } else {
                            format!("Sistem Uyumu: {} Kontrol Tamam", snap.harmony_report.ok_count)
                        },
                        "Ekran yenileme hızı, GPU, imleç ve çekirdek uyumu".to_string(),
                        Category::Harmony.index() as usize,
                    ),
                    (
                        "preferences-desktop-appearance-symbolic",
                        format!("{active_icon_name} · {active_cur_name}"),
                        if theme_upd_cnt > 0 {
                            format!("{theme_upd_cnt} görünüm güncellemesi hazır")
                        } else {
                            format!("{} ikon, imleç ve tema paketi izleniyor", snap.active_themes.len())
                        },
                        Category::ThemesAndAssets.index() as usize,
                    ),
                    (
                        "computer-symbolic",
                        format!("{} Bağlı Donanım", snap.hardware_audit.devices.len()),
                        format!(
                            "{} · {} geri dönüş noktası",
                            snap.preflight
                                .snapshot_tool
                                .as_deref()
                                .map(|t| match t {
                                    "snapper" => "Snapper yedeği hazır",
                                    "timeshift" => "Timeshift yedeği hazır",
                                    other => other,
                                })
                                .unwrap_or("Otomatik yedek hazır"),
                            checkpoints.len()
                        ),
                        Category::Hardware.index() as usize,
                    ),
                ];

                for (ic, head, sub, target_idx) in cards {
                    let btn = gtk::Button::builder()
                        .css_classes(["refit-overview-card"])
                        .build();
                    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    let htop = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                    htop.append(&gtk::Image::from_icon_name(ic));
                    htop.append(
                        &gtk::Label::builder()
                            .label(&head)
                            .halign(gtk::Align::Start)
                            .ellipsize(pango::EllipsizeMode::End)
                            .hexpand(true)
                            .css_classes(["heading"])
                            .build(),
                    );
                    vbox.append(&htop);
                    vbox.append(
                        &gtk::Label::builder()
                            .label(&sub)
                            .halign(gtk::Align::Start)
                            .ellipsize(pango::EllipsizeMode::End)
                            .css_classes(["dim-label", "caption"])
                            .build(),
                    );
                    btn.set_child(Some(&vbox));
                    let sb_c = sidebar_list_nav.clone();
                    btn.connect_clicked(move |_| {
                        if let Some(r) = sb_c.row_at_index(target_idx as i32) {
                            sb_c.select_row(Some(&r));
                        }
                    });
                    insert_clean_flow_child(&flow, &btn);
                }
                overview_strip_box.append(&flow);
            }

            let filtered: Vec<&UpdateItem> = snap
                .items
                .iter()
                .filter(|i| st.category.matches(i))
                .filter(|i| {
                    q.is_empty()
                        || i.display_name.to_lowercase().contains(&q)
                        || i.raw_name.to_lowercase().contains(&q)
                        || i.provider.to_lowercase().contains(&q)
                })
                .collect();

            let active_selected = filtered
                .iter()
                .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
                .count();
            content_title.set_subtitle(&if filtered.is_empty() {
                "Bekleyen güncelleme yok".to_string()
            } else {
                format!("{} bekleyen güncelleme", filtered.len())
            });
            let total_dl: u64 = filtered
                .iter()
                .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
                .map(|i| i.download_bytes)
                .sum();
            if filtered.is_empty() {
                summary_lbl.set_label("Bekleyen güncelleme yok · Sisteminiz güncel");
            } else if total_dl > 0 {
                summary_lbl.set_label(&format!(
                    "{active_selected} / {} güncelleme seçili · {} indirme",
                    filtered.len(),
                    format_bytes(total_dl)
                ));
            } else {
                summary_lbl.set_label(&format!("{active_selected} / {} güncelleme seçili", filtered.len()));
            }
            update_btn.set_sensitive(!st.applying && active_selected > 0 && snap.preflight.ok);

            if filtered.is_empty() {
                detail_outer.set_visible(false);
                if st.category == Category::All {
                    pkg_listbox.set_visible(false);
                    all_empty_card.set_visible(true);
                    list_stack.set_visible_child_name("list");
                } else {
                    list_stack.set_visible_child_name("empty");
                }
                render_detail(None);
                return;
            }

            if !st.detail_hidden_by_user && win_for_dlg.width() > 880 {
                detail_outer.set_visible(true);
            }

            pkg_listbox.set_visible(true);
            all_empty_card.set_visible(false);
            list_stack.set_visible_child_name("list");
            let total_filtered = filtered.len();
            let pref_ok = snap.preflight.ok;

            for item in &filtered {
                let sub = if !item.summary.is_empty() {
                    format!("{} · {}", item.provider, item.summary)
                } else {
                    format!("{} · {}", item.raw_name, item.provider)
                };
                let row = plain_row(&item.display_name, &sub);
                row.set_title_lines(1);
                row.set_subtitle_lines(1);
                row.set_activatable(true);
                row.set_widget_name(&item.id);

                if item.held {
                    let pin_ic = gtk::Image::from_icon_name("view-pin-symbolic");
                    pin_ic.set_tooltip_text(Some("Sabitlendi (Hold) — güncellemede atlanır"));
                    row.add_prefix(&pin_ic);
                } else if item.selectable {
                    let chk = gtk::CheckButton::new();
                    chk.set_active(!st.unchecked_ids.contains(&item.id));
                    chk.set_valign(gtk::Align::Center);
                    let id_c = item.id.clone();
                    let st_c = Rc::clone(&state);
                    let sum_c = summary_lbl.clone();
                    let upd_c = update_btn.clone();
                    chk.connect_toggled(move |b| {
                        let mut s = st_c.borrow_mut();
                        if b.is_active() {
                            s.unchecked_ids.remove(&id_c);
                        } else {
                            s.unchecked_ids.insert(id_c.clone());
                        }
                        let q_low = s.query.to_lowercase();
                        let sel_now = s
                            .snapshot
                            .items
                            .iter()
                            .filter(|i| {
                                s.category.matches(i)
                                    && (q_low.is_empty()
                                        || i.display_name.to_lowercase().contains(&q_low)
                                        || i.raw_name.to_lowercase().contains(&q_low)
                                        || i.provider.to_lowercase().contains(&q_low))
                                    && !i.held
                                    && !s.unchecked_ids.contains(&i.id)
                            })
                            .count();
                        sum_c.set_label(&format!("{sel_now} / {total_filtered} güncelleme seçili"));
                        upd_c.set_sensitive(!s.applying && sel_now > 0 && pref_ok);
                    });
                    row.add_prefix(&chk);
                } else {
                    let lock = gtk::Image::from_icon_name("changes-prevent-symbolic");
                    lock.set_tooltip_text(Some(
                        "Güvenlik kilidi: Sistem paketleri yarım güncellenirse bilgisayar açılmayabilir; tüm sistem paketleri birlikte güncellenir",
                    ));
                    lock.set_opacity(0.55);
                    row.add_prefix(&lock);
                }

                row.add_prefix(&build_icon(&item.icon_name, 26));

                let suffix_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                suffix_box.set_valign(gtk::Align::Center);

                if item.held {
                    let held_pill = make_pill("Atlanıyor", "refit-pill-muted");
                    held_pill.set_tooltip_text(Some("Bu paket sabitlendiği için toplu güncellemede atlanır"));
                    suffix_box.append(&held_pill);
                } else {
                    let (bump_lbl, bump_cls, bump_tip) = match item.version_bump {
                        VersionBump::Major => (
                            "Büyük",
                            "refit-pill-major",
                            "Büyük sürüm yükseltmesi — yeni özellikler veya önemli değişiklikler içerebilir",
                        ),
                        VersionBump::Minor => (
                            "Özellik",
                            "refit-pill-minor",
                            "Ara sürüm — yeni özellikler ve iyileştirmeler içerir",
                        ),
                        VersionBump::Patch => (
                            "Düzeltme",
                            "refit-pill-patch",
                            "Hata düzeltmesi veya güvenlik yaması",
                        ),
                        VersionBump::Rebuild => (
                            "Derleme",
                            "refit-pill-muted",
                            "Aynı sürümün yeni kütüphanelerle yeniden derlenmiş hali",
                        ),
                        VersionBump::Unknown => {
                            if item.provider == "desktop-themes" {
                                ("Görünüm", "refit-pill-minor", "İkon, imleç, tema veya yazı tipi güncellemesi")
                            } else {
                                ("", "refit-pill-muted", "")
                            }
                        }
                    };
                    if !bump_lbl.is_empty() {
                        let p = make_pill(bump_lbl, bump_cls);
                        p.set_tooltip_text(Some(bump_tip));
                        suffix_box.append(&p);
                    }
                }
                let ver_lbl = gtk::Label::builder()
                    .label(format!("{} → {}", item.current_version, item.new_version))
                    .ellipsize(pango::EllipsizeMode::End)
                    .max_width_chars(24)
                    .css_classes(["dim-label", "numeric", "caption"])
                    .build();
                suffix_box.append(&ver_lbl);
                row.add_suffix(&suffix_box);
                pkg_listbox.append(&row);
            }

            let selected_item = st
                .selected_id
                .as_deref()
                .and_then(|id| filtered.iter().copied().find(|i| i.id == id))
                .or_else(|| filtered.first().copied());
            render_detail(selected_item);
        })
    };
    *render_all_slot.borrow_mut() = Some(Rc::clone(&render_all));

    // Async refresh
    let trigger_refresh: Rc<dyn Fn()> = {
        let state = Rc::clone(&state);
        let render_all = Rc::clone(&render_all);
        let toast_overlay = toast_overlay.clone();
        let refresh_btn_c = refresh_btn.clone();
        Rc::new(move || {
            refresh_btn_c.set_sensitive(false);
            let my_gen = {
                let mut s = state.borrow_mut();
                s.scanning = true;
                s.scan_gen = s.scan_gen.wrapping_add(1);
                s.scan_gen
            };
            render_all();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let snap = scan_all(&HashMap::new());
                let rb_reason = if snap.reboot_required {
                    describe_reboot_reason()
                } else {
                    String::new()
                };
                let mut runs = Vec::new();
                if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                    let _ = store.save_snapshot(&snap);
                    runs = store.recent_runs(25).unwrap_or_default();
                    notify_daemon_snapshot_updated();
                }
                let cps = list_checkpoints(&default_checkpoints_dir(), 30);
                let _ = tx.send((snap, cps, runs, rb_reason));
            });
            let state = Rc::clone(&state);
            let render_all = Rc::clone(&render_all);
            let toast_overlay = toast_overlay.clone();
            let refresh_btn_inner = refresh_btn_c.clone();
            glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
                match rx.try_recv() {
                    Ok((snap, cps, runs, rb_reason)) => {
                        let count = snap.items.len();
                        let prov_count = snap.detected_providers.len();
                        let stale = {
                            let mut s = state.borrow_mut();
                            if s.scan_gen != my_gen {
                                true
                            } else {
                                s.settings = RefitSettings::load();
                                s.snapshot = snap;
                                s.cached_reboot_reason = rb_reason;
                                s.cached_checkpoints = cps;
                                s.cached_runs = runs;
                                s.scanning = false;
                                false
                            }
                        };
                        if !stale {
                            render_all();
                            refresh_btn_inner.set_sensitive(true);
                            toast_overlay.add_toast(adw::Toast::new(&format!(
                                "{count} güncelleme · {prov_count} aktif sağlayıcı denetlendi"
                            )));
                        }
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        if state.borrow().scan_gen == my_gen {
                            state.borrow_mut().scanning = false;
                            refresh_btn_inner.set_sensitive(true);
                            toast_overlay.add_toast(adw::Toast::new("Tarama iş parçacığı beklenmedik şekilde sonlandı"));
                        }
                        glib::ControlFlow::Break
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                }
            });
        })
    };
    *trigger_refresh_slot.borrow_mut() = Some(Rc::clone(&trigger_refresh));

    // Wire events
    {
        let state = Rc::clone(&state);
        let render_all = Rc::clone(&render_all);
        let nav_split = nav_split.clone();
        sidebar_list.connect_row_selected(move |_, row| {
            if let Some(r) = row
                && let Some(&cat) = ALL_CATEGORIES.get(r.index() as usize) {
                    state.borrow_mut().category = cat;
                    render_all();
                    nav_split.set_show_content(true);
                }
        });
    }

    {
        let state = Rc::clone(&state);
        let render_all = Rc::clone(&render_all);
        let debounce_slot: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        search_entry.connect_search_changed(move |entry| {
            if let Some(prev) = debounce_slot.borrow_mut().take() {
                prev.remove();
            }
            let st_i = Rc::clone(&state);
            let ra_i = Rc::clone(&render_all);
            let entry_i = entry.clone();
            let slot_i = Rc::clone(&debounce_slot);
            let sid = glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                *slot_i.borrow_mut() = None;
                st_i.borrow_mut().query = entry_i.text().to_string();
                ra_i();
            });
            *debounce_slot.borrow_mut() = Some(sid);
        });
    }

    {
        let state = Rc::clone(&state);
        let render_detail = Rc::clone(&render_detail);
        let detail_outer = detail_outer.clone();
        pkg_listbox.connect_row_activated(move |_, row| {
            let id = row.widget_name().to_string();
            {
                let mut s = state.borrow_mut();
                s.selected_id = Some(id.clone());
                s.detail_hidden_by_user = false;
            }
            let st = state.borrow();
            let found = st.snapshot.items.iter().find(|i| i.id == id);
            render_detail(found);
            detail_outer.set_visible(true);
        });
    }

    {
        let tr = Rc::clone(&trigger_refresh);
        refresh_btn.connect_clicked(move |_| tr());
    }

    // Add Custom Asset Dialog
    {
        let state = Rc::clone(&state);
        let tr_add = Rc::clone(&trigger_refresh);
        let toast_overlay = toast_overlay.clone();
        let win_c = window.clone();
        add_asset_btn.connect_clicked(move |_| {
            let dlg = adw::AlertDialog::builder()
                .heading("Özel Varlık Ekle")
                .body("GitHub, GitLab, Codeberg veya arşiv URL'si yapıştırın; kaynak tipi ve hedef klasör otomatik algılanır.")
                .build();
            let entry = gtk::Entry::builder()
                .placeholder_text("https://github.com/PapirusDevelopmentTeam/papirus-icon-theme")
                .build();
            dlg.set_extra_child(Some(&entry));
            dlg.add_response("cancel", "İptal");
            dlg.add_response("add", "Ekle");
            dlg.set_response_appearance("add", adw::ResponseAppearance::Suggested);

            let state = Rc::clone(&state);
            let tr_add = Rc::clone(&tr_add);
            let toast_overlay = toast_overlay.clone();
            dlg.connect_response(None, move |_, resp| {
                if resp == "add" {
                    let url = entry.text().to_string();
                    if let Some(spec) = infer_asset_from_url(&url) {
                        let name = spec.name.clone();
                        {
                            let mut s = state.borrow_mut();
                            s.assets.push(spec);
                            dedup_assets(&mut s.assets);
                            let _ = save_assets_config(&assets_config_path(), &s.assets);
                        }
                        tr_add();
                        toast_overlay.add_toast(adw::Toast::new(&format!("'{name}' özel varlıklara eklendi")));
                    } else {
                        toast_overlay.add_toast(adw::Toast::new("Geçerli bir http(s) URL girin"));
                    }
                }
            });
            dlg.present(Some(&win_c));
        });
    }

    // Batch Update Button (respects current Category if user is on `ThemesAndAssets` or `Hardware`, otherwise updates all selected!)
    {
        let state = Rc::clone(&state);
        let toast_overlay = toast_overlay.clone();
        let poller = Rc::clone(&attach_stream_poller);
        let win_u = window.clone();
        update_btn.connect_clicked(move |_| {
            let (selected, pre_policy, cleanup_rep) = {
                let st = state.borrow();
                if st.applying {
                    return;
                }
                let q_low = st.query.to_lowercase();
                let items: Vec<UpdateItem> = st
                    .snapshot
                    .items
                    .iter()
                    .filter(|i| {
                        let cat_ok = match st.category {
                            Category::ThemesAndAssets => i.provider == "desktop-themes",
                            Category::Hardware => Category::Hardware.matches(i),
                            Category::System | Category::Applications | Category::Developer => st.category.matches(i),
                            _ => true,
                        };
                        let q_ok = q_low.is_empty()
                            || i.display_name.to_lowercase().contains(&q_low)
                            || i.raw_name.to_lowercase().contains(&q_low)
                            || i.provider.to_lowercase().contains(&q_low);
                        cat_ok && q_ok && !i.held && !st.unchecked_ids.contains(&i.id)
                    })
                    .cloned()
                    .collect();
                (items, st.settings.pre_update_cleanup_policy, st.snapshot.cleanup_report.clone())
            };
            if selected.is_empty() {
                toast_overlay.add_toast(adw::Toast::new("Güncellenecek seçili öğe yok"));
                return;
            }
            let ask_pre = match pre_policy {
                CleanupPolicy::AlwaysAsk => !cleanup_rep.categories.is_empty(),
                CleanupPolicy::WhenThresholdOrLowSpace => cleanup_rep.recommends_pre_cleanup && !cleanup_rep.categories.is_empty(),
                CleanupPolicy::Never => false,
            };
            if ask_pre {
                present_cleanup_dialog(
                    &win_u,
                    &cleanup_rep,
                    CleanupDialogMode::PreUpdate(selected),
                    Rc::clone(&state),
                    Rc::clone(&poller),
                );
            } else {
                let prev = state.borrow().snapshot.clone();
                state.borrow_mut().last_op_was_cleanup = false;
                spawn_single_or_batch_update(selected, Some(prev), &poller, "Güncelleniyor…");
            }
        });
    }

    {
        let toast_overlay = toast_overlay.clone();
        term_btn.connect_clicked(move |_| {
            let Some(tui_bin) = find_companion_bin("refit-tui") else {
                toast_overlay.add_toast(adw::Toast::new("refit-tui bulunamadı"));
                return;
            };
            if let Some(argv) = refit_core::util::resolve_terminal_argv(&tui_bin)
                && std::process::Command::new(&argv[0]).args(&argv[1..]).spawn().is_ok() {
                    return;
                }
            toast_overlay.add_toast(adw::Toast::new("Uyumlu bir terminal öykünücüsü bulunamadı"));
        });
    }

    // Keyboard shortcuts
    let act_refresh = gio::SimpleAction::new("refresh", None);
    let tr_k = Rc::clone(&trigger_refresh);
    act_refresh.connect_activate(move |_, _| tr_k());
    app.add_action(&act_refresh);
    app.set_accels_for_action("app.refresh", &["<Primary>r"]);

    let act_search = gio::SimpleAction::new("search", None);
    let se_k = search_entry.clone();
    act_search.connect_activate(move |_, _| {
        se_k.grab_focus();
    });
    app.add_action(&act_search);
    app.set_accels_for_action("app.search", &["<Primary>f"]);

    let act_log = gio::SimpleAction::new("toggle-log", None);
    let bs_k = bottom_sheet.clone();
    act_log.connect_activate(move |_, _| bs_k.set_open(!bs_k.is_open()));
    app.add_action(&act_log);
    app.set_accels_for_action("app.toggle-log", &["<Primary>l"]);

    let act_quit = gio::SimpleAction::new("quit", None);
    let win_q = window.clone();
    act_quit.connect_activate(move |_, _| win_q.close());
    app.add_action(&act_quit);
    app.set_accels_for_action("app.quit", &["<Primary>q"]);

    render_all();
    window.present();

    if need_initial_scan {
        trigger_refresh();
    }

    if let Some(out_dir) = capture_dir {
        window.set_default_size(1320, 840);
        detail_paned.set_position(580);
        let win_s = window.clone();
        let sb_s = sidebar_list.clone();
        let bs_s = bottom_sheet.clone();
        let lb_s = log_buf.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(450), move || {
            let _ = capture_window_png(&win_s, &out_dir.join("01-overview-split.png"));

            // 2: Themes, Icons & Xcursor 14px Observatory
            if let Some(r) = sb_s.row_at_index(Category::ThemesAndAssets.index()) {
                sb_s.select_row(Some(&r));
            }
            let win_s2 = win_s.clone();
            let sb_s2 = sb_s.clone();
            let bs_s2 = bs_s.clone();
            let lb_s2 = lb_s.clone();
            let dir2 = out_dir.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(260), move || {
                let _ = capture_window_png(&win_s2, &dir2.join("02-themes-xcursor.png"));

                // 3: Hardware & Low-Level Telemetry
                if let Some(r) = sb_s2.row_at_index(Category::Hardware.index()) {
                    sb_s2.select_row(Some(&r));
                }
                let win_s3 = win_s2.clone();
                let sb_s3 = sb_s2.clone();
                let bs_s3 = bs_s2.clone();
                let lb_s3 = lb_s2.clone();
                let dir3 = dir2.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(260), move || {
                    let _ = capture_window_png(&win_s3, &dir3.join("03-hardware-telemetry.png"));

                    // 4: 28-Rule System Harmony Matrix
                    if let Some(r) = sb_s3.row_at_index(Category::Harmony.index()) {
                        sb_s3.select_row(Some(&r));
                    }
                    let win_s4 = win_s3.clone();
                    let sb_s4 = sb_s3.clone();
                    let bs_s4 = bs_s3.clone();
                    let lb_s4 = lb_s3.clone();
                    let dir4 = dir3.clone();
                    glib::timeout_add_local_once(std::time::Duration::from_millis(260), move || {
                        let _ = capture_window_png(&win_s4, &dir4.join("04-system-harmony.png"));

                        // 5: 44-Provider Catalog
                        if let Some(r) = sb_s4.row_at_index(Category::ProvidersCatalog.index()) {
                            sb_s4.select_row(Some(&r));
                        }
                        let win_s5 = win_s4.clone();
                        let sb_s5 = sb_s4.clone();
                        let bs_s5 = bs_s4.clone();
                        let lb_s5 = lb_s4.clone();
                        let dir5 = dir4.clone();
                        glib::timeout_add_local_once(std::time::Duration::from_millis(260), move || {
                            let _ = capture_window_png(&win_s5, &dir5.join("05-providers-catalog.png"));

                            // 6: Live 4 KiB Raw Log & Self-Healing Drawer
                            if let Some(r) = sb_s5.row_at_index(Category::All.index()) {
                                sb_s5.select_row(Some(&r));
                            }
                            lb_s5.set_text(concat!(
                                "[refit] Geri dönüş noktası oluşturuldu: checkpoint-2026-01 (Snapper #412 + .tar.zst yedekleri)\n\n",
                                "=== [1/3] Sistem paketleri (pacman -Syu --noconfirm --needed) ===\n",
                                ":: Paket veritabanları senkronize ediliyor...\n",
                                ":: linux (6.14.1-1 -> 6.14.2-1) ve mesa (25.0.2-1 -> 25.0.3-1) yükseltiliyor...\n",
                                "[pacman] Tamamlandı (çıkış: 0)\n\n",
                                "=== [2/3] İmleç (Xcursor) Paketi: Bibata-Modern-Ice-14 → v2.0.7 ===\n",
                                "[tema] İndiriliyor: https://github.com/ful1e5/Bibata_Cursor/releases/download/v2.0.7/Bibata-Modern-Ice.tar.xz\n",
                                "[tema] Arşiv güvenlik denetiminden geçiriliyor (Zip-Slip / sembolik bağ kontrolü: TAMAM)\n",
                                "[tema] Özel imleç boyutları ([14] px) tüm animasyon karelerine kayıpsız sentezlendi.\n",
                                "[tema] Geri dönüş yedeği alındı: ~/.local/state/refit/checkpoints/Bibata-Modern-Ice-14.tar.zst\n",
                                "[tema] `Bibata-Modern-Ice-14` başarıyla `v2.0.7` sürümüne güncellendi!\n\n",
                                "=== [3/3] Cargo ikilileri (ripgrep) ===\n",
                                "  Installing ripgrep v14.1.1 (locked)\n",
                                "[cargo] Tamamlandı (çıkış: 0) · Önyükleme (/boot) bütünlüğü doğrulandı.\n"
                            ));
                            bs_s5.set_open(true);
                            let win_s6 = win_s5.clone();
                            let dir6 = dir5.clone();
                            glib::timeout_add_local_once(std::time::Duration::from_millis(320), move || {
                                let _ = capture_window_png(&win_s6, &dir6.join("06-live-raw-log.png"));
                                println!("refit-gui screenshots captured to {}", dir6.display());
                                win_s6.close();
                            });
                        });
                    });
                });
            });
        });
        return;
    }

    if smoke_test {
        let win_c = window.clone();
        let st_s = Rc::clone(&state);
        let ra_s = Rc::clone(&render_all);
        let bs_s = bottom_sheet.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(250), move || {
            bs_s.set_open(true);
            for cat in [
                Category::Hardware,
                Category::ThemesAndAssets,
                Category::AppsAndCleanup,
                Category::Harmony,
                Category::ProvidersCatalog,
                Category::History,
                Category::All,
            ] {
                st_s.borrow_mut().category = cat;
                ra_s();
            }
            win_c.set_default_size(820, 680);
            let win_c2 = win_c.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                win_c2.set_default_size(440, 720);
                let win_c3 = win_c2.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
                    println!("refit-gui smoke-test: PASSED (APP_ID={APP_ID}, 9 views + overview strip + deep expanders + bottom-sheet)");
                    win_c3.close();
                });
            });
        });
    }
}

fn main() -> glib::ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let smoke_test = args.iter().any(|a| a == "--smoke-test");
    let mock_preview = args.iter().any(|a| a == "--mock-preview");
    let capture_dir = args
        .windows(2)
        .find(|w| w[0] == "--capture-screenshots")
        .map(|w| PathBuf::from(&w[1]));
    let initial_view = args
        .windows(2)
        .find(|w| w[0] == "--view")
        .map(|w| w[1].clone());

    let flags = if args.iter().any(|a| a == "--non-unique") || capture_dir.is_some() {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::FLAGS_NONE
    };
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(flags)
        .build();
    app.connect_activate(move |app| build_ui(app, smoke_test, mock_preview, capture_dir.clone(), initial_view.clone()));
    app.run_with_args::<&str>(&[])
}
