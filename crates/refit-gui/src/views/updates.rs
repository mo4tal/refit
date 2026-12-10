// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::pango;
use crate::helpers::*;
use crate::state::UiState;
use crate::views::ViewCtx;
use refit_core::model::{UpdateItem, UpdateSnapshot, VersionBump};
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, snap: &UpdateSnapshot, st: &UiState, q: &str, det_prov_cnt: usize, checkpoints_len: usize) {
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
                    checkpoints_len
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
            let sb_c = ctx.sidebar_list.clone();
            btn.connect_clicked(move |_| {
                if let Some(r) = sb_c.row_at_index(target_idx as i32) {
                    sb_c.select_row(Some(&r));
                }
            });
            insert_clean_flow_child(&flow, &btn);
        }
        ctx.overview_strip_box.append(&flow);
    }

    let filtered: Vec<&UpdateItem> = snap
        .items
        .iter()
        .filter(|i| st.category.matches(i))
        .filter(|i| {
            q.is_empty()
                || i.display_name.to_lowercase().contains(q)
                || i.raw_name.to_lowercase().contains(q)
                || i.provider.to_lowercase().contains(q)
        })
        .collect();

    let active_selected = filtered
        .iter()
        .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
        .count();
    ctx.content_title.set_subtitle(&if filtered.is_empty() {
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
        ctx.summary_lbl.set_label("Bekleyen güncelleme yok · Sisteminiz güncel");
    } else if total_dl > 0 {
        ctx.summary_lbl.set_label(&format!(
            "{active_selected} / {} güncelleme seçili · {} indirme",
            filtered.len(),
            format_bytes(total_dl)
        ));
    } else {
        ctx.summary_lbl.set_label(&format!("{active_selected} / {} güncelleme seçili", filtered.len()));
    }
    ctx.update_btn.set_sensitive(!st.applying && active_selected > 0 && snap.preflight.ok);

    if filtered.is_empty() {
        ctx.detail_outer.set_visible(false);
        if st.category == Category::All {
            ctx.pkg_listbox.set_visible(false);
            ctx.all_empty_card.set_visible(true);
            ctx.list_stack.set_visible_child_name("list");
        } else {
            ctx.list_stack.set_visible_child_name("empty");
        }
        (ctx.render_detail)(None);
        return;
    }

    if !st.detail_hidden_by_user && ctx.window.width() > 880 {
        ctx.detail_outer.set_visible(true);
    }

    ctx.pkg_listbox.set_visible(true);
    ctx.all_empty_card.set_visible(false);
    ctx.list_stack.set_visible_child_name("list");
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
            let st_c = Rc::clone(&ctx.state);
            let sum_c = ctx.summary_lbl.clone();
            let upd_c = ctx.update_btn.clone();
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
        ctx.pkg_listbox.append(&row);
    }

    let selected_item = st
        .selected_id
        .as_deref()
        .and_then(|id| filtered.iter().copied().find(|i| i.id == id))
        .or_else(|| filtered.first().copied());
    (ctx.render_detail)(selected_item);
}
