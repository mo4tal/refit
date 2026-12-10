// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::glib;
use crate::helpers::*;
use crate::state::UiState;
use crate::views::ViewCtx;
use refit_core::harmony::{apply_harmony_fix, HarmonyStatus};
use refit_core::model::UpdateSnapshot;
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, snap: &UpdateSnapshot, st: &UiState, q: &str) {
    ctx.detail_outer.set_visible(false);
    let hr = &snap.harmony_report;
    ctx.content_title.set_subtitle(&format!(
        "{}+ senaryo matrisi · {} doğrulandı · {} uyumsuzluk · {} öneri",
        hr.evaluated_scenarios, hr.ok_count, hr.drift_count, hr.advisory_count
    ));
    ctx.summary_lbl.set_label(
        "GDM/EDID/GTK4 165Hz akıcılığı, Xcursor boyut uyumu, GPU PCIe/ReBAR, Flatpak ~/.icons ve çekirdek sınırları",
    );
    ctx.update_btn.set_sensitive(false);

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
        let st_c = Rc::clone(&ctx.state);
        let tr_c = Rc::clone(&ctx.tr_slot);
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
        let st_m = Rc::clone(&ctx.state);
        let tr_m = Rc::clone(&ctx.tr_slot);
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
    ctx.rich_box.append(&ctrl_grp);

    let checks_grp = adw::PreferencesGroup::builder()
        .title("Canlı Katman Denetimi Sonuçları")
        .description("Bir kuralı genişleterek denetlenen tam dosya yollarını ve ölçülen ↔ beklenen değerleri inceleyin.")
        .build();

    if hr.checks.is_empty() {
        checks_grp.add(&plain_row("Sistem uyumu denetimi kapalı", ""));
    } else {
        for chk in hr.checks.iter().filter(|c| {
            q.is_empty()
                || c.title.to_lowercase().contains(q)
                || c.domain.to_lowercase().contains(q)
                || c.detail.to_lowercase().contains(q)
        }) {
            let exp = plain_expander(&chk.title, &format!("[{}] {}", chk.domain, chk.detail));

            if let (Some(fid), Some(flbl)) = (&chk.fix_id, &chk.fix_label) {
                let fix_btn = gtk::Button::builder()
                    .label(flbl)
                    .valign(gtk::Align::Center)
                    .css_classes(["suggested-action", "pill"])
                    .build();
                let fid_c = fid.clone();
                let to_c = ctx.toast.clone();
                let tr_c = Rc::clone(&ctx.tr_slot);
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
            let st_mute = Rc::clone(&ctx.state);
            let tr_mute = Rc::clone(&ctx.tr_slot);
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
    ctx.rich_box.append(&checks_grp);

    ctx.list_stack.set_visible_child_name("rich");
    (ctx.render_detail)(None);
}
