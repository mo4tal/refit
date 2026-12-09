// SPDX-License-Identifier: GPL-3.0-or-later
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use refit_core::catalog::probe_all_providers;
use refit_core::cleanup::CleanupReport;
use refit_core::hardware::{HardwareAuditReport, HardwareDeviceEntry};
use refit_core::harmony::{HarmonyCheck, HarmonyReport, HarmonyStatus};
use refit_core::model::{PreflightReport, UpdateItem, UpdateSnapshot, Urgency};
use refit_core::naming::diff_versions;
use refit_core::settings::RefitSettings;
use refit_core::themes::ActiveThemeStatus;
pub use refit_core::util::format_bytes;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

pub const APP_ID: &str = "dev.mo4tal.Refit.Gui";
pub const REFIT_LOGO_SVG: &[u8] = include_bytes!("../../../packaging/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg");

pub const APP_CSS: &str = r#"
.refit-pill {
    border-radius: 99px;
    padding: 2px 9px;
    font-size: 0.78em;
    font-weight: 700;
    font-feature-settings: "tnum";
}
.refit-pill-hw {
    background-color: alpha(@warning_bg_color, 0.22);
    color: @warning_color;
}
.refit-pill-major {
    background-color: alpha(@error_bg_color, 0.20);
    color: @error_color;
}
.refit-pill-minor {
    background-color: alpha(@accent_bg_color, 0.18);
    color: @accent_color;
}
.refit-pill-patch {
    background-color: alpha(@success_bg_color, 0.18);
    color: @success_color;
}
.refit-pill-muted {
    background-color: alpha(currentColor, 0.08);
    opacity: 0.76;
}
.refit-sidebar-card {
    border-radius: 14px;
    padding: 11px 12px;
    background-color: alpha(currentColor, 0.045);
    border: 1px solid alpha(currentColor, 0.10);
}
.refit-status-dot {
    min-width: 8px;
    min-height: 8px;
    border-radius: 99px;
}
.refit-status-dot-ok {
    background-color: @success_color;
}
.refit-status-dot-warn {
    background-color: @warning_color;
}
.refit-status-dot-err {
    background-color: @error_color;
}
.refit-mini-bar trough {
    min-height: 5px;
    border-radius: 99px;
    background-color: alpha(currentColor, 0.10);
}
.refit-mini-bar progress {
    min-height: 5px;
    border-radius: 99px;
    background-color: @accent_bg_color;
}
.refit-mini-bar-warn progress {
    background-color: @warning_bg_color;
}
.refit-mini-bar-err progress {
    background-color: @error_bg_color;
}
.refit-sidebar-link-btn {
    padding: 4px 6px;
    border-radius: 8px;
    font-weight: 500;
}
.refit-sidebar-link-btn:hover {
    background-color: alpha(currentColor, 0.06);
}
.refit-lock-note {
    border-radius: 10px;
    padding: 8px 10px;
    background-color: alpha(@warning_bg_color, 0.12);
    border: 1px solid alpha(@warning_bg_color, 0.25);
}
flowbox.refit-clean-flow > flowboxchild,
flowbox.refit-clean-flow > flowboxchild:hover,
flowbox.refit-clean-flow > flowboxchild:active,
flowbox.refit-clean-flow > flowboxchild:hover:active,
flowbox.refit-clean-flow > flowboxchild:focus,
flowbox.refit-clean-flow > flowboxchild:focus-visible,
flowbox.refit-clean-flow > flowboxchild:selected,
flowbox.refit-clean-flow > flowboxchild:drop(active) {
    background: transparent;
    background-color: transparent;
    background-image: none;
    border: none;
    border-radius: 0;
    box-shadow: none;
    outline: none;
    padding: 0;
    margin: 0;
    min-width: 0;
    min-height: 0;
}
button.refit-overview-card {
    border-radius: 14px;
    padding: 12px 14px;
    background-image: none;
    background-color: alpha(currentColor, 0.04);
    border: 1px solid alpha(currentColor, 0.09);
    box-shadow: none;
    transition: background-color 140ms ease, border-color 140ms ease;
}
button.refit-overview-card:hover {
    background-color: alpha(@accent_bg_color, 0.10);
    border-color: alpha(@accent_bg_color, 0.30);
}
button.refit-overview-card:active {
    background-color: alpha(@accent_bg_color, 0.16);
    border-color: alpha(@accent_bg_color, 0.40);
}
.refit-detail-hero {
    border-radius: 16px;
    padding: 16px;
    background-color: alpha(currentColor, 0.04);
    border: 1px solid alpha(currentColor, 0.09);
}
.refit-log-view {
    font-family: monospace;
    font-size: 0.88em;
    padding: 12px;
}
.refit-sheet-toolbar {
    border-top: 1px solid alpha(currentColor, 0.12);
}
.refit-bottom-bar {
    padding: 10px 16px;
    border-top: 1px solid alpha(currentColor, 0.10);
}
.refit-progress-box {
    padding: 8px 16px;
    border-bottom: 1px solid alpha(currentColor, 0.08);
}
"#;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Category {
    All,
    Hardware,
    System,
    Applications,
    Developer,
    ThemesAndAssets,
    AppsAndCleanup,
    Harmony,
    ProvidersCatalog,
    History,
}

pub const ALL_CATEGORIES: [Category; 10] = [
    Category::All,
    Category::Hardware,
    Category::System,
    Category::Applications,
    Category::Developer,
    Category::ThemesAndAssets,
    Category::AppsAndCleanup,
    Category::Harmony,
    Category::ProvidersCatalog,
    Category::History,
];

impl Category {
    pub fn index(self) -> i32 {
        ALL_CATEGORIES.iter().position(|&c| c == self).unwrap_or(0) as i32
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::All => "Tümü",
            Self::Hardware => "Donanım ve Sürücüler",
            Self::System => "Sistem",
            Self::Applications => "Uygulamalar",
            Self::Developer => "Geliştirici",
            Self::ThemesAndAssets => "İkon, Tema ve Fontlar",
            Self::AppsAndCleanup => "Uygulamalar ve Bakım",
            Self::Harmony => "Sistem Uyumu",
            Self::ProvidersCatalog => "Paket Yöneticileri",
            Self::History => "Geçmiş ve Geri Dönüş",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::All => "software-update-available-symbolic",
            Self::Hardware => "computer-symbolic",
            Self::System => "package-x-generic-symbolic",
            Self::Applications => "application-x-executable-symbolic",
            Self::Developer => "utilities-terminal-symbolic",
            Self::ThemesAndAssets => "preferences-desktop-appearance-symbolic",
            Self::AppsAndCleanup => "user-trash-symbolic",
            Self::Harmony => "emblem-default-symbolic",
            Self::ProvidersCatalog => "view-grid-symbolic",
            Self::History => "document-open-recent-symbolic",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::All => "Bekleyen tüm güncellemeler ve canlı sistem özeti",
            Self::Hardware => "Donanım yazılımları (firmware), bağlı cihaz telemetrisi ve sürücü kontrolleri",
            Self::System => "İşletim sistemi çekirdeği ve temel sistem paketleri",
            Self::Applications => "Flatpak, Snap ve masaüstü uygulamaları",
            Self::Developer => "Cargo, Bun, npm, uv, Rustup gibi geliştirici araçları",
            Self::ThemesAndAssets => "İkon paketleri, özel boyutlu imleçler, GTK temaları ve yazı tipleri",
            Self::AppsAndCleanup => "Keşfedilen uygulamalar, upstream radar, kısayol onarımı ve güvenli disk temizliği",
            Self::Harmony => "Ekran yenileme hızı, GPU, imleç ve sistem ayarlarının uyumluluk denetimi",
            Self::ProvidersCatalog => "Bu sistemde kurulu ve desteklenen paket kaynaklarını ve temizlik politikalarını yönetin",
            Self::History => "Otomatik güncelleme yedekleri, geri dönüş noktaları ve işlem kayıtları",
        }
    }

    pub fn matches(self, item: &UpdateItem) -> bool {
        match self {
            Self::All => true,
            Self::Hardware => matches!(item.urgency, Urgency::CriticalHardware | Urgency::CriticalKernel),
            Self::System => item.category == "system",
            Self::Applications => item.category == "application" && item.provider != "desktop-themes",
            Self::Developer => item.category == "developer",
            Self::ThemesAndAssets => item.provider == "desktop-themes",
            Self::AppsAndCleanup | Self::Harmony | Self::ProvidersCatalog | Self::History => false,
        }
    }
}

pub fn assets_config_path() -> PathBuf {
    refit_core::paths::default_assets_path()
}

pub fn build_refit_logo(size: i32) -> gtk::Image {
    let bytes = glib::Bytes::from_static(REFIT_LOGO_SVG);
    if let Ok(tex) = gdk::Texture::from_bytes(&bytes) {
        let img = gtk::Image::from_paintable(Some(&tex));
        img.set_pixel_size(size);
        return img;
    }
    let img = gtk::Image::from_icon_name(APP_ID);
    img.set_pixel_size(size);
    img
}

pub fn ensure_icon_search_paths(theme: &gtk::IconTheme) {
    let mut existing: HashSet<PathBuf> = theme.search_path().into_iter().collect();
    let mut candidates = vec![
        PathBuf::from("/var/lib/flatpak/exports/share/icons"),
        PathBuf::from("/usr/share/pixmaps"),
        PathBuf::from("/usr/share/icons"),
    ];
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.insert(0, home.join(".local/share/icons"));
        candidates.insert(1, home.join(".icons"));
        candidates.insert(2, home.join(".local/share/flatpak/exports/share/icons"));
    }
    for dir in candidates {
        if dir.is_dir() && !existing.contains(&dir) {
            theme.add_search_path(&dir);
            existing.insert(dir);
        }
    }
}

pub fn build_icon(icon_name: &str, size: i32) -> gtk::Image {
    let img = if icon_name.starts_with('/') && std::path::Path::new(icon_name).is_file() {
        let gicon = gio::FileIcon::new(&gio::File::for_path(icon_name));
        gtk::Image::from_gicon(&gicon)
    } else if !icon_name.is_empty() {
        if let Some(display) = gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&display);
            if theme.has_icon(icon_name) {
                gtk::Image::from_icon_name(icon_name)
            } else {
                let sym = format!("{icon_name}-symbolic");
                if theme.has_icon(&sym) {
                    gtk::Image::from_icon_name(&sym)
                } else {
                    gtk::Image::from_icon_name("package-x-generic-symbolic")
                }
            }
        } else {
            gtk::Image::from_icon_name(icon_name)
        }
    } else {
        gtk::Image::from_icon_name("package-x-generic-symbolic")
    };
    img.set_pixel_size(size);
    img
}

pub fn provider_label_tr(provider: &str) -> String {
    match provider {
        "pacman" => "Pacman (Sistem Deposu)".into(),
        "paru" => "Paru (AUR)".into(),
        "yay" => "Yay (AUR)".into(),
        "pikaur" => "Pikaur (AUR)".into(),
        "apt" => "APT (Sistem Deposu)".into(),
        "dnf5" | "dnf" => "DNF (Sistem Deposu)".into(),
        "zypper" => "Zypper (Sistem Deposu)".into(),
        "flatpak" | "flatpak-unused" => "Flatpak Uygulama Mağazası".into(),
        "snap" => "Snap Uygulama Mağazası".into(),
        "antigravity" => "Google Antigravity (App & CLI)".into(),
        "fwupd" => "LVFS Donanım Yazılımı (fwupd)".into(),
        "desktop-themes" => "Görünüm, İkon ve İmleç Motoru".into(),
        "hatter" => "Hatter İkon Motoru".into(),
        "cargo" => "Cargo (Rust Araçları)".into(),
        "bun" => "Bun (JS/TS Araçları)".into(),
        "npm" | "pnpm" | "yarn" => format!("{provider} (Node.js Araçları)"),
        "uv" | "pipx" => format!("{provider} (Python Araçları)"),
        "rustup" => "Rustup (Rust Derleyici)".into(),
        other => other.to_string(),
    }
}

pub fn category_label_tr(category: &str, provider: &str) -> &'static str {
    if provider == "desktop-themes" || provider == "hatter" {
        return "Görünüm Paketi";
    }
    match category {
        "firmware" => "Donanım Yazılımı",
        "system" => "Sistem Paketi",
        "application" => "Masaüstü Uygulaması",
        "developer" => "Geliştirici Aracı",
        _ => "Paket",
    }
}

pub fn format_epoch_tr(epoch: u64) -> String {
    if epoch == 0 {
        return "—".into();
    }
    if let Ok(dt) = glib::DateTime::from_unix_local(epoch as i64)
        && let Ok(s) = dt.format("%d.%m.%Y %H:%M") {
            return s.to_string();
        }
    epoch.to_string()
}

pub fn run_mode_label_tr(mode: &str) -> &'static str {
    match mode {
        "silent" => "Arka Plan",
        "gui" => "Uygulama",
        "tui" => "Terminal",
        "rollback" => "Geri Dönüş",
        _ => "İşlem",
    }
}

pub fn run_status_tr(status: &str) -> (&'static str, &'static str) {
    match status {
        "success" => ("Başarılı", "refit-pill-patch"),
        "partial" => ("Kısmi Uyarı", "refit-pill-hw"),
        "failed" | "error" | "blocked_lock" => ("Hata", "refit-pill-major"),
        "cancelled" => ("İptal Edildi", "refit-pill-muted"),
        _ => ("Tamamlandı", "refit-pill-muted"),
    }
}

pub fn clean_ui_text(text: &str) -> String {
    if text.contains('`') {
        text.replace('`', "")
    } else {
        text.to_string()
    }
}

pub fn hardware_cat_icon(cat: &str) -> &'static str {
    match cat {
        "display" | "gpu" => "video-display-symbolic",
        "storage" => "drive-harddisk-solidstate-symbolic",
        "wireless_receiver" | "network" => "network-wireless-symbolic",
        "audio" => "audio-headphones-symbolic",
        "input" => "input-keyboard-symbolic",
        "bluetooth" => "bluetooth-active-symbolic",
        _ => "computer-symbolic",
    }
}

pub fn theme_role_icon(role: &str) -> &'static str {
    match role {
        "cursor_theme" => "input-mouse-symbolic",
        "ui_font" | "monospace_font" | "user_font" => "font-x-generic-symbolic",
        _ => "preferences-desktop-appearance-symbolic",
    }
}

pub fn source_kind_label_tr(kind: &str) -> &'static str {
    match kind {
        "hatter_managed" => "Hatter Atomik Sürüm Motoru (20 Varyant Sembolik Bağ)",
        "release_archive" => "GitHub Sürüm Arşivi (.tar.gz / .zip)",
        "source_tarball" => "GitHub Kaynak Arşivi + Git Blob SHA-1",
        "git_repo" => "Yerel Git Deposu (.git)",
        "system_package" => "Dağıtım Sistem Paketi",
        "generated_local" => "Dinamik Yerel Üretim (Korunuyor)",
        "user_local" => "Kullanıcı Klasörü",
        "builtin" => "Yerleşik Masaüstü Varsayılanı",
        _ => "Yerel Kaynak",
    }
}

pub fn make_pill(text: &str, cls: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .valign(gtk::Align::Center)
        .css_classes(["refit-pill", cls])
        .build()
}

pub fn plain_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let r = adw::ActionRow::new();
    r.set_use_markup(false);
    r.set_title(&clean_ui_text(title));
    if !subtitle.is_empty() {
        r.set_subtitle(&clean_ui_text(subtitle));
    }
    r
}

pub fn plain_switch(title: &str, subtitle: &str, active: bool) -> adw::SwitchRow {
    let r = adw::SwitchRow::new();
    r.set_use_markup(false);
    r.set_title(&clean_ui_text(title));
    if !subtitle.is_empty() {
        r.set_subtitle(&clean_ui_text(subtitle));
    }
    r.set_active(active);
    r
}

pub fn plain_expander(title: &str, subtitle: &str) -> adw::ExpanderRow {
    let r = adw::ExpanderRow::new();
    r.set_use_markup(false);
    r.set_title(&clean_ui_text(title));
    if !subtitle.is_empty() {
        r.set_subtitle(&clean_ui_text(subtitle));
    }
    r
}

pub fn detail_kv_row(key: &str, value: &str) -> gtk::ListBoxRow {
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 3);
    vbox.set_margin_top(9);
    vbox.set_margin_bottom(9);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);

    let k_lbl = gtk::Label::builder()
        .label(key)
        .halign(gtk::Align::Start)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .css_classes(["dim-label", "caption", "heading"])
        .build();
    let v_lbl = gtk::Label::builder()
        .label(if value.is_empty() { "—" } else { value })
        .halign(gtk::Align::Start)
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .selectable(true)
        .build();

    vbox.append(&k_lbl);
    vbox.append(&v_lbl);

    gtk::ListBoxRow::builder()
        .activatable(false)
        .selectable(false)
        .focusable(false)
        .child(&vbox)
        .build()
}

pub fn insert_clean_flow_child(flow: &gtk::FlowBox, child: &impl IsA<gtk::Widget>) {
    flow.insert(child, -1);
    if let Some(fc) = child.parent().and_downcast::<gtk::FlowBoxChild>() {
        fc.set_focusable(false);
    }
}

pub fn describe_reboot_reason() -> String {
    if let Ok(running_raw) = fs::read_to_string("/proc/sys/kernel/osrelease") {
        let running = running_raw.trim();
        if !running.is_empty() && !std::path::Path::new("/usr/lib/modules").join(running).is_dir() {
            let mut installed: Vec<String> = fs::read_dir("/usr/lib/modules")
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| !n.contains("lts") || running.contains("lts"))
                .collect();
            installed.sort();
            if let Some(newest) = installed.last() {
                return format!(
                    "Yeniden başlatma gerekiyor: bellekte {running} çalışıyor, diskte yeni {newest} çekirdeği kurulu"
                );
            }
            return format!(
                "Yeniden başlatma gerekiyor: çalışan çekirdek ({running}) güncellendi ve eski modül dizini kaldırıldı"
            );
        }
    }
    "Bekleyen çekirdek veya donanım güncellemeleri için yeniden başlatma gerekiyor".into()
}

pub fn open_local_folder(path_str: &str) {
    let p = std::path::Path::new(path_str);
    let target = if p.is_file() {
        p.parent().unwrap_or(p)
    } else {
        p
    };
    if target.exists() {
        let uri = glib::filename_to_uri(target, None).ok();
        if let Some(u) = uri {
            let _ = gio::AppInfo::launch_default_for_uri(&u, None::<&gio::AppLaunchContext>);
        }
    }
}

pub fn empty_snapshot(settings: &RefitSettings) -> UpdateSnapshot {
    UpdateSnapshot {
        generated_at_epoch: 0,
        scan_duration_ms: 0,
        detected_providers: Vec::new(),
        items: Vec::new(),
        errors: Vec::new(),
        reboot_required: false,
        preflight: refit_core::preflight::run_preflight(),
        provider_catalog: probe_all_providers(settings),
        active_themes: Vec::new(),
        hardware_audit: HardwareAuditReport::default(),
        harmony_report: HarmonyReport::default(),
        discovered_apps: Vec::new(),
        upstream_advisories: Vec::new(),
        cleanup_report: CleanupReport::default(),
    }
}

pub fn mock_snapshot(settings: &RefitSettings) -> UpdateSnapshot {
    let mk = |id: &str,
              prov: &str,
              cat: &str,
              raw: &str,
              disp: &str,
              sum: &str,
              icon: &str,
              old_v: &str,
              new_v: &str,
              dl: u64,
              urg: Urgency,
              sel: bool| {
        let vdiff = diff_versions(old_v, new_v);
        UpdateItem {
            id: id.into(),
            provider: prov.into(),
            category: cat.into(),
            sub_group: None,
            raw_name: raw.into(),
            display_name: disp.into(),
            name_source: "appstream".into(),
            summary: sum.into(),
            icon_name: icon.into(),
            current_version: old_v.into(),
            new_version: new_v.into(),
            version_bump: vdiff.bump,
            version_diff: vdiff,
            download_bytes: dl,
            installed_delta_bytes: 0,
            urgency: urg,
            requires_reboot: matches!(urg, Urgency::CriticalHardware | Urgency::CriticalKernel),
            selectable: sel,
            held: false,
            advisories: Vec::new(),
        }
    };

    let home_prefix = std::env::var("HOME").unwrap_or_default();
    let scrub = |opt: Option<String>| -> Option<String> {
        opt.map(|s| {
            if !home_prefix.is_empty() && s.starts_with(&home_prefix) {
                format!("~{}", &s[home_prefix.len()..])
            } else {
                s
            }
        })
    };
    let mut clean_catalog = probe_all_providers(settings);
    for p in &mut clean_catalog {
        p.location = scrub(p.location.take());
        p.config_path = scrub(p.config_path.take());
        p.cache_path = scrub(p.cache_path.take());
    }

    UpdateSnapshot {
        generated_at_epoch: 0,
        scan_duration_ms: 380,
        detected_providers: vec![
            "pacman".into(),
            "paru".into(),
            "fwupd".into(),
            "flatpak".into(),
            "bun".into(),
            "npm".into(),
            "cargo".into(),
            "rustup".into(),
            "desktop-themes".into(),
        ],
        items: vec![
            mk(
                "fwupd:uefi",
                "fwupd",
                "firmware",
                "uefi-system-firmware",
                "UEFI System Firmware",
                "Anakart AGESA / PCIe kararlılık ve güvenlik yamaları",
                "computer-symbolic",
                "1.12.0",
                "1.14.0",
                16_800_000,
                Urgency::CriticalHardware,
                true,
            ),
            mk(
                "pacman:linux",
                "pacman",
                "system",
                "linux",
                "Linux Kernel",
                "Çekirdek imajı, DRM/KMS ve donanım sürücü modülleri",
                "system-run-symbolic",
                "6.14.1-1",
                "6.14.2-1",
                138_400_000,
                Urgency::CriticalKernel,
                false,
            ),
            mk(
                "pacman:mesa",
                "pacman",
                "system",
                "mesa",
                "Mesa 3D Graphics Library",
                "RADV / ANV Vulkan ve OpenGL grafik sürücüleri",
                "video-display-symbolic",
                "25.0.2-1",
                "25.0.3-1",
                24_600_000,
                Urgency::Standard,
                false,
            ),
            mk(
                "desktop-themes:bibata-mock",
                "desktop-themes",
                "application",
                "op:7b2241726368697665496e7374616c6c223a7b227468656d655f6e616d65223a224269626174612d4d6f6465726e2d4963652d3134222c227461726765745f646972223a227e2f2e69636f6e732f4269626174612d4d6f6465726e2d4963652d3134222c22646f776e6c6f61645f75726c223a2268747470733a2f2f6769746875622e636f6d2f66756c3165352f4269626174615f437572736f722f72656c65617365732f646f776e6c6f61642f76322e302e372f4269626174612d4d6f6465726e2d4963652e7461722e787a222c22736f757263655f7265706f5f75726c223a2268747470733a2f2f6769746875622e636f6d2f66756c3165352f4269626174615f437572736f72222c226e65775f76657273696f6e223a2276322e302e37222c226e65775f636f6d6d6974223a6e756c6c7d7d",
                "Bibata-Modern-Ice-14",
                "İmleç (Xcursor) Paketi · özel 14×14 px kareler otomatik sentezlenir",
                "preferences-desktop-appearance-symbolic",
                "v2.0.6",
                "v2.0.7",
                4_200_000,
                Urgency::Standard,
                true,
            ),
            mk(
                "cargo:ripgrep",
                "cargo",
                "developer",
                "ripgrep",
                "Ripgrep (rg)",
                "Cargo global Rust CLI ikilisi",
                "utilities-terminal-symbolic",
                "14.1.0",
                "14.1.1",
                0,
                Urgency::Standard,
                true,
            ),
            mk(
                "bun:typescript",
                "bun",
                "developer",
                "typescript",
                "TypeScript Compiler",
                "Bun global geliştirici aracı",
                "utilities-terminal-symbolic",
                "5.7.3",
                "5.8.2",
                0,
                Urgency::Standard,
                true,
            ),
        ],
        errors: Vec::new(),
        reboot_required: false,
        preflight: PreflightReport {
            ok: true,
            root_free_bytes: 148 * 1024 * 1024 * 1024,
            root_total_bytes: 512 * 1024 * 1024 * 1024,
            boot_free_bytes: Some(1536 * 1024 * 1024),
            boot_total_bytes: Some(2048 * 1024 * 1024),
            low_battery_warning: false,
            active_locks: Vec::new(),
            snapshot_tool: Some("snapper".into()),
            reboot_required: false,
            pending_config_files: Vec::new(),
            warnings: Vec::new(),
        },
        provider_catalog: clean_catalog,
        active_themes: vec![
            ActiveThemeStatus {
                role: "cursor_theme".into(),
                role_label: "İmleç (Cursor) Paketi".into(),
                active_name: "Bibata-Modern-Ice-14".into(),
                is_active: true,
                resolved_path: Some("~/.icons/Bibata-Modern-Ice-14".into()),
                source_kind: "release_archive".into(),
                owner_detail: "GitHub Release · ful1e5/Bibata_Cursor".into(),
                current_version: "v2.0.6".into(),
                latest_version: Some("v2.0.7".into()),
                update_available: true,
                suggested_upstream_url: Some("https://github.com/ful1e5/Bibata_Cursor".into()),
                inherits: Vec::new(),
                missing_inherits: Vec::new(),
                variants: Vec::new(),
                cursor_sizes: vec![14, 22, 24, 28, 32, 48, 64, 96],
                file_count: 96,
                cache_valid: true,
                update_item_id: Some("desktop-themes:bibata-mock".into()),
            },
            ActiveThemeStatus {
                role: "icon_theme".into(),
                role_label: "İkon Paketi Ailesi".into(),
                active_name: "Papirus-Dark".into(),
                is_active: true,
                resolved_path: Some("~/.local/share/icons/Papirus-Dark".into()),
                source_kind: "git_repo".into(),
                owner_detail: "Git SHA-1 Doğrulamalı · PapirusDevelopmentTeam".into(),
                current_version: "a48c91e2".into(),
                latest_version: Some("a48c91e2".into()),
                update_available: false,
                suggested_upstream_url: Some("https://github.com/PapirusDevelopmentTeam/papirus-icon-theme".into()),
                inherits: vec!["Papirus".into(), "Adwaita".into(), "hicolor".into()],
                missing_inherits: Vec::new(),
                variants: vec!["Papirus-Dark".into(), "Papirus-Light".into(), "Papirus".into()],
                cursor_sizes: Vec::new(),
                file_count: 4000,
                cache_valid: true,
                update_item_id: None,
            },
            ActiveThemeStatus {
                role: "ui_font".into(),
                role_label: "Arayüz Yazı Tipi".into(),
                active_name: "Adwaita Sans".into(),
                is_active: true,
                resolved_path: Some("/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf".into()),
                source_kind: "system_package".into(),
                owner_detail: "adwaita-fonts (sistem paketi)".into(),
                current_version: "48.2-1".into(),
                latest_version: None,
                update_available: false,
                suggested_upstream_url: None,
                inherits: Vec::new(),
                missing_inherits: Vec::new(),
                variants: Vec::new(),
                cursor_sizes: Vec::new(),
                file_count: 1,
                cache_valid: true,
                update_item_id: None,
            },
        ],
        hardware_audit: HardwareAuditReport {
            devices: vec![
                HardwareDeviceEntry {
                    id: "pci:0000:03:00.0".into(),
                    name: "AMD Radeon RX 7800 XT (Navi 32)".into(),
                    connection_type: "PCIe / Anakart".into(),
                    category: "gpu".into(),
                    vendor_product_id: "1002:747e".into(),
                    driver: Some("amdgpu".into()),
                    firmware_version: None,
                    battery_percent: None,
                    connected: true,
                    fwupd_supported: false,
                    status: "ok".into(),
                    note: "Çekirdek sürücüsü aktif: amdgpu · Vulkan RADV & VA-API hazır".into(),
                    details: vec![
                        ("PCIe Hat Genişliği ve Hızı".into(), "Anlık: 16.0 GT/s PCIe ×16 · Maksimum: 16.0 GT/s PCIe ×16".into()),
                        ("Video Belleği (VRAM)".into(), "1.84 GiB kullanılan / 16.00 GiB toplam".into()),
                        ("Resizable BAR / SAM".into(), "Etkin (16.00 GiB CPU görünür)".into()),
                        ("GPU Sıcaklığı".into(), "41.0 °C".into()),
                    ],
                },
                HardwareDeviceEntry {
                    id: "drm:card1-DP-1".into(),
                    name: "DELL AW2724DM (DP-1)".into(),
                    connection_type: "Ekran Bağlantısı (DRM)".into(),
                    category: "display".into(),
                    vendor_product_id: "DP-1".into(),
                    driver: Some("DRM/KMS (card1)".into()),
                    firmware_version: None,
                    battery_percent: None,
                    connected: true,
                    fwupd_supported: false,
                    status: "ok".into(),
                    note: "Konnektör aktif (DP-1) · EDID doğrulandı · Doğal çözünürlük 2560x1440".into(),
                    details: vec![
                        ("Fiziksel Panel Boyutu".into(), "60×34 cm (~27.0\")".into()),
                        ("DRM Çözünürlük Modları".into(), "2560x1440, 1920x1080".into()),
                    ],
                },
                HardwareDeviceEntry {
                    id: "pci:0000:04:00.0".into(),
                    name: "Samsung SSD 990 PRO 1TB (NVMe PCIe)".into(),
                    connection_type: "NVMe / PCIe Depolama".into(),
                    category: "storage".into(),
                    vendor_product_id: "144d:a80c".into(),
                    driver: Some("nvme".into()),
                    firmware_version: Some("4B2QJXD7".into()),
                    battery_percent: None,
                    connected: true,
                    fwupd_supported: true,
                    status: "ok".into(),
                    note: "LVFS / fwupd üzerinden doğrudan güncellenebilir".into(),
                    details: vec![
                        ("NVMe Firmware Sürümü".into(), "4B2QJXD7".into()),
                        ("NVMe Sıcaklığı".into(), "36.8 °C".into()),
                        ("Kapasite".into(), "931.51 GiB".into()),
                    ],
                },
                HardwareDeviceEntry {
                    id: "usb:1-4:046d:c548".into(),
                    name: "Logitech Bolt USB Receiver".into(),
                    connection_type: "Kablosuz 2.4GHz Alıcı".into(),
                    category: "wireless_receiver".into(),
                    vendor_product_id: "046d:c548".into(),
                    driver: Some("usbhid".into()),
                    firmware_version: Some("05.02".into()),
                    battery_percent: Some(90),
                    connected: true,
                    fwupd_supported: true,
                    status: "ok".into(),
                    note: "LVFS / fwupd üzerinden doğrudan güncellenebilir".into(),
                    details: vec![
                        ("USB Hat Hızı".into(), "12 Mbps (USB Tam Hız · HID 1000Hz)".into()),
                        ("Güç Yönetimi (Autosuspend)".into(), "on (Kesintisiz Tam Yoklama)".into()),
                    ],
                },
                HardwareDeviceEntry {
                    id: "bt:AA:BB:CC:10:20:30".into(),
                    name: "Sony WH-1000XM5".into(),
                    connection_type: "Bluetooth".into(),
                    category: "audio".into(),
                    vendor_product_id: "AA:BB:CC:10:20:30".into(),
                    driver: Some("BlueZ / PipeWire-BlueZ5".into()),
                    firmware_version: None,
                    battery_percent: Some(85),
                    connected: true,
                    fwupd_supported: false,
                    status: "ok".into(),
                    note: "Aktif Bluetooth bağlantısı (A2DP / Handsfree hazır)".into(),
                    details: vec![
                        ("Desteklenen Profiller".into(), "Audio Sink, Handsfree, A/V Remote Control".into()),
                    ],
                },
            ],
            driver_diagnostics: Vec::new(),
        },
        harmony_report: HarmonyReport {
            evaluated_scenarios: 2416,
            ok_count: 26,
            drift_count: 0,
            advisory_count: 2,
            checks: vec![
                HarmonyCheck {
                    id: "desktop-flatpak-harmony".into(),
                    domain: "Masaüstü & Görünüm".into(),
                    title: "Flatpak Uygulamaları Yerel İmleç (`~/.icons`) Paketlerini Göremiyor Olabilir".into(),
                    status: HarmonyStatus::Advisory,
                    detail: "Yerel ikon/imleç dizinleriniz dolu ancak Flatpak `xdg-data/icons:ro` ve `~/.icons:ro` okuma izinleri tam tanımlı değil.".into(),
                    fix_id: Some("sync-flatpak-themes".into()),
                    fix_label: Some("Flatpak İkon ve İmleç Erişimini Eşitle".into()),
                    inspected_paths: vec!["~/.local/share/flatpak/overrides/global".into()],
                    current_vs_expected: "Eksik salt-okunur bağ: xdg-data/icons:ro / ~/.icons:ro".into(),
                },
                HarmonyCheck {
                    id: "display-login-hz-sync".into(),
                    domain: "Ekran & Yenileme Hızı".into(),
                    title: "GDM Giriş Ekranı ve Oturum Yenileme Hızı Senkronize (DP-1 2560×1440 @ 165.00 Hz)".into(),
                    status: HarmonyStatus::VerifiedOk,
                    detail: "Oturum açılışında 60Hz→165Hz modeset görüntü kesintisi oluşmaz.".into(),
                    fix_id: None,
                    fix_label: None,
                    inspected_paths: vec!["~/.config/monitors.xml".into(), "/var/lib/gdm/.config/monitors.xml".into()],
                    current_vs_expected: "Oturum: 165.00 Hz == GDM: 165.00 Hz".into(),
                },
                HarmonyCheck {
                    id: "display-edid-max-hz-check".into(),
                    domain: "Ekran & Yenileme Hızı".into(),
                    title: "Monitör EDID Donanım Kapasitesi Tam Kullanımda (DP-1 · 165 Hz)".into(),
                    status: HarmonyStatus::VerifiedOk,
                    detail: "EDID zamanlama tablosu maksimum 165 Hz bildiriyor; masaüstü tam kapasitede çalışıyor.".into(),
                    fix_id: None,
                    fix_label: None,
                    inspected_paths: vec!["/sys/class/drm/card1-DP-1/edid".into()],
                    current_vs_expected: "Aktif: 165.00 Hz / EDID Tavanı: 165 Hz".into(),
                },
                HarmonyCheck {
                    id: "desktop-cursor-size-sync".into(),
                    domain: "Masaüstü & Görünüm".into(),
                    title: "Aktif İmleç (`Bibata-Modern-Ice-14`) `14px` Doğal Boyutla Tam Uyumlu".into(),
                    status: HarmonyStatus::VerifiedOk,
                    detail: "GSettings `cursor-size=14` değeri imleç ikilisindeki doğal kare boyutlarıyla birebir örtüşüyor.".into(),
                    fix_id: None,
                    fix_label: None,
                    inspected_paths: vec!["~/.icons/Bibata-Modern-Ice-14/cursors/default".into()],
                    current_vs_expected: "Seçili: 14px ∈ Mevcut: [14, 22, 24, 28, 32, 48, 64, 96] px".into(),
                },
                HarmonyCheck {
                    id: "gpu-resizable-bar-check".into(),
                    domain: "GPU & Grafik Yığını".into(),
                    title: "GPU Resizable BAR / SAM Etkin (16.0 GiB Tam Erişim)".into(),
                    status: HarmonyStatus::VerifiedOk,
                    detail: "İşlemci ekran kartının tüm VRAM adres alanına tek seferde erişebiliyor.".into(),
                    fix_id: None,
                    fix_label: None,
                    inspected_paths: vec!["/sys/bus/pci/devices/0000:03:00.0/mem_info_vis_vram_total".into()],
                    current_vs_expected: "Görünür BAR: 16.00 GiB / Toplam VRAM: 16.00 GiB".into(),
                },
            ],
        },
        discovered_apps: Vec::new(),
        upstream_advisories: Vec::new(),
        cleanup_report: CleanupReport::default(),
    }
}

pub fn capture_window_png(win: &adw::ApplicationWindow, out_path: &std::path::Path) -> Result<(), String> {
    if let Some(parent) = out_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let paintable = gtk::WidgetPaintable::new(Some(win));
    let w = paintable.intrinsic_width().max(1);
    let h = paintable.intrinsic_height().max(1);
    let snap = gtk::Snapshot::new();
    gdk::prelude::PaintableExt::snapshot(&paintable, &snap, w as f64, h as f64);
    let node = snap.to_node().ok_or_else(|| "sahne düğümü oluşturulamadı".to_string())?;
    let renderer = win.renderer().ok_or_else(|| "GSK işleyicisi hazır değil".to_string())?;
    let tex = renderer.render_texture(&node, None);
    tex.save_to_png(out_path).map_err(|e| e.to_string())
}

pub fn dedup_assets(list: &mut Vec<refit_core::assets::CustomAssetSpec>) {
    let mut seen = std::collections::HashSet::new();
    list.retain(|a| seen.insert((a.name.trim().to_lowercase(), a.target_dir.clone())));
}
