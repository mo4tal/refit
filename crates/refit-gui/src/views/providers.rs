// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::glib;
use crate::helpers::*;
use crate::state::UiState;
use crate::views::ViewCtx;
use refit_core::catalog::{probe_all_providers, ProviderKind};
use refit_core::model::UpdateSnapshot;
use refit_core::settings::{CleanupPolicy, PostCleanupPolicy, RefitSettings};
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, snap: &UpdateSnapshot, st: &UiState, q: &str) {
    ctx.detail_outer.set_visible(false);
    let det_cnt = snap.provider_catalog.iter().filter(|p| p.detected).count();
    let en_cnt = snap.provider_catalog.iter().filter(|p| p.detected && p.enabled).count();
    let missing_cnt = snap.provider_catalog.len().saturating_sub(det_cnt);
    ctx.content_title.set_subtitle(&format!(
        "{} bu sistemde kurulu ({} etkin) · toplam {} ekosistem desteklenir",
        det_cnt,
        en_cnt,
        snap.provider_catalog.len()
    ));
    ctx.summary_lbl.set_label("Yalnızca bilgisayarınızda kurulu kaynaklar taranır; temizlik ve keşif politikalarını buradan yönetebilirsiniz");
    ctx.update_btn.set_sensitive(false);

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
        let st_c = Rc::clone(&ctx.state);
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
        let st_c = Rc::clone(&ctx.state);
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
        let st_c = Rc::clone(&ctx.state);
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
        "AUR Derleme Bağımlılıklarını İş Bitince Sil (--removemake)",
        "Derleme sırasında geçici indirilen makedepends paketlerini (GHC/Haskell, Meson, Vala, CMake vb.) kurulum tamamlanınca otomatik kaldırır",
        st.settings.remove_aur_makedepends,
        Box::new(|s, v| s.remove_aur_makedepends = v),
    );
    add_policy_switch(
        "Güncelleme Sonrası Boşa Çıkan Geçici Bağımlılıkları Otomatik Sil",
        "Güncelleme sırasında artık hiçbir paketin kullanmadığı yeni --asdeps bağımlılıkları otomatik temizler (mevcut yetimlere ve dkms'e dokunmaz)",
        st.settings.auto_prune_new_orphans,
        Box::new(|s, v| s.auto_prune_new_orphans = v),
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
    ctx.rich_box.append(&pol_grp);

    let groups = [
        ProviderKind::OsSystem,
        ProviderKind::AurHelper,
        ProviderKind::UniversalApp,
        ProviderKind::RuntimeManager,
        ProviderKind::DeveloperLang,
        ProviderKind::HardwareFirmware,
        ProviderKind::DesktopAppearance,
    ];

    let installed_matches = snap.provider_catalog.iter().any(|p| {
        p.detected
            && (q.is_empty()
                || p.name.to_lowercase().contains(q)
                || p.id.to_lowercase().contains(q)
                || p.description.to_lowercase().contains(q))
    });
    if installed_matches {
        for gkind in groups {
            let grp_items: Vec<_> = snap
                .provider_catalog
                .iter()
                .filter(|p| p.detected && p.kind == gkind)
                .filter(|p| {
                    q.is_empty()
                        || p.name.to_lowercase().contains(q)
                        || p.id.to_lowercase().contains(q)
                        || p.description.to_lowercase().contains(q)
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
                let st_c = Rc::clone(&ctx.state);
                let ra_c = Rc::clone(&ctx.ra_slot);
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
            ctx.rich_box.append(&grp);
        }
    }

    let not_installed: Vec<_> = snap
        .provider_catalog
        .iter()
        .filter(|p| !p.detected)
        .filter(|p| {
            q.is_empty()
                || p.name.to_lowercase().contains(q)
                || p.id.to_lowercase().contains(q)
                || p.description.to_lowercase().contains(q)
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
        ctx.rich_box.append(&other_grp);
    }

    ctx.list_stack.set_visible_child_name("rich");
    (ctx.render_detail)(None);
}
