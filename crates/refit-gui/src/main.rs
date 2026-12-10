// SPDX-License-Identifier: GPL-3.0-or-later
// `refit-gui` — Adaptive GTK4 + Libadwaita Universal Update, Hardware/Driver, Theme/Cursor & Harmony Observatory

mod helpers;
mod state;
mod views;
use views::{clear_box, present_cleanup_dialog, spawn_single_or_batch_update, CallbackSlot, PollerFn, ViewCtx};

use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use helpers::*;
use refit_core::assets::{infer_asset_from_url, load_assets_config, save_assets_config};
use refit_core::catalog::probe_all_providers;
use refit_core::checkpoint::{default_checkpoints_dir, list_checkpoints};
use refit_core::cleanup::{scan_cleanup_candidates, CleanupReport};
use refit_core::executor::find_companion_bin;
use refit_core::model::UpdateItem;
use refit_core::providers::scan_all;
use refit_core::settings::{CleanupPolicy, PostCleanupPolicy, RefitSettings};
use refit_core::storage::{notify_daemon_snapshot_updated, RefitStore};
use refit_core::themes::{decode_op_id, ThemeUpdateOp};
use state::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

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

            let ctx = ViewCtx {
                state: Rc::clone(&state),
                window: win_for_dlg.clone(),
                toast: toast_h.clone(),
                content_title: content_title.clone(),
                summary_lbl: summary_lbl.clone(),
                update_btn: update_btn.clone(),
                detail_outer: detail_outer.clone(),
                rich_box: rich_box.clone(),
                pkg_listbox: pkg_listbox.clone(),
                overview_strip_box: overview_strip_box.clone(),
                all_empty_card: all_empty_card.clone(),
                list_stack: list_stack.clone(),
                sidebar_list: sidebar_list_nav.clone(),
                log_buf: log_buf_h.clone(),
                bottom_sheet: bs_h.clone(),
                attach_poller: Rc::clone(&attach_poller),
                render_detail: Rc::clone(&render_detail),
                tr_slot: Rc::clone(&tr_slot_r),
                ra_slot: Rc::clone(&ra_slot_r),
            };

            match st.category {
                Category::Hardware => views::hardware::render(&ctx, snap, &st, &q),
                Category::ThemesAndAssets => views::themes::render(&ctx, snap, &st, &q),
                Category::AppsAndCleanup => views::apps_cleanup::render(&ctx, snap, &st, &q),
                Category::Harmony => views::harmony::render(&ctx, snap, &st, &q),
                Category::ProvidersCatalog => views::providers::render(&ctx, snap, &st, &q),
                Category::History => views::history::render(&ctx, &checkpoints, &runs),
                _ => views::updates::render(&ctx, snap, &st, &q, det_prov_cnt, checkpoints.len()),
            }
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
