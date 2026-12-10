// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::{gdk, glib};
use crate::helpers::*;
use crate::state::StreamMsg;
use crate::views::ViewCtx;
use refit_core::checkpoint::{build_rollback_plan, UpdateCheckpoint};
use refit_core::executor::{default_runs_dir, execute_rollback_streaming};
use refit_core::model::RunManifest;
use refit_core::rawlog::export_bug_report;
use std::fs;
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, checkpoints: &[UpdateCheckpoint], runs: &[RunManifest]) {
    ctx.detail_outer.set_visible(false);
    ctx.content_title.set_subtitle(&format!(
        "{} geri dönüş noktası · {} işlem kaydı",
        checkpoints.len(),
        runs.len()
    ));
    ctx.summary_lbl.set_label("Her sistem, geliştirici ve tema güncellemesi öncesinde otomatik geri dönüş noktası alınır");
    ctx.update_btn.set_sensitive(false);

    let cp_grp = adw::PreferencesGroup::builder()
        .title("Geri Dönüş Noktaları (Checkpoints)")
        .description("Sistem anlık görüntüsü (Snapper/Timeshift), .tar.zst tema/imleç yedekleri, Flatpak commit ve geliştirici sürümlerini önceki duruma döndürür.")
        .build();

    if checkpoints.is_empty() {
        cp_grp.add(&plain_row(
            "Henüz geri dönüş noktası yok",
            "İlk güncelleme çalıştırıldığında otomatik olarak oluşturulur.",
        ));
    } else {
        for cp in checkpoints {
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
            let win_c = ctx.window.clone();
            let poller = Rc::clone(&ctx.attach_poller);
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
    ctx.rich_box.append(&cp_grp);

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
            let lb_v = ctx.log_buf.clone();
            let bs_v = ctx.bottom_sheet.clone();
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
            let to_r = ctx.toast.clone();
            rep_btn.connect_clicked(move |_| {
                let dir = default_runs_dir().join(&run_id_r);
                if let Ok(md) = export_bug_report(&dir, true)
                    && let Some(disp) = gdk::Display::default()
                {
                    disp.clipboard().set_text(&md);
                    to_r.add_toast(adw::Toast::new("Gizlilik maskeli rapor panoya kopyalandı"));
                }
            });

            row.add_suffix(&view_btn);
            row.add_suffix(&rep_btn);
            run_grp.add(&row);
        }
    }
    ctx.rich_box.append(&run_grp);

    ctx.list_stack.set_visible_child_name("rich");
    (ctx.render_detail)(None);
}
