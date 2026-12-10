// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use crate::helpers::*;
use crate::state::UiState;
use crate::views::{spawn_single_or_batch_update, ViewCtx};
use refit_core::assets::save_assets_config;
use refit_core::model::{UpdateItem, UpdateSnapshot};
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, snap: &UpdateSnapshot, st: &UiState, q: &str) {
    ctx.detail_outer.set_visible(false);
    let theme_upd_items: Vec<UpdateItem> = snap
        .items
        .iter()
        .filter(|i| i.provider == "desktop-themes")
        .cloned()
        .collect();
    ctx.content_title.set_subtitle(&format!(
        "{} görünüm paketi incelendi · {} güncelleme hazır · {} özel varlık",
        snap.active_themes.len(),
        theme_upd_items.len(),
        st.assets.len()
    ));
    ctx.summary_lbl.set_label(
        "Seçili ve kurulu tüm ikon, özel boyutlu imleç (14px vb.), tema ve yazı tipleri denetlenir",
    );
    let active_theme_count = theme_upd_items
        .iter()
        .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
        .count();
    ctx.update_btn.set_sensitive(!st.applying && active_theme_count > 0);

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
            let poller_c = Rc::clone(&ctx.attach_poller);
            let st_one = Rc::clone(&ctx.state);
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
        ctx.rich_box.append(&ready_grp);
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
        let st_c = Rc::clone(&ctx.state);
        let tr_c = Rc::clone(&ctx.tr_slot);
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
    ctx.rich_box.append(&tog_grp);

    let act_grp = adw::PreferencesGroup::builder()
        .title("Aktif Seçili ve Kurulu Görünüm Paketleri — Teknik Denetçi")
        .description("Bir satırı genişleterek disk yolunu, gömülü Xcursor piksel boyutlarını, Inherits miras zincirini, önbellek durumunu ve kaynak URL eşlemesini yönetin.")
        .build();

    if snap.active_themes.is_empty() {
        act_grp.add(&plain_row("Tüm görünüm izleyicileri kapalı veya sorgulanamadı", ""));
    } else {
        for th in snap.active_themes.iter().filter(|t| {
            q.is_empty()
                || t.active_name.to_lowercase().contains(q)
                || t.role_label.to_lowercase().contains(q)
                || t.owner_detail.to_lowercase().contains(q)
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

            let mut added_action_btn = false;
            if let Some(ref uid) = th.update_item_id
                && let Some(matched_item) = snap.items.iter().find(|i| &i.id == uid).cloned()
            {
                let upd_now = gtk::Button::builder()
                    .label("Denetle ve Güncelle")
                    .tooltip_text("Önce son kez denetler, ardından günceller ve sonucu doğrular")
                    .valign(gtk::Align::Center)
                    .css_classes(["suggested-action", "pill"])
                    .sensitive(!st.applying)
                    .build();
                let poller_c = Rc::clone(&ctx.attach_poller);
                let st_upd = Rc::clone(&ctx.state);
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
                let st_u = Rc::clone(&ctx.state);
                let tr_u = Rc::clone(&ctx.tr_slot);
                let to_u = ctx.toast.clone();
                let win_u = ctx.window.clone();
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
    ctx.rich_box.append(&act_grp);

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
            let st_d = Rc::clone(&ctx.state);
            let ra_d = Rc::clone(&ctx.ra_slot);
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
    ctx.rich_box.append(&custom_grp);

    ctx.list_stack.set_visible_child_name("rich");
    (ctx.render_detail)(None);
}
