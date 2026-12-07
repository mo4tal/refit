// SPDX-License-Identifier: GPL-3.0-or-later
// Declarative 42-Provider Universal Package Manager & Ecosystem Auto-Detection Catalog
// Probes binary/socket/profile/config/cache presence in < 3 ms with zero subprocess overhead.

use crate::preflight::{find_in_path, find_user_tool};
use crate::settings::RefitSettings;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCapability {
    #[default]
    ScanAndUpdate,
    CleanupOnly,
    DetectOnly,
}

impl ProviderCapability {
    pub fn label_tr(self) -> &'static str {
        match self {
            Self::ScanAndUpdate => "Tarama ve Güncelleme",
            Self::CleanupOnly => "Temizlik ve Bakım",
            Self::DetectOnly => "Yalnızca Algılama",
        }
    }
}

pub fn capability_for_provider(id: &str) -> ProviderCapability {
    match id {
        "flatpak-unused" => ProviderCapability::CleanupOnly,
        "asdf" | "volta" | "conda" => ProviderCapability::DetectOnly,
        _ => ProviderCapability::ScanAndUpdate,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OsSystem,
    AurHelper,
    UniversalApp,
    RuntimeManager,
    DeveloperLang,
    HardwareFirmware,
    DesktopAppearance,
}

impl ProviderKind {
    pub fn label_tr(self) -> &'static str {
        match self {
            Self::OsSystem => "İşletim Sistemi ve Atomik İmaj",
            Self::AurHelper => "Arch Kullanıcı Deposu (AUR)",
            Self::UniversalApp => "Evrensel Uygulama ve Konteyner",
            Self::RuntimeManager => "Çalışma Zamanı ve Araç Zinciri Yöneticisi",
            Self::DeveloperLang => "Geliştirici ve Dil Paket Yöneticisi",
            Self::HardwareFirmware => "Donanım ve Çevre Birimi Yazılımı",
            Self::DesktopAppearance => "Masaüstü İkon, Tema ve Yazı Tipi",
        }
    }
}

pub struct CatalogDef {
    pub id: &'static str,
    pub name: &'static str,
    pub kind: ProviderKind,
    pub probe_bins: &'static [&'static str],
    pub probe_paths: &'static [&'static str],
    pub config_candidates: &'static [&'static str],
    pub cache_candidates: &'static [&'static str],
    pub description: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: String,
    pub name: String,
    pub kind: ProviderKind,
    #[serde(default)]
    pub capability: ProviderCapability,
    pub detected: bool,
    pub enabled: bool,
    pub location: Option<String>,
    #[serde(default)]
    pub config_path: Option<String>,
    #[serde(default)]
    pub cache_path: Option<String>,
    pub description: String,
}

/// Complete registry of 43 supported package managers, immutable OS updaters, runtimes, firmware, and theme engines.
pub const PROVIDER_CATALOG: &[CatalogDef] = &[
    // --- 1..15: OS & Immutable System Package Managers ---
    CatalogDef {
        id: "pacman",
        name: "Pacman (Arch / CachyOS / Manjaro)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["checkupdates", "pacman"],
        probe_paths: &[],
        config_candidates: &["/etc/pacman.conf"],
        cache_candidates: &["/var/cache/pacman/pkg", "/var/lib/pacman/sync"],
        description: "Arch tabanlı dağıtımlar için resmi sistem paket yöneticisi (`checkupdates` izole veritabanı ile)",
    },
    CatalogDef {
        id: "paru",
        name: "Paru (AUR)",
        kind: ProviderKind::AurHelper,
        probe_bins: &["paru"],
        probe_paths: &[],
        config_candidates: &["~/.config/paru/paru.conf", "/etc/paru.conf"],
        cache_candidates: &["~/.cache/paru/clone"],
        description: "Rust tabanlı hızlı Arch User Repository (AUR) derleme ve güncelleme yardımcısı",
    },
    CatalogDef {
        id: "yay",
        name: "Yay (AUR)",
        kind: ProviderKind::AurHelper,
        probe_bins: &["yay"],
        probe_paths: &[],
        config_candidates: &["~/.config/yay/config.json"],
        cache_candidates: &["~/.cache/yay"],
        description: "Go tabanlı Arch User Repository (AUR) paket yöneticisi",
    },
    CatalogDef {
        id: "pikaur",
        name: "Pikaur (AUR)",
        kind: ProviderKind::AurHelper,
        probe_bins: &["pikaur"],
        probe_paths: &[],
        config_candidates: &["~/.config/pikaur.conf"],
        cache_candidates: &["~/.cache/pikaur"],
        description: "Minimal bağımlılıklı AUR derleme ve güncelleme aracı",
    },
    CatalogDef {
        id: "apt",
        name: "APT (Debian / Ubuntu / Mint / Pop!_OS)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["apt", "apt-get"],
        probe_paths: &[],
        config_candidates: &["/etc/apt/sources.list", "/etc/apt/sources.list.d"],
        cache_candidates: &["/var/cache/apt/archives"],
        description: "Debian ve Ubuntu ailesi sistem paket yöneticisi",
    },
    CatalogDef {
        id: "dnf5",
        name: "DNF5 (Fedora 41+ / Nobara / Ultramarine)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["dnf5"],
        probe_paths: &[],
        config_candidates: &["/etc/dnf/dnf.conf"],
        cache_candidates: &["/var/cache/libdnf5"],
        description: "Yeni nesil C++ tabanlı Fedora RPM paket yöneticisi",
    },
    CatalogDef {
        id: "dnf",
        name: "DNF4 / YUM (RHEL / Alma / Rocky)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["dnf"],
        probe_paths: &[],
        config_candidates: &["/etc/dnf/dnf.conf", "/etc/yum.repos.d"],
        cache_candidates: &["/var/cache/dnf"],
        description: "Kurumsal RPM tabanlı dağıtımlar için paket yöneticisi",
    },
    CatalogDef {
        id: "rpm-ostree",
        name: "rpm-ostree (Silverblue / Kinoite / Bazzite)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["rpm-ostree"],
        probe_paths: &[],
        config_candidates: &["/etc/rpm-ostreed.conf"],
        cache_candidates: &["/ostree/repo"],
        description: "Atomik / değişmez (immutable) Fedora ve Universal Blue imaj güncelleyici",
    },
    CatalogDef {
        id: "bootc",
        name: "bootc (Bootable Containers)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["bootc"],
        probe_paths: &[],
        config_candidates: &["/etc/containers/policy.json"],
        cache_candidates: &["/ostree/bootc"],
        description: "OCI konteyner tabanlı yeni nesil atomik işletim sistemi güncelleyici",
    },
    CatalogDef {
        id: "zypper",
        name: "Zypper (openSUSE Tumbleweed / Leap)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["zypper"],
        probe_paths: &[],
        config_candidates: &["/etc/zypp/zypp.conf"],
        cache_candidates: &["/var/cache/zypp"],
        description: "openSUSE yuvarlanan (dup) ve kararlı (Leap) paket yöneticisi",
    },
    CatalogDef {
        id: "xbps",
        name: "XBPS (Void Linux)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["xbps-install"],
        probe_paths: &[],
        config_candidates: &["/etc/xbps.d", "/usr/share/xbps.d"],
        cache_candidates: &["/var/cache/xbps"],
        description: "Void Linux ikili paket sistemi",
    },
    CatalogDef {
        id: "apk",
        name: "APK (Alpine / postmarketOS / Chimera)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["apk"],
        probe_paths: &["/sbin/apk"],
        config_candidates: &["/etc/apk/repositories"],
        cache_candidates: &["/var/cache/apk"],
        description: "Alpine Linux hafif ve hızlı paket yöneticisi",
    },
    CatalogDef {
        id: "emerge",
        name: "Portage / Emerge (Gentoo)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["emerge"],
        probe_paths: &["/usr/bin/emerge"],
        config_candidates: &["/etc/portage/make.conf"],
        cache_candidates: &["/var/cache/distfiles"],
        description: "Gentoo Linux kaynak tabanlı Portage paket yöneticisi",
    },
    CatalogDef {
        id: "eopkg",
        name: "eopkg (Solus)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["eopkg"],
        probe_paths: &[],
        config_candidates: &["/etc/eopkg/eopkg.conf"],
        cache_candidates: &["/var/cache/eopkg"],
        description: "Solus işletim sistemi paket yöneticisi",
    },
    CatalogDef {
        id: "nixos",
        name: "NixOS Sistem Nesli (nixos-rebuild)",
        kind: ProviderKind::OsSystem,
        probe_bins: &["nixos-rebuild"],
        probe_paths: &["/run/current-system/sw/bin/nixos-rebuild"],
        config_candidates: &["/etc/nixos/flake.nix", "/etc/nixos/configuration.nix"],
        cache_candidates: &["/nix/var/nix/profiles/system"],
        description: "Deklaratif ve atomik geri dönüşlü NixOS sistem güncelleyici",
    },

    // --- 16..23: Universal App, Container & Cross-Distro Package Managers ---
    CatalogDef {
        id: "flatpak",
        name: "Flatpak (Flathub ve Masaüstü Çalışma Zamanları)",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["flatpak"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/flatpak/overrides/global", "/var/lib/flatpak/repo/config"],
        cache_candidates: &["~/.local/share/flatpak", "/var/lib/flatpak"],
        description: "Kum havuzlu masaüstü uygulamaları, Mesa/Nvidia sürücü uzantıları ve GTK temaları",
    },
    CatalogDef {
        id: "flatpak-unused",
        name: "Flatpak Artık Çalışma Zamanı Temizleyici",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["flatpak"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/flatpak/repo/config"],
        cache_candidates: &["/var/lib/flatpak/runtime", "~/.local/share/flatpak/runtime"],
        description: "Hiçbir uygulama tarafından kullanılmayan eski GNOME/KDE/Mesa çalışma zamanlarını denetler",
    },
    CatalogDef {
        id: "snap",
        name: "Snap (snapd Unix Soketi)",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["snap"],
        probe_paths: &["/run/snapd.socket"],
        config_candidates: &["/var/lib/snapd/state.json"],
        cache_candidates: &["/var/lib/snapd/snaps"],
        description: "Doğrudan /run/snapd.socket üzerinden sorgulanan Snap paketleri",
    },
    CatalogDef {
        id: "brew",
        name: "Homebrew / Linuxbrew",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["brew"],
        probe_paths: &["/home/linuxbrew/.linuxbrew/bin/brew"],
        config_candidates: &["/home/linuxbrew/.linuxbrew/Homebrew"],
        cache_candidates: &["~/.cache/Homebrew"],
        description: "Dağıtım bağımsız kullanıcı alanı CLI formülleri",
    },
    CatalogDef {
        id: "nix",
        name: "Nix Kullanıcı Profili (nix profile / nix-env)",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["nix", "nix-env"],
        probe_paths: &["/nix/var/nix/profiles/default/bin/nix"],
        config_candidates: &["~/.config/nix/nix.conf", "/etc/nix/nix.conf"],
        cache_candidates: &["~/.cache/nix"],
        description: "Herhangi bir Linux dağıtımında çalışan Nix kullanıcı paketleri",
    },
    CatalogDef {
        id: "guix",
        name: "GNU Guix",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["guix"],
        probe_paths: &[],
        config_candidates: &["~/.config/guix/channels.scm"],
        cache_candidates: &["~/.cache/guix"],
        description: "Fonksiyonel ve işlemsel geri dönüşlü GNU Guix paket yöneticisi",
    },
    CatalogDef {
        id: "appimage",
        name: "AppImage ve Taşınabilir Uygulamalar",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["appimageupdatetool"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/refit/assets.json"],
        cache_candidates: &["~/Applications"],
        description: "~/Applications ve özel varlık kayıtlarındaki taşınabilir AppImage paketleri",
    },
    CatalogDef {
        id: "widevine",
        name: "Tarayıcı Widevine CDM Bileşen Güncelleyici",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["widevine-installer", "helium-widevine-update"],
        probe_paths: &[],
        config_candidates: &["~/.local/lib/WidevineCdm", "~/.config/net.imput.helium/WidevineCdm"],
        cache_candidates: &["~/.cache/widevine", "~/.local/share/helium-widevine"],
        description: "Yerel tarayıcı DRM / medya bileşenlerini sistem paketlerini bozmadan izole günceller",
    },
    CatalogDef {
        id: "antigravity",
        name: "Google Antigravity (Masaüstü Uygulaması & CLI)",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["antigravity", "agy"],
        probe_paths: &[
            "/opt/antigravity/antigravity",
            "/opt/Antigravity/antigravity",
            "/usr/lib/antigravity/antigravity",
            "/usr/share/antigravity/antigravity",
        ],
        config_candidates: &["~/.config/antigravity-flags.conf", "~/.gemini/antigravity-cli/settings.json"],
        cache_candidates: &["~/.cache/antigravity-updater"],
        description: "Google Antigravity 2.0 masaüstü uygulaması (dizin, .deb veya AppImage) ve agy CLI resmi güncelleme akışı",
    },
    CatalogDef {
        id: "gnome-extensions",
        name: "GNOME Shell Uzantıları (extensions.gnome.org)",
        kind: ProviderKind::UniversalApp,
        probe_bins: &["gnome-extensions"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/gnome-shell/extensions"],
        cache_candidates: &["~/.local/share/gnome-shell/extensions"],
        description: "Kullanıcıya kurulu GNOME Shell uzantılarını extensions.gnome.org API'si üzerinden denetler ve günceller",
    },

    // --- 24..27: Multi-Runtime & Toolchain Version Managers ---
    CatalogDef {
        id: "mise",
        name: "mise (Polyglot Çalışma Zamanı Yöneticisi)",
        kind: ProviderKind::RuntimeManager,
        probe_bins: &["mise"],
        probe_paths: &[],
        config_candidates: &["~/.config/mise/config.toml"],
        cache_candidates: &["~/.local/share/mise"],
        description: "Node, Python, Go, Rust, Java ve CLI araç sürümleri yöneticisi",
    },
    CatalogDef {
        id: "asdf",
        name: "asdf-vm",
        kind: ProviderKind::RuntimeManager,
        probe_bins: &["asdf"],
        probe_paths: &[],
        config_candidates: &["~/.tool-versions", "~/.asdfrc"],
        cache_candidates: &["~/.asdf"],
        description: "Eklenti tabanlı çoklu dil çalışma zamanı yöneticisi",
    },
    CatalogDef {
        id: "rustup",
        name: "Rustup (Rust Derleyici ve Araç Zinciri)",
        kind: ProviderKind::RuntimeManager,
        probe_bins: &["rustup"],
        probe_paths: &[],
        config_candidates: &["~/.rustup/settings.toml"],
        cache_candidates: &["~/.rustup/toolchains"],
        description: "Stable/Nightly Rust araç zinciri, clippy ve rust-analyzer güncelleyici",
    },
    CatalogDef {
        id: "volta",
        name: "Volta (JavaScript Araç Zinciri)",
        kind: ProviderKind::RuntimeManager,
        probe_bins: &["volta"],
        probe_paths: &[],
        config_candidates: &["~/.volta/tools/user/platform.json"],
        cache_candidates: &["~/.volta/tools/inventory"],
        description: "Hızlı Node/npm/yarn çalışma zamanı yöneticisi (~/.volta/bin)",
    },

    // --- 28..39: Developer & Language CLI Ecosystems ---
    CatalogDef {
        id: "bun",
        name: "Bun (Global Paketler ve Çalışma Zamanı)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["bun"],
        probe_paths: &[],
        config_candidates: &["~/.bun/install/global/package.json", "~/.bunfig.toml"],
        cache_candidates: &["~/.bun/install/cache"],
        description: "~/.bun/install/global altındaki global JavaScript/TypeScript araçları",
    },
    CatalogDef {
        id: "npm",
        name: "npm (Global Node.js Paketleri)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["npm"],
        probe_paths: &[],
        config_candidates: &["~/.npmrc"],
        cache_candidates: &["~/.npm"],
        description: "Sistem (/usr/lib) paketleriyle çakışmayan kullanıcı global npm araçları",
    },
    CatalogDef {
        id: "pnpm",
        name: "pnpm (Global Node.js Paketleri)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["pnpm"],
        probe_paths: &[],
        config_candidates: &["~/.config/pnpm/rc"],
        cache_candidates: &["~/.local/share/pnpm/store"],
        description: "İçerik adresli hızlı global Node.js paket yöneticisi",
    },
    CatalogDef {
        id: "yarn",
        name: "Yarn Global",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["yarn"],
        probe_paths: &[],
        config_candidates: &["~/.yarnrc", "~/.yarnrc.yml"],
        cache_candidates: &["~/.cache/yarn"],
        description: "Yarn klasik/berry global CLI araçları",
    },
    CatalogDef {
        id: "deno",
        name: "Deno Çalışma Zamanı",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["deno"],
        probe_paths: &[],
        config_candidates: &["~/.deno"],
        cache_candidates: &["~/.cache/deno"],
        description: "~/.deno/bin altındaki Deno çalışma zamanı güncelleyici",
    },
    CatalogDef {
        id: "cargo",
        name: "Cargo (Rust Crates.io İkilileri)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["cargo"],
        probe_paths: &[],
        config_candidates: &["~/.cargo/.crates2.json", "~/.cargo/config.toml"],
        cache_candidates: &["~/.cargo/registry"],
        description: "~/.cargo/.crates2.json içinde kayıtlı derlenmiş Rust CLI ikilileri",
    },
    CatalogDef {
        id: "uv",
        name: "uv (Python İzole CLI Araçları)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["uv"],
        probe_paths: &[],
        config_candidates: &["~/.config/uv/uv.toml", "~/.local/share/uv/tools"],
        cache_candidates: &["~/.cache/uv"],
        description: "Astral uv ile izole kurulmuş hızlı Python CLI araçları",
    },
    CatalogDef {
        id: "pipx",
        name: "pipx (Python Sanal Ortam Uygulamaları)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["pipx"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/pipx/venvs"],
        cache_candidates: &["~/.local/share/pipx/.cache"],
        description: "İzole sanal ortamlarda çalışan Python CLI uygulamaları",
    },
    CatalogDef {
        id: "conda",
        name: "Conda / Mamba / Micromamba",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["micromamba", "mamba", "conda"],
        probe_paths: &[],
        config_candidates: &["~/.condarc", "~/.mambarc"],
        cache_candidates: &["~/.conda/pkgs", "~/micromamba/pkgs"],
        description: "Veri bilimi ve Python/C++ ortam paket yöneticisi",
    },
    CatalogDef {
        id: "gem",
        name: "RubyGems (Kullanıcı Gem Araçları)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["gem"],
        probe_paths: &[],
        config_candidates: &["~/.gemrc"],
        cache_candidates: &["~/.local/share/gem", "~/.gem"],
        description: "Ruby global/kullanıcı CLI gem paketleri",
    },
    CatalogDef {
        id: "composer",
        name: "Composer Global (PHP CLI Araçları)",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["composer"],
        probe_paths: &[],
        config_candidates: &["~/.config/composer/composer.json"],
        cache_candidates: &["~/.cache/composer"],
        description: "~/.config/composer altındaki global PHP geliştirici araçları",
    },
    CatalogDef {
        id: "dotnet",
        name: ".NET Global Tools",
        kind: ProviderKind::DeveloperLang,
        probe_bins: &["dotnet"],
        probe_paths: &[],
        config_candidates: &["~/.dotnet/tools"],
        cache_candidates: &["~/.nuget/packages"],
        description: "~/.dotnet/tools altındaki global C#/.NET CLI araçları",
    },

    // --- 40..42: Hardware Firmware & Active/Installed Desktop Theme/Icon/Cursor/Font Engines ---
    CatalogDef {
        id: "fwupd",
        name: "fwupd / LVFS (UEFI, NVMe, USB, Kablosuz Alıcı ve Bluetooth)",
        kind: ProviderKind::HardwareFirmware,
        probe_bins: &["fwupdmgr"],
        probe_paths: &[],
        config_candidates: &["/etc/fwupd/fwupd.conf"],
        cache_candidates: &["/var/cache/fwupd", "/var/lib/fwupd"],
        description: "Anakart BIOS/UEFI, NVMe SSD, USB-C Dock, Logitech/Keychron alıcı ve çevre birimi yazılımları",
    },
    CatalogDef {
        id: "hatter",
        name: "Hatter Atomik İkon Sürüm Motoru (hatter-update)",
        kind: ProviderKind::DesktopAppearance,
        probe_bins: &["hatter-update"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/hatter/current/manifest.json"],
        cache_candidates: &["~/.local/share/hatter/releases"],
        description: "20 renk/Yaru varyantlı Hatter ikon ailesini atomik sembolik bağlarla güncelleyen yerel motor",
    },
    CatalogDef {
        id: "desktop-themes",
        name: "Evrensel İkon, İmleç (Xcursor), Tema ve Yazı Tipi Motoru",
        kind: ProviderKind::DesktopAppearance,
        probe_bins: &["gsettings", "fc-match"],
        probe_paths: &[],
        config_candidates: &["~/.local/share/icons", "~/.icons", "~/.local/share/themes"],
        cache_candidates: &["~/.local/share/refit/theme-backups"],
        description: "Aktif seçili ve kurulu tüm ikon, özel piksel boyutlu Xcursor imleç (`14px` vb.), GTK/Shell teması ve fontları Git SHA / sürüm arşiviyle denetler ve günceller",
    },
];

fn expand_home_candidate(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = raw.strip_prefix("~/") {
        home.map(|h| h.join(rest))
    } else {
        Some(PathBuf::from(raw))
    }
}

fn first_existing_candidate(candidates: &[&str], home: Option<&Path>) -> Option<String> {
    for &c in candidates {
        if let Some(p) = expand_home_candidate(c, home) {
            if p.exists() {
                return Some(p.display().to_string());
            }
        }
    }
    None
}

pub fn resolve_catalog_location(def: &CatalogDef) -> Option<PathBuf> {
    if def.id == "snap" {
        if Path::new("/run/snapd.socket").exists() {
            return Some(PathBuf::from("/run/snapd.socket"));
        }
        return None;
    }
    if def.id == "hatter" {
        if let Some(bin) = find_user_tool("hatter-update") {
            return Some(bin);
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let mf = home.join(".local/share/hatter/current/manifest.json");
            if mf.is_file() {
                return Some(mf);
            }
        }
        return None;
    }
    if def.id == "antigravity" {
        if let Some(install) = crate::antigravity::detect_antigravity_app() {
            return Some(install.location().to_path_buf());
        }
        if let Some(bin) = find_user_tool("agy").or_else(|| find_in_path("agy")) {
            return Some(bin);
        }
        return None;
    }
    if def.id == "appimage" {
        if let Some(bin) = find_user_tool("appimageupdatetool") {
            return Some(bin);
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let apps = home.join("Applications");
            if apps.is_dir() {
                return Some(apps);
            }
            let desktop_dir = home.join(".local/share/applications");
            if let Ok(entries) = std::fs::read_dir(&desktop_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("desktop") {
                        if let Ok(txt) = std::fs::read_to_string(&p) {
                            if txt.contains(".AppImage") || txt.contains(".appimage") {
                                return Some(desktop_dir);
                            }
                        }
                    }
                }
            }
        }
        return None;
    }
    if def.id == "gnome-extensions" {
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let ext_dir = home.join(".local/share/gnome-shell/extensions");
            if ext_dir.is_dir() {
                if let Some(bin) = find_user_tool("gnome-extensions").or_else(|| find_in_path("gnome-extensions")) {
                    return Some(bin);
                }
                return Some(ext_dir);
            }
        }
        return None;
    }
    for &p in def.probe_paths {
        let path = Path::new(p);
        if path.exists() {
            return Some(path.to_path_buf());
        }
    }
    for &b in def.probe_bins {
        if let Some(found) = find_user_tool(b).or_else(|| find_in_path(b)) {
            return Some(found);
        }
    }
    None
}

/// Fast-probes all 43 supported package managers & watchers (< 3 ms, zero child processes).
pub fn probe_all_providers(settings: &RefitSettings) -> Vec<ProviderStatus> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    PROVIDER_CATALOG
        .iter()
        .map(|def| {
            let loc = resolve_catalog_location(def);
            let sub_enabled = if def.id == "desktop-themes" {
                settings.is_provider_enabled(def.id)
                    && (settings.check_active_icon_theme
                        || settings.check_active_cursor_theme
                        || settings.check_active_gtk_shell_theme
                        || settings.check_active_fonts)
            } else {
                settings.is_provider_enabled(def.id)
            };
            ProviderStatus {
                id: def.id.to_string(),
                name: def.name.to_string(),
                kind: def.kind,
                capability: capability_for_provider(def.id),
                detected: loc.is_some(),
                enabled: sub_enabled,
                location: loc.map(|p| p.display().to_string()),
                config_path: first_existing_candidate(def.config_candidates, home.as_deref()),
                cache_path: first_existing_candidate(def.cache_candidates, home.as_deref()),
                description: def.description.to_string(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_covers_at_least_35_distinct_providers_and_probes_cleanly() {
        assert!(
            PROVIDER_CATALOG.len() >= 42,
            "Expected >=42 providers, got {}",
            PROVIDER_CATALOG.len()
        );
        let mut ids = std::collections::HashSet::new();
        for c in PROVIDER_CATALOG {
            assert!(ids.insert(c.id), "Duplicate provider id: {}", c.id);
        }
        let mut settings = RefitSettings::default();
        settings.set_provider_enabled("npm", false);
        let statuses = probe_all_providers(&settings);
        assert_eq!(statuses.len(), PROVIDER_CATALOG.len());
        let npm = statuses.iter().find(|s| s.id == "npm").unwrap();
        assert!(!npm.enabled);
    }
}
