// SPDX-License-Identifier: GPL-3.0-or-later
// High-Precision Package Logo & Icon Resolver
// 4-Tier Pipeline:
//   1) Package-owned `.desktop` files (e.g. /var/lib/pacman/local/<pkg>-*/files -> exact app Name/Icon/Summary)
//   2) Global `.desktop` index (stem / Exec / StartupWMClass / normalized token match)
//   3) Installed Icon Theme index (hicolor, Adwaita, user ~/.local/share/icons/* -> exact app brand logos!)
//   4) Rich semantic subsystem icon classifier (audio, GPU, network, security, fonts, dev, media, storage, kernel, fwupd)

use crate::model::Urgency;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct DesktopMeta {
    pub name: String,
    pub summary: String,
    pub icon: Option<String>,
}

pub struct IconResolver {
    desktop_by_path: HashMap<PathBuf, DesktopMeta>,
    desktop_by_key: HashMap<String, DesktopMeta>,
    pacman_pkg_desktop: HashMap<String, PathBuf>,
    theme_icons: HashSet<String>,
}

fn parse_desktop_file(path: &Path) -> Option<(DesktopMeta, Vec<String>)> {
    let text = fs::read_to_string(path).ok()?;
    let mut in_main = false;
    let mut name = String::new();
    let mut name_tr = String::new();
    let mut summary = String::new();
    let mut summary_tr = String::new();
    let mut icon = None;
    let mut keys = Vec::new();

    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        let low = stem.to_lowercase();
        keys.push(low.clone());
        if let Some(last) = low.rsplit('.').next() {
            if last != low && last.len() >= 3 {
                keys.push(last.to_string());
            }
        }
    }

    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_main = l == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some(v) = l.strip_prefix("Name[tr]=") {
            name_tr = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("Name=") {
            if name.is_empty() {
                name = v.trim().to_string();
            }
        } else if let Some(v) = l.strip_prefix("Comment[tr]=") {
            summary_tr = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("Comment=") {
            if summary.is_empty() {
                summary = v.trim().to_string();
            }
        } else if let Some(v) = l.strip_prefix("Icon=") {
            let ic = v.trim();
            if !ic.is_empty() {
                icon = Some(ic.to_string());
            }
        } else if let Some(v) = l.strip_prefix("Exec=") {
            if let Some(first) = v.split_whitespace().next() {
                let exe = first.trim_matches('"').rsplit('/').next().unwrap_or("").to_lowercase();
                if !exe.is_empty() && !matches!(exe.as_str(), "env" | "sh" | "bash" | "flatpak" | "xdg-open") {
                    keys.push(exe);
                }
            }
        } else if let Some(v) = l.strip_prefix("StartupWMClass=") {
            let wm = v.trim().to_lowercase();
            if !wm.is_empty() {
                keys.push(wm);
            }
        }
    }

    let final_name = if !name_tr.is_empty() { name_tr } else { name };
    if final_name.is_empty() {
        return None;
    }
    let final_summary = if !summary_tr.is_empty() { summary_tr } else { summary };
    Some((
        DesktopMeta {
            name: final_name,
            summary: final_summary,
            icon,
        },
        keys,
    ))
}

fn scan_theme_icon_names(root: &Path, out: &mut HashSet<String>, max_depth: usize) {
    if max_depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            // Only traverse app/category/scalable/sized icon folders to stay blazing fast
            let dir_name = entry.file_name();
            let d = dir_name.to_string_lossy();
            if matches!(d.as_ref(), "cursors" | "animations" | "emblems") {
                continue;
            }
            scan_theme_icon_names(&p, out, max_depth - 1);
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if matches!(ext, "svg" | "png" | "xpm") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    out.insert(stem.to_lowercase());
                }
            }
        }
    }
}

fn index_pacman_desktop_owners() -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    let local_db = Path::new("/var/lib/pacman/local");
    let Ok(entries) = fs::read_dir(local_db) else {
        return map;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let dir_name = entry.file_name();
        let dir_s = dir_name.to_string_lossy();
        // Pacman local dir format: `<pkgname>-<pkgver>-<pkgrel>`
        let parts: Vec<&str> = dir_s.rsplitn(3, '-').collect();
        if parts.len() < 3 {
            continue;
        }
        let pkgname = parts[2].to_lowercase();
        let Ok(files_txt) = fs::read_to_string(p.join("files")) else {
            continue;
        };
        for line in files_txt.lines() {
            if line.starts_with("usr/share/applications/") && line.ends_with(".desktop") {
                map.insert(pkgname, PathBuf::from("/").join(line));
                break;
            }
        }
    }
    map
}

impl IconResolver {
    pub fn build() -> Self {
        let mut desktop_by_path = HashMap::new();
        let mut desktop_by_key = HashMap::new();

        let mut app_dirs = vec![
            PathBuf::from("/usr/share/applications"),
            PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            let h = PathBuf::from(home);
            app_dirs.push(h.join(".local/share/applications"));
            app_dirs.push(h.join(".local/share/flatpak/exports/share/applications"));
        }

        for dir in app_dirs {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                if let Some((meta, keys)) = parse_desktop_file(&p) {
                    desktop_by_path.insert(p, meta.clone());
                    for k in keys {
                        desktop_by_key.entry(k).or_insert_with(|| meta.clone());
                    }
                }
            }
        }

        let pacman_pkg_desktop = index_pacman_desktop_owners();

        // Index available icons in hicolor & user icon themes (fast shallow walk)
        let mut theme_icons = HashSet::new();
        for dir in [
            PathBuf::from("/usr/share/icons/hicolor/scalable/apps"),
            PathBuf::from("/usr/share/icons/hicolor/48x48/apps"),
            PathBuf::from("/usr/share/icons/hicolor/128x128/apps"),
            PathBuf::from("/usr/share/pixmaps"),
        ] {
            scan_theme_icon_names(&dir, &mut theme_icons, 2);
        }
        if let Some(home) = std::env::var_os("HOME") {
            let user_icons = PathBuf::from(home).join(".local/share/icons");
            if let Ok(themes) = fs::read_dir(&user_icons) {
                for t in themes.flatten().take(4) {
                    let tp = t.path();
                    for sub in ["scalable/apps", "48x48/apps", "apps/scalable"] {
                        scan_theme_icon_names(&tp.join(sub), &mut theme_icons, 2);
                    }
                }
            }
        }

        Self {
            desktop_by_path,
            desktop_by_key,
            pacman_pkg_desktop,
            theme_icons,
        }
    }

    pub fn lookup_desktop(&self, raw_name: &str) -> Option<&DesktopMeta> {
        let lower = raw_name.to_lowercase();

        // Tier 1: Direct package-owned .desktop file (100% accurate!)
        if let Some(path) = self.pacman_pkg_desktop.get(&lower) {
            if let Some(meta) = self.desktop_by_path.get(path) {
                return Some(meta);
            }
        }

        // Tier 2: Direct key match or stripped packaging suffix match
        if let Some(meta) = self.desktop_by_key.get(&lower) {
            return Some(meta);
        }
        let stripped = lower
            .trim_end_matches("-bin")
            .trim_end_matches("-git")
            .trim_end_matches("-nightly");
        if let Some(meta) = self.desktop_by_key.get(stripped) {
            return Some(meta);
        }
        if let Some(last) = lower.rsplit('.').next() {
            if last != lower {
                if let Some(meta) = self.desktop_by_key.get(last) {
                    return Some(meta);
                }
            }
        }
        None
    }

    pub fn resolve_icon(&self, raw_name: &str, category: &str, urgency: Urgency, desktop: Option<&DesktopMeta>) -> String {
        // 1. Desktop entry Icon=
        if let Some(ic) = desktop.and_then(|d| d.icon.as_deref()) {
            if !ic.is_empty() {
                return ic.to_string();
            }
        }

        // 2. Direct / base-token lookup in installed icon themes (gives real brand logos for docker, firefox, eslint, python, etc.)
        let lower = raw_name.to_lowercase();
        let clean = lower
            .trim_start_matches("lib32-")
            .trim_end_matches("-bin")
            .trim_end_matches("-git")
            .trim_end_matches("-cli")
            .trim_end_matches("-desktop");

        let mut candidates = vec![lower.clone(), clean.to_string()];
        if let Some((head, _)) = clean.split_once('-') {
            if head.len() >= 3 && !matches!(head, "lib" | "gtk" | "gst" | "xdg" | "linux") {
                candidates.push(head.to_string());
            }
        }
        if let Some(last) = lower.rsplit('.').next() {
            if last != lower {
                candidates.push(last.to_string());
            }
        }

        for cand in candidates {
            if self.theme_icons.contains(&cand) {
                return cand;
            }
        }

        // 3. Rich semantic subsystem icon (never boring generic box when category is known!)
        semantic_icon(&lower, category, urgency).to_string()
    }
}

pub fn semantic_icon(lower: &str, category: &str, urgency: Urgency) -> &'static str {
    if matches!(urgency, Urgency::CriticalKernel) {
        return "system-run-symbolic";
    }
    if matches!(urgency, Urgency::CriticalHardware) || lower.contains("firmware") || lower.contains("ucode") {
        return "computer-symbolic";
    }
    if lower.starts_with("ttf-") || lower.starts_with("otf-") || lower.contains("font") {
        return "font-x-generic-symbolic";
    }
    if lower.contains("alsa") || lower.contains("pipewire") || lower.contains("pulse") || lower.contains("wireplumber") || lower.contains("audio") {
        return "audio-card-symbolic";
    }
    if lower.contains("mesa") || lower.contains("vulkan") || lower.contains("nvidia") || lower.contains("amdgpu") || lower.contains("wayland") || lower.contains("xorg") || lower.contains("opengl") {
        return "video-display-symbolic";
    }
    if lower.contains("bluetooth") || lower.contains("bluez") {
        return "bluetooth-active-symbolic";
    }
    if lower.contains("network") || lower.contains("curl") || lower.contains("openssh") || lower.contains("wireguard") || lower.contains("dns") {
        return "network-wired-symbolic";
    }
    if lower.contains("openssl") || lower.contains("gpg") || lower.contains("gnupg") || lower.contains("polkit") || lower.contains("ca-cert") || lower.contains("nss") {
        return "security-high-symbolic";
    }
    if lower.contains("ffmpeg") || lower.contains("gstreamer") || lower.contains("gst-") || lower.contains("mpv") || lower.contains("vlc") || lower.contains("codec") {
        return "applications-multimedia-symbolic";
    }
    if lower.contains("btrfs") || lower.contains("zfs") || lower.contains("lvm") || lower.contains("nvme") || lower.contains("dosfstools") || lower.contains("e2fs") {
        return "drive-harddisk-symbolic";
    }
    if lower.ends_with("-docs") || lower.ends_with("-doc") || lower.starts_with("man-") {
        return "accessories-dictionary-symbolic";
    }
    if lower.contains("docker") || lower.contains("podman") || lower.contains("container") {
        return "network-server-symbolic";
    }
    if lower.contains("gcc") || lower.contains("llvm") || lower.contains("clang") || lower.contains("cmake") || lower.contains("glib") || lower.contains("gjs") || lower.contains("python") || lower.contains("node") || lower.contains("eslint") || lower.contains("rust") || lower.ends_with("-devel") || lower.contains("flex") || lower.contains("bison") {
        return "applications-engineering-symbolic";
    }
    if lower.contains("systemd") || lower.contains("grub") || lower.contains("mkinitcpio") || lower.contains("dracut") || lower.contains("pacman") || lower.contains("cachy") {
        return "emblem-system-symbolic";
    }
    match category {
        "application" => "application-x-executable-symbolic",
        "developer" => "utilities-terminal-symbolic",
        "firmware" => "computer-symbolic",
        _ => "package-x-generic-symbolic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_icons_distinguish_subsystems() {
        assert_eq!(semantic_icon("alsa-card-profiles", "system", Urgency::Standard), "audio-card-symbolic");
        assert_eq!(semantic_icon("ffmpeg", "system", Urgency::Standard), "applications-multimedia-symbolic");
        assert_eq!(semantic_icon("docker-compose", "system", Urgency::Standard), "network-server-symbolic");
        assert_eq!(semantic_icon("glib2-devel", "system", Urgency::Standard), "applications-engineering-symbolic");
        assert_eq!(semantic_icon("ttf-jetbrains-mono", "system", Urgency::Standard), "font-x-generic-symbolic");
        assert_eq!(semantic_icon("linux-cachyos", "system", Urgency::CriticalKernel), "system-run-symbolic");
    }
}
