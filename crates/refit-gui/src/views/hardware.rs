// SPDX-License-Identifier: GPL-3.0-or-later

use adw::prelude::*;
use gtk::gdk;
use crate::helpers::*;
use crate::state::UiState;
use crate::views::ViewCtx;
use refit_core::model::{UpdateItem, UpdateSnapshot};
use std::rc::Rc;

pub fn render(ctx: &ViewCtx, snap: &UpdateSnapshot, st: &UiState, q: &str) {
    ctx.detail_outer.set_visible(false);
    let hw_updates: Vec<&UpdateItem> = snap
        .items
        .iter()
        .filter(|i| Category::Hardware.matches(i))
        .collect();
    ctx.content_title.set_subtitle(&format!(
        "{} güncelleme · {} bağlı donanım · {} sürücü uyarısı",
        hw_updates.len(),
        snap.hardware_audit.devices.len(),
        snap.hardware_audit.driver_diagnostics.len()
    ));
    ctx.summary_lbl.set_label("Ekran DRM/EDID, GPU VRAM/PCIe, NVMe FW, USB 2.4GHz ve Bluetooth telemetrisi");
    let active_hw_count = hw_updates
        .iter()
        .filter(|i| !i.held && !st.unchecked_ids.contains(&i.id))
        .count();
    ctx.update_btn.set_sensitive(!st.applying && active_hw_count > 0 && snap.preflight.ok);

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
        let st_c = Rc::clone(&ctx.state);
        let tr_c = Rc::clone(&ctx.tr_slot);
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
        let st_c = Rc::clone(&ctx.state);
        let tr_c = Rc::clone(&ctx.tr_slot);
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
    ctx.rich_box.append(&tog_grp);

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
        ctx.rich_box.append(&fw_grp);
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
    ctx.rich_box.append(&drv_grp);

    let dev_grp = adw::PreferencesGroup::builder()
        .title("Algılanan Donanımlar — Düşük Seviye Telemetri Denetçisi")
        .description("Herhangi bir cihaza tıklayarak PCIe hat genişliğini, VRAM/Resizable BAR durumunu, sıcaklığı, EDID modlarını, NVMe firmware sürümünü veya USB hızını açın.")
        .build();

    for dev in snap.hardware_audit.devices.iter().filter(|d| {
        q.is_empty()
            || d.name.to_lowercase().contains(q)
            || d.connection_type.to_lowercase().contains(q)
            || d.vendor_product_id.to_lowercase().contains(q)
            || d.details.iter().any(|(k, v)| k.to_lowercase().contains(q) || v.to_lowercase().contains(q))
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
        let to_cp = ctx.toast.clone();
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
    ctx.rich_box.append(&dev_grp);

    ctx.list_stack.set_visible_child_name("rich");
    (ctx.render_detail)(None);
}
