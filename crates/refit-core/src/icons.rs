// SPDX-License-Identifier: GPL-3.0-or-later
// High-Precision Package Logo & Icon Resolver (6-Tier Case-Preserving Pipeline)
//   1) Package-owned `.desktop` & icon files (`/var/lib/pacman/local/<pkg>-*/files`)
//   2) Global `.desktop` index (stem / Exec / AppImage slug / StartupWMClass / normalized token)
//   3) Active icon theme (`gsettings` / `gtk-4.0` + `Inherits=` chain, following symlinks!)
//   4) System/User `hicolor`, Flatpak exports, `/usr/share/pixmaps`, & AppStream `/usr/share/swcatalog/icons`
//   5) Reverse-DNS last-segment recovery (`Icon=imagemagick` -> `org.imagemagick.ImageMagick`)
//   6) Theme-verified mimetype & rich semantic subsystem icons (0 broken `image-missing` icons)

use crate::model::Urgency;
use crate::preflight::{find_in_path, run_cmd_timeout};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct DesktopMeta {
    pub name: String,
    pub summary: String,
    pub icon: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedThemeIcon {
    pub canonical_name: String,
    pub file_path: PathBuf,
    pub in_standard_theme: bool,
}

pub struct IconResolver {
    desktop_by_path: HashMap<PathBuf, DesktopMeta>,
    desktop_by_key: HashMap<String, DesktopMeta>,
    pacman_pkg_desktop: HashMap<String, PathBuf>,
    pacman_pkg_icon: HashMap<String, (String, PathBuf)>,
    theme_icons: HashMap<String, ResolvedThemeIcon>,
    rdns_last_seg: HashMap<String, ResolvedThemeIcon>,
}

fn extract_exec_slug(exec_raw: &str) -> Option<String> {
    let trimmed = exec_raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bin = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else {
        let mut parts = trimmed.split_whitespace();
        let first = parts.next().unwrap_or("");
        if first == "env" {
            parts.find(|t| !t.contains('=')).unwrap_or("")
        } else {
            first
        }
    };
    let exe = bin.rsplit('/').next().unwrap_or("").to_lowercase();
    if exe.is_empty() || matches!(exe.as_str(), "env" | "sh" | "bash" | "flatpak" | "xdg-open") {
        return None;
    }
    Some(exe)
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
            if let Some(exe) = extract_exec_slug(v) {
                keys.push(exe.clone());
                if exe.ends_with(".appimage") {
                    if let Some(slug) = exe.split(['-', '_']).next() {
                        if slug.len() >= 3 {
                            keys.push(slug.to_string());
                        }
                    }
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

/// Generates normalized lookup keys for package/app IDs (`appimage:solidcraft`, `@google/gemini-cli`, etc.).
pub fn normalize_lookup_keys(raw_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };

    let lower = raw_name.trim().to_lowercase();
    push(lower.clone());

    let mut base = lower.as_str();
    for prefix in [
        "appimage:",
        "standalone:",
        "pkg:",
        "flatpak:system:",
        "flatpak:user:",
        "flatpak:",
    ] {
        if let Some(rest) = base.strip_prefix(prefix) {
            base = rest;
            push(base.to_string());
            break;
        }
    }

    if let Some((_scope, unscoped)) = base.split_once('/') {
        if base.starts_with('@') && !unscoped.is_empty() {
            push(unscoped.to_string());
            if let Some((head, _)) = unscoped.split_once('-') {
                if head.len() >= 3 {
                    push(head.to_string());
                }
            }
        }
    }

    let mut stripped = base.trim_start_matches("lib32-");
    for suffix in ["-bin", "-git", "-nightly", "-cli", "-desktop", "-app", "-headers", "-common", "-data"] {
        if let Some(s) = stripped.strip_suffix(suffix) {
            if s.len() >= 2 {
                stripped = s;
            }
        }
    }
    push(stripped.to_string());

    if let Some((head, _)) = stripped.split_once('-') {
        if head.len() >= 3 && !matches!(head, "lib" | "gtk" | "gst" | "xdg" | "linux" | "haskell" | "python") {
            push(head.to_string());
        }
    }

    if let Some(last) = base.rsplit('.').next() {
        if last != base && last.len() >= 3 {
            push(last.to_string());
        }
    }

    out
}

fn detect_active_icon_theme() -> String {
    if let Some(gs) = find_in_path("gsettings") {
        if let Ok(out) = run_cmd_timeout(
            &gs,
            &["get", "org.gnome.desktop.interface", "icon-theme"],
            None,
            Duration::from_millis(800),
        ) {
            if out.status.success() {
                let v = String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .trim_matches('\'')
                    .trim_matches('"')
                    .to_string();
                if !v.is_empty() && !v.starts_with('@') {
                    return v;
                }
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [".config/gtk-4.0/settings.ini", ".config/gtk-3.0/settings.ini"] {
            if let Ok(txt) = fs::read_to_string(home.join(rel)) {
                for line in txt.lines() {
                    if let Some((k, v)) = line.trim().split_once('=') {
                        if k.trim() == "gtk-icon-theme-name" {
                            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                            if !val.is_empty() {
                                return val;
                            }
                        }
                    }
                }
            }
        }
    }
    "Adwaita".to_string()
}

fn find_theme_dir(name: &str, home: Option<&Path>) -> Option<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(h) = home {
        dirs.push(h.join(".local/share/icons").join(name));
        dirs.push(h.join(".icons").join(name));
    }
    dirs.push(PathBuf::from("/usr/local/share/icons").join(name));
    dirs.push(PathBuf::from("/usr/share/icons").join(name));
    dirs.into_iter().find(|p| p.is_dir())
}

fn read_theme_inherits(theme_dir: &Path) -> Vec<String> {
    let Ok(txt) = fs::read_to_string(theme_dir.join("index.theme")) else {
        return Vec::new();
    };
    for line in txt.lines() {
        if let Some(rest) = line.trim().strip_prefix("Inherits=") {
            return rest
                .split(',')
                .map(|s| s.trim().trim_matches('"').trim_matches('\''))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

fn insert_icon_entry(
    theme_icons: &mut HashMap<String, ResolvedThemeIcon>,
    rdns_last_seg: &mut HashMap<String, ResolvedThemeIcon>,
    stem: &str,
    path: PathBuf,
    in_standard_theme: bool,
) {
    let lower = stem.to_lowercase();
    let rec = ResolvedThemeIcon {
        canonical_name: stem.to_string(),
        file_path: path,
        in_standard_theme,
    };
    theme_icons.entry(lower.clone()).or_insert_with(|| rec.clone());
    if let Some(last) = lower.rsplit('.').next() {
        if last != lower && last.len() >= 3 && !last.ends_with("-symbolic") {
            rdns_last_seg.entry(last.to_string()).or_insert(rec);
        }
    }
}

/// Scans an icon directory following symlinks (`p.is_dir()` / `p.is_file()`) with cycle protection.
fn scan_dir_icons(
    root: &Path,
    theme_icons: &mut HashMap<String, ResolvedThemeIcon>,
    rdns_last_seg: &mut HashMap<String, ResolvedThemeIcon>,
    in_standard_theme: bool,
    max_depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
) {
    if max_depth == 0 || !root.is_dir() {
        return;
    }
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !visited_dirs.insert(canon) {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let d = entry.file_name();
            let ds = d.to_string_lossy();
            if matches!(ds.as_ref(), "cursors" | "animations" | "emblems") {
                continue;
            }
            scan_dir_icons(
                &p,
                theme_icons,
                rdns_last_seg,
                in_standard_theme,
                max_depth - 1,
                visited_dirs,
            );
        } else if p.is_file() {
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                if matches!(ext, "svg" | "png" | "xpm") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) {
                        insert_icon_entry(theme_icons, rdns_last_seg, &stem, p, in_standard_theme);
                    }
                }
            }
        }
    }
}

fn index_theme_root(
    theme_dir: &Path,
    theme_icons: &mut HashMap<String, ResolvedThemeIcon>,
    rdns_last_seg: &mut HashMap<String, ResolvedThemeIcon>,
    in_standard_theme: bool,
    visited_dirs: &mut HashSet<PathBuf>,
) {
    const SUBDIRS: &[&str] = &[
        "scalable/apps",
        "apps/scalable",
        "256x256/apps",
        "128x128/apps",
        "64x64/apps",
        "48x48/apps",
        "32x32/apps",
        "scalable/mimetypes",
        "mimetypes/scalable",
        "48x48/mimetypes",
        "scalable/places",
        "places/scalable",
        "scalable/devices",
        "scalable/status",
        "symbolic/apps",
        "symbolic/status",
    ];
    for sub in SUBDIRS {
        let dir = theme_dir.join(sub);
        if dir.is_dir() {
            scan_dir_icons(&dir, theme_icons, rdns_last_seg, in_standard_theme, 2, visited_dirs);
        }
    }
}

fn icon_file_priority(line: &str) -> u8 {
    if line.contains("/apps/") || line.starts_with("usr/share/pixmaps/") {
        0
    } else if !line.contains("symbolic") && !line.contains("/cursors/") && !line.contains("/emblems/") {
        1
    } else {
        2
    }
}

fn index_pacman_owners() -> (HashMap<String, PathBuf>, HashMap<String, (String, PathBuf)>) {
    let mut desktop_map = HashMap::new();
    let mut icon_map: HashMap<String, (String, PathBuf, u8)> = HashMap::new();
    let local_db = Path::new("/var/lib/pacman/local");
    let Ok(entries) = fs::read_dir(local_db) else {
        return (desktop_map, HashMap::new());
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let dir_name = entry.file_name();
        let dir_s = dir_name.to_string_lossy();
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
                desktop_map.entry(pkgname.clone()).or_insert_with(|| PathBuf::from("/").join(line));
            } else if (line.starts_with("usr/share/icons/") || line.starts_with("usr/share/pixmaps/"))
                && (line.ends_with(".svg") || line.ends_with(".png") || line.ends_with(".xpm"))
            {
                let prio = icon_file_priority(line);
                let abs = PathBuf::from("/").join(line);
                if let Some(stem) = abs.file_stem().and_then(|s| s.to_str()) {
                    let replace = icon_map
                        .get(&pkgname)
                        .is_none_or(|(_, _, cur_prio)| prio < *cur_prio);
                    if replace {
                        icon_map.insert(pkgname.clone(), (stem.to_string(), abs, prio));
                    }
                }
            }
        }
    }
    let clean_icons = icon_map
        .into_iter()
        .map(|(k, (stem, path, _))| (k, (stem, path)))
        .collect();
    (desktop_map, clean_icons)
}

impl IconResolver {
    pub fn build() -> Self {
        let mut desktop_by_path = HashMap::new();
        let mut desktop_by_key = HashMap::new();
        let home = std::env::var_os("HOME").map(PathBuf::from);

        let mut app_dirs = vec![
            PathBuf::from("/usr/share/applications"),
            PathBuf::from("/usr/local/share/applications"),
            PathBuf::from("/var/lib/flatpak/exports/share/applications"),
        ];
        if let Some(ref h) = home {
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

        let (pacman_pkg_desktop, pacman_pkg_icon) = index_pacman_owners();

        let mut theme_icons = HashMap::new();
        let mut rdns_last_seg = HashMap::new();
        let mut visited_dirs = HashSet::new();

        // 1. Active icon theme + `Inherits=` chain (BFS up to 6 themes)
        let active_theme = detect_active_icon_theme();
        let mut theme_queue = VecDeque::from([active_theme]);
        let mut seen_themes = HashSet::new();
        while let Some(tname) = theme_queue.pop_front() {
            if seen_themes.len() >= 6 || !seen_themes.insert(tname.to_lowercase()) {
                continue;
            }
            if let Some(tdir) = find_theme_dir(&tname, home.as_deref()) {
                for inh in read_theme_inherits(&tdir) {
                    if !seen_themes.contains(&inh.to_lowercase()) {
                        theme_queue.push_back(inh);
                    }
                }
                index_theme_root(&tdir, &mut theme_icons, &mut rdns_last_seg, true, &mut visited_dirs);
            }
        }

        // 2. User & system `hicolor` + Flatpak exported icons
        let mut std_roots = vec![
            PathBuf::from("/usr/share/icons/hicolor"),
            PathBuf::from("/var/lib/flatpak/exports/share/icons/hicolor"),
        ];
        if let Some(ref h) = home {
            std_roots.insert(0, h.join(".local/share/icons/hicolor"));
            std_roots.push(h.join(".local/share/flatpak/exports/share/icons/hicolor"));
        }
        for root in std_roots {
            index_theme_root(&root, &mut theme_icons, &mut rdns_last_seg, true, &mut visited_dirs);
        }

        // 3. Top-level icons in `/usr/share/icons/*.svg` and `/usr/share/pixmaps`
        scan_dir_icons(
            Path::new("/usr/share/pixmaps"),
            &mut theme_icons,
            &mut rdns_last_seg,
            true,
            1,
            &mut visited_dirs,
        );
        if let Ok(rd) = fs::read_dir("/usr/share/icons") {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_file() {
                    if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                        if matches!(ext, "svg" | "png" | "xpm") {
                            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) {
                                insert_icon_entry(&mut theme_icons, &mut rdns_last_seg, &stem, p, true);
                            }
                        }
                    }
                }
            }
        }

        // 4. AppStream swcatalog icons (outside standard GTK theme -> resolved as absolute file path!)
        let sw_dir = Path::new("/usr/share/swcatalog/icons");
        if sw_dir.is_dir() {
            scan_dir_icons(
                sw_dir,
                &mut theme_icons,
                &mut rdns_last_seg,
                false,
                3,
                &mut visited_dirs,
            );
        }

        Self {
            desktop_by_path,
            desktop_by_key,
            pacman_pkg_desktop,
            pacman_pkg_icon,
            theme_icons,
            rdns_last_seg,
        }
    }

    pub fn lookup_desktop(&self, raw_name: &str) -> Option<&DesktopMeta> {
        let lower = raw_name.to_lowercase();

        // Tier 1: Direct package-owned .desktop file
        if let Some(path) = self.pacman_pkg_desktop.get(&lower) {
            if let Some(meta) = self.desktop_by_path.get(path) {
                return Some(meta);
            }
        }

        // Tier 2: Normalized keys (strips `appimage:`, `@scope/`, `-bin`, `-git`, etc.)
        for key in normalize_lookup_keys(raw_name) {
            if let Some(meta) = self.desktop_by_key.get(&key) {
                return Some(meta);
            }
        }
        None
    }

    fn theme_lookup(&self, key_lower: &str) -> Option<&ResolvedThemeIcon> {
        self.theme_icons
            .get(key_lower)
            .or_else(|| self.rdns_last_seg.get(key_lower))
    }

    fn format_resolved(rec: &ResolvedThemeIcon) -> String {
        if rec.in_standard_theme {
            rec.canonical_name.clone()
        } else {
            rec.file_path.display().to_string()
        }
    }

    pub fn resolve_icon(&self, raw_name: &str, category: &str, urgency: Urgency, desktop: Option<&DesktopMeta>) -> String {
        // 1. Desktop entry `Icon=` — VERIFIED against theme/filesystem (never emit broken icon names!)
        if let Some(ic) = desktop.and_then(|d| d.icon.as_deref()) {
            let trimmed = ic.trim();
            if !trimmed.is_empty() {
                if trimmed.starts_with('/') {
                    if Path::new(trimmed).is_file() {
                        return trimmed.to_string();
                    }
                } else {
                    let low = trimmed.to_lowercase();
                    if let Some(rec) = self.theme_lookup(&low) {
                        return Self::format_resolved(rec);
                    }
                    if let Some(last) = low.rsplit('.').next() {
                        if last != low {
                            if let Some(rec) = self.theme_lookup(last) {
                                return Self::format_resolved(rec);
                            }
                        }
                    }
                    // If it's a standard `-symbolic` icon, let GTK/Shell resolve it directly
                    if low.ends_with("-symbolic") {
                        return trimmed.to_string();
                    }
                }
            }
        }

        // 2. Package-owned icon file from `/var/lib/pacman/local/<pkg>/files`
        let lower = raw_name.to_lowercase();
        if let Some((stem, abs_path)) = self.pacman_pkg_icon.get(&lower) {
            if let Some(rec) = self.theme_icons.get(&stem.to_lowercase()) {
                return Self::format_resolved(rec);
            }
            if abs_path.is_file() {
                return abs_path.display().to_string();
            }
        }

        // 3. Normalized candidates against active theme + hicolor + Flatpak + AppStream
        for cand in normalize_lookup_keys(raw_name) {
            if let Some(rec) = self.theme_lookup(&cand) {
                return Self::format_resolved(rec);
            }
        }

        // 4. Theme-verified mimetype & rich semantic subsystem fallback
        if lower.starts_with("haskell-") || lower.starts_with("ghc") || lower.contains("cabal") {
            if let Some(rec) = self.theme_icons.get("text-x-haskell") {
                return Self::format_resolved(rec);
            }
            return "applications-engineering-symbolic".to_string();
        }
        if lower.starts_with("python-") || lower.starts_with("py3-") {
            if let Some(rec) = self.theme_icons.get("text-x-python") {
                return Self::format_resolved(rec);
            }
            return "applications-engineering-symbolic".to_string();
        }
        if lower.starts_with("rust") || lower.starts_with("librust") || lower.contains("cargo") {
            if let Some(rec) = self.theme_icons.get("text-x-rust") {
                return Self::format_resolved(rec);
            }
            return "applications-engineering-symbolic".to_string();
        }
        if matches!(lower.as_str(), "zstd" | "xz" | "gzip" | "bzip2" | "lz4" | "tar" | "unzip" | "zip" | "p7zip" | "libarchive") {
            if let Some(rec) = self.theme_icons.get("application-archive") {
                return Self::format_resolved(rec);
            }
        }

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
    if lower.contains("alsa")
        || lower.contains("pipewire")
        || lower.contains("pulse")
        || lower.contains("wireplumber")
        || lower.contains("audio")
        || lower.contains("mpg123")
        || lower.contains("flac")
        || lower.contains("opus")
        || lower.contains("vorbis")
        || lower.contains("sndfile")
    {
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
    if lower.contains("graphviz") || lower.contains("imagemagick") || lower.contains("inkscape") || lower.contains("gimp") || lower.contains("libwebp") || lower.contains("cairo") {
        return "applications-graphics-symbolic";
    }
    if lower.contains("pandoc") || lower.contains("texlive") || lower.contains("poppler") || lower.contains("mupdf") {
        return "x-office-document-symbolic";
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
    if lower.contains("gcc")
        || lower.contains("llvm")
        || lower.contains("clang")
        || lower.contains("cmake")
        || lower.contains("glib")
        || lower.contains("gjs")
        || lower.contains("python")
        || lower.contains("node")
        || lower.contains("eslint")
        || lower.contains("rust")
        || lower.contains("haskell")
        || lower.ends_with("-devel")
        || lower.contains("flex")
        || lower.contains("bison")
    {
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
    use std::os::unix::fs::symlink;

    fn empty_resolver() -> IconResolver {
        IconResolver {
            desktop_by_path: HashMap::new(),
            desktop_by_key: HashMap::new(),
            pacman_pkg_desktop: HashMap::new(),
            pacman_pkg_icon: HashMap::new(),
            theme_icons: HashMap::new(),
            rdns_last_seg: HashMap::new(),
        }
    }

    #[test]
    fn preserves_original_case_and_recovers_rdns_icon() {
        let mut r = empty_resolver();
        let mut visited = HashSet::new();
        let tmp = std::env::temp_dir().join(format!("refit-icon-case-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let apps = tmp.join("scalable/apps");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("dev.vencord.Vesktop.svg"), b"<svg/>").unwrap();
        fs::write(apps.join("org.imagemagick.ImageMagick.svg"), b"<svg/>").unwrap();

        index_theme_root(&tmp, &mut r.theme_icons, &mut r.rdns_last_seg, true, &mut visited);

        // Case preserved when looking up lowercase
        let vesktop = r.resolve_icon("dev.vencord.vesktop", "application", Urgency::Standard, None);
        assert_eq!(vesktop, "dev.vencord.Vesktop");

        // Broken `Icon=imagemagick` recovered via reverse-DNS last segment
        let dt = DesktopMeta {
            name: "ImageMagick".into(),
            summary: String::new(),
            icon: Some("imagemagick".into()),
        };
        let im = r.resolve_icon("imagemagick", "system", Urgency::Standard, Some(&dt));
        assert_eq!(im, "org.imagemagick.ImageMagick");

        // Unknown desktop Icon= falls back instead of emitting broken name
        let bad_dt = DesktopMeta {
            name: "UnknownApp".into(),
            summary: String::new(),
            icon: Some("nonexistent-broken-icon".into()),
        };
        let fb = r.resolve_icon("unknown-pkg", "system", Urgency::Standard, Some(&bad_dt));
        assert_eq!(fb, "package-x-generic-symbolic");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn follows_symlink_theme_dir_and_normalizes_appimage_and_scoped_npm() {
        let tmp = std::env::temp_dir().join(format!("refit-icon-sym-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let real_theme = tmp.join("real/Hatter/scalable/apps");
        let link_parent = tmp.join("icons");
        fs::create_dir_all(&real_theme).unwrap();
        fs::create_dir_all(&link_parent).unwrap();
        fs::write(real_theme.join("io.tangencylabs.solidcraft.svg"), b"<svg/>").unwrap();
        fs::write(real_theme.join("gemini-cli.svg"), b"<svg/>").unwrap();
        symlink(tmp.join("real/Hatter"), link_parent.join("Hatter")).unwrap();

        let mut r = empty_resolver();
        let mut visited = HashSet::new();
        index_theme_root(&link_parent.join("Hatter"), &mut r.theme_icons, &mut r.rdns_last_seg, true, &mut visited);

        assert_eq!(
            r.resolve_icon("appimage:solidcraft", "application", Urgency::Standard, None),
            "io.tangencylabs.solidcraft"
        );
        assert_eq!(
            r.resolve_icon("@google/gemini-cli", "developer", Urgency::Standard, None),
            "gemini-cli"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn semantic_icons_distinguish_subsystems() {
        assert_eq!(semantic_icon("alsa-card-profiles", "system", Urgency::Standard), "audio-card-symbolic");
        assert_eq!(semantic_icon("mpg123", "system", Urgency::Standard), "audio-card-symbolic");
        assert_eq!(semantic_icon("ffmpeg", "system", Urgency::Standard), "applications-multimedia-symbolic");
        assert_eq!(semantic_icon("graphviz", "system", Urgency::Standard), "applications-graphics-symbolic");
        assert_eq!(semantic_icon("pandoc-cli", "system", Urgency::Standard), "x-office-document-symbolic");
        assert_eq!(semantic_icon("docker-compose", "system", Urgency::Standard), "network-server-symbolic");
        assert_eq!(semantic_icon("glib2-devel", "system", Urgency::Standard), "applications-engineering-symbolic");
        assert_eq!(semantic_icon("ttf-jetbrains-mono", "system", Urgency::Standard), "font-x-generic-symbolic");
        assert_eq!(semantic_icon("linux-cachyos", "system", Urgency::CriticalKernel), "system-run-symbolic");
    }
}
