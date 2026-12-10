// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::glib;
use crate::helpers::*;
use crate::state::{CleanupDialogMode, UiState};
use crate::views::{present_cleanup_dialog, ViewCtx};
use refit_core::cleanup::CleanupTier;
use refit_core::discovery::{repair_app_desktop_entries, OwnershipKind};
use refit_core::model::UpdateSnapshot;
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, snap: &UpdateSnapshot, st: &UiState, q: &str) {
    ctx.detail_outer.set_visible(false);
    let cr = &snap.cleanup_report;
    ctx.content_title.set_subtitle(&format!(
        "{} keşfedilen uygulama · {} güvenli temizlenebilir alan",
        snap.discovered_apps.len(),
        format_bytes(cr.total_safe_bytes)
    ));
    ctx.summary_lbl.set_label("Paket yöneticisi dışı uygulamalar, kısayol onarımı, upstream radar ve geri dönüş güvenli disk bakımı");
    ctx.update_btn.set_sensitive(false);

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
        let win_c = ctx.window.clone();
        let rep_c = cr.clone();
        let st_c = Rc::clone(&ctx.state);
        let pol_c = Rc::clone(&ctx.attach_poller);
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
    ctx.rich_box.append(&clean_grp);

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
    ctx.rich_box.append(&radar_grp);

    let apps_grp = adw::PreferencesGroup::builder()
        .title("Keşfedilen Kurulu Uygulamalar")
        .description("AppImage, taşınabilir ikililer, sistem deposu ve 3. parti uygulamaların sahiplik ve yapılandırma denetimi.")
        .build();
    let filtered_apps: Vec<_> = snap
        .discovered_apps
        .iter()
        .filter(|a| {
            q.is_empty()
                || a.name.to_lowercase().contains(q)
                || a.id.to_lowercase().contains(q)
                || a.provider_label.to_lowercase().contains(q)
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
            let toast_c = ctx.toast.clone();
            let tr_c = Rc::clone(&ctx.tr_slot);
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
            let win_c = ctx.window.clone();
            let st_c = Rc::clone(&ctx.state);
            let tr_c = Rc::clone(&ctx.tr_slot);
            let toast_c = ctx.toast.clone();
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
    ctx.rich_box.append(&apps_grp);

    ctx.list_stack.set_visible_child_name("rich");
    (ctx.render_detail)(None);
}
