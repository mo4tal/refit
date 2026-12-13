// SPDX-License-Identifier: GPL-3.0-or-later

pub mod apps_cleanup;
pub mod hardware;
pub mod harmony;
pub mod history;
pub mod providers;
pub mod themes;
pub mod updates;

use adw::prelude::*;
use crate::helpers::*;
use crate::state::*;
use refit_core::cleanup::{execute_cleanup_streaming, CleanupReport, CleanupTier};
use refit_core::model::UpdateItem;
use refit_core::orchestrator::{run_verified_update, OrchestratedResult};
use refit_core::settings::RefitSettings;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

pub type CallbackSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
pub type PollerFn = Rc<dyn Fn(std::sync::mpsc::Receiver<StreamMsg>, &'static str)>;
pub type DetailRenderer = Rc<dyn Fn(Option<&UpdateItem>)>;

#[derive(Clone)]
pub struct ViewCtx {
    pub state: Rc<RefCell<UiState>>,
    pub window: adw::ApplicationWindow,
    pub toast: adw::ToastOverlay,
    pub content_title: adw::WindowTitle,
    pub summary_lbl: gtk::Label,
    pub update_btn: gtk::Button,
    pub detail_outer: adw::ToolbarView,
    pub rich_box: gtk::Box,
    pub pkg_listbox: gtk::ListBox,
    pub overview_strip_box: gtk::Box,
    pub all_empty_card: adw::StatusPage,
    pub list_stack: gtk::Stack,
    pub sidebar_list: gtk::ListBox,
    pub log_buf: gtk::TextBuffer,
    pub bottom_sheet: adw::BottomSheet,
    pub attach_poller: PollerFn,
    pub render_detail: DetailRenderer,
    pub tr_slot: CallbackSlot,
    pub ra_slot: CallbackSlot,
}

pub fn clear_box(b: &gtk::Box) {
    while let Some(child) = b.first_child() {
        b.remove(&child);
    }
}

pub fn spawn_cleanup_and_optional_update(
    settings: RefitSettings,
    selected_cats: Vec<String>,
    selected_orphans: Vec<String>,
    pending_items: Option<Vec<UpdateItem>>,
    state: &Rc<RefCell<UiState>>,
    poller: &PollerFn,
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
            && !items.is_empty()
        {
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

pub fn present_cleanup_dialog(
    win: &adw::ApplicationWindow,
    report: &CleanupReport,
    mode: CleanupDialogMode,
    state: Rc<RefCell<UiState>>,
    poller: PollerFn,
) {
    let settings = state.borrow().settings.clone();
    let (heading, body_txt, accept_lbl) = match &mode {
        CleanupDialogMode::PreUpdate(_) => (
            "Güncelleme Öncesi Gereksiz Dosyaları Temizle?",
            format!(
                "Diskinizde {} güvenli temizlenebilir alan birikti. Geri dönüş için son {} pacman sürümü korunarak önce önbellekleri temizleyip ardından güncellemeyi başlatabilirsiniz.",
                format_bytes(report.total_safe_bytes),
                settings.cleanup_cache_keep_versions
            ),
            "Seçilenleri Temizle ve Güncelle",
        ),
        CleanupDialogMode::PostUpdate => (
            "Güncelleme Sonrası Temizlik Önerisi",
            format!(
                "Güncelleme tamamlandı. Eski paket önbellekleri ve kullanılmayan bileşenlerden {} güvenle geri kazanılabilir (son {} sürüm geri dönüş için korunur).",
                format_bytes(report.total_safe_bytes),
                settings.cleanup_cache_keep_versions
            ),
            "Seçilenleri Temizle",
        ),
        CleanupDialogMode::Manual => (
            "Gereksiz Dosyalar ve Önbellek Temizliği",
            format!(
                "Güvenli temizlenebilir: {} · Dikkatli seçim (yetim/günlük): {} · Pacman geri dönüşü için son {} sürüm korunur.",
                format_bytes(report.total_safe_bytes),
                format_bytes(report.total_caution_bytes),
                settings.cleanup_cache_keep_versions
            ),
            "Seçilenleri Temizle",
        ),
    };

    let dlg = adw::AlertDialog::builder()
        .heading(heading)
        .body(body_txt)
        .build();

    let box_list = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let checks: Rc<RefCell<Vec<(String, gtk::CheckButton)>>> = Rc::new(RefCell::new(Vec::new()));
    let orphan_checks: Rc<RefCell<Vec<(String, gtk::CheckButton)>>> = Rc::new(RefCell::new(Vec::new()));
    if report.categories.is_empty() {
        box_list.append(&plain_row("Temizlenecek öğe yok", "Sistem önbellekleri zaten temiz."));
    } else {
        for cat in &report.categories {
            let row = adw::ActionRow::builder()
                .title(&cat.title)
                .subtitle(format!("{} · {} · {}", format_bytes(cat.reclaimable_bytes), cat.description, cat.safety_note))
                .subtitle_lines(2)
                .build();
            let chk = gtk::CheckButton::builder()
                .active(cat.default_selected)
                .valign(gtk::Align::Center)
                .build();
            row.add_prefix(&chk);
            row.add_suffix(&make_pill(
                if cat.tier == CleanupTier::Safe { "Güvenli" } else { "Dikkatli" },
                if cat.tier == CleanupTier::Safe { "refit-pill-patch" } else { "refit-pill-hw" },
            ));
            checks.borrow_mut().push((cat.id.clone(), chk));
            box_list.append(&row);

            if cat.id == "pacman_orphans" && !cat.details.is_empty() {
                let exp = plain_expander(
                    &format!("Yetim Paketleri Tek Tek Seç ({} paket)", cat.details.len()),
                    "Varsayılan kapalıdır; yalnızca gerçekten kaldırmak istediğiniz paketleri işaretleyin.",
                );
                for pkg in &cat.details {
                    let pr = adw::ActionRow::builder().title(pkg).build();
                    let pchk = gtk::CheckButton::builder()
                        .active(false)
                        .valign(gtk::Align::Center)
                        .build();
                    pr.add_prefix(&pchk);
                    orphan_checks.borrow_mut().push((pkg.clone(), pchk));
                    exp.add_row(&pr);
                }
                box_list.append(&exp);
            } else if matches!(cat.id.as_str(), "pacman_build_orphans" | "haskell_bloat") && !cat.details.is_empty() {
                let exp = plain_expander(
                    &format!("Kaldırılacak Paketleri İncele ({} öğe)", cat.details.len()),
                    "Üstteki kategori seçildiğinde bu paketler ve kullanılmayan bağımlılıkları birlikte temizlenir.",
                );
                for pkg in &cat.details {
                    exp.add_row(&adw::ActionRow::builder().title(pkg).build());
                }
                box_list.append(&exp);
            }
        }
    }
    let scroller = gtk::ScrolledWindow::builder()
        .max_content_height(320)
        .propagate_natural_height(true)
        .child(&box_list)
        .build();
    dlg.set_extra_child(Some(&scroller));

    if let CleanupDialogMode::PreUpdate(_) = mode {
        dlg.add_response("skip", "Temizlemeden Güncelle");
    }
    dlg.add_response("cancel", "İptal");
    dlg.add_response("clean", accept_lbl);
    dlg.set_response_appearance("clean", adw::ResponseAppearance::Suggested);

    let mode_c = mode.clone();
    dlg.connect_response(None, move |_, resp| {
        if resp == "skip" {
            if let CleanupDialogMode::PreUpdate(ref items) = mode_c {
                let prev = state.borrow().snapshot.clone();
                spawn_single_or_batch_update(items.clone(), Some(prev), &poller, "Güncelleniyor…");
            }
        } else if resp == "clean" {
            let sel_cats: Vec<String> = checks
                .borrow()
                .iter()
                .filter(|&(_, c)| c.is_active())
                .map(|(id, _)| id.clone())
                .collect();
            let sel_orphans: Vec<String> = orphan_checks
                .borrow()
                .iter()
                .filter(|&(_, c)| c.is_active())
                .map(|(p, _)| p.clone())
                .collect();
            let pending = match &mode_c {
                CleanupDialogMode::PreUpdate(items) => Some(items.clone()),
                _ => None,
            };
            if sel_cats.is_empty() && sel_orphans.is_empty() && pending.is_none() {
                return;
            }
            spawn_cleanup_and_optional_update(settings.clone(), sel_cats, sel_orphans, pending, &state, &poller);
        }
    });
    dlg.present(Some(win));
}

pub fn spawn_single_or_batch_update(
    items: Vec<UpdateItem>,
    prev_snap: Option<refit_core::model::UpdateSnapshot>,
    poller: &PollerFn,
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
