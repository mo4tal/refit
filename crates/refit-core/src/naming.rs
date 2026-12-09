// SPDX-License-Identifier: GPL-3.0-or-later
// 6-Tier Authoritative Package Naming & Semantic Version Diff Engine

use crate::model::{VersionBump, VersionDiff};
use std::collections::HashMap;

fn brand_lookup(token_lower: &str) -> Option<&'static str> {
    match token_lower {
        "alacritty" => Some("Alacritty"),
        "alsa" => Some("ALSA"),
        "amd" => Some("AMD"),
        "amdgpu" => Some("AMDGPU"),
        "antigravity" => Some("Antigravity"),
        "arch" => Some("Arch"),
        "asdf" => Some("asdf"),
        "btrfs" => Some("Btrfs"),
        "bun" => Some("Bun"),
        "cachyos" => Some("CachyOS"),
        "cargo" => Some("Cargo"),
        "cli" => Some("CLI"),
        "cmake" => Some("CMake"),
        "codium" | "vscodium" => Some("VSCodium"),
        "cpu" => Some("CPU"),
        "cuda" => Some("CUDA"),
        "cups" => Some("CUPS"),
        "dbus" => Some("D-Bus"),
        "deno" => Some("Deno"),
        "dkms" => Some("DKMS"),
        "dns" => Some("DNS"),
        "docker" => Some("Docker"),
        "dotnet" => Some(".NET"),
        "efi" => Some("EFI"),
        "eslint" => Some("ESLint"),
        "ffmpeg" => Some("FFmpeg"),
        "firefox" => Some("Firefox"),
        "flatpak" => Some("Flatpak"),
        "fwupd" => Some("fwupd"),
        "gcc" => Some("GCC"),
        "gdb" => Some("GDB"),
        "ghostty" => Some("Ghostty"),
        "gimp" => Some("GIMP"),
        "git" => Some("Git"),
        "gjs" => Some("GJS"),
        "glib2" => Some("GLib 2"),
        "glibc" => Some("glibc"),
        "gnome" => Some("GNOME"),
        "gnu" => Some("GNU"),
        "gpg" => Some("GPG"),
        "gpu" => Some("GPU"),
        "grub" => Some("GRUB"),
        "gstreamer" => Some("GStreamer"),
        "gtk" => Some("GTK"),
        "gtk3" => Some("GTK 3"),
        "gtk4" => Some("GTK 4"),
        "gui" => Some("GUI"),
        "intel" => Some("Intel"),
        "jetbrains" => Some("JetBrains"),
        "json" => Some("JSON"),
        "kde" => Some("KDE"),
        "kitty" => Some("Kitty"),
        "libadwaita" => Some("Libadwaita"),
        "linux" => Some("Linux"),
        "llvm" => Some("LLVM"),
        "lts" => Some("LTS"),
        "mesa" => Some("Mesa"),
        "mise" => Some("mise"),
        "mpv" => Some("mpv"),
        "neovim" => Some("Neovim"),
        "nixos" => Some("NixOS"),
        "nodejs" => Some("Node.js"),
        "npm" => Some("npm"),
        "nvidia" => Some("NVIDIA"),
        "nvme" => Some("NVMe"),
        "obs" => Some("OBS"),
        "opengl" => Some("OpenGL"),
        "openssl" => Some("OpenSSL"),
        "opensuse" => Some("openSUSE"),
        "ostree" => Some("OSTree"),
        "pacman" => Some("Pacman"),
        "papirus" => Some("Papirus"),
        "pipewire" => Some("PipeWire"),
        "pipx" => Some("pipx"),
        "pnpm" => Some("pnpm"),
        "podman" => Some("Podman"),
        "ptyxis" => Some("Ptyxis"),
        "python" => Some("Python"),
        "qt5" => Some("Qt 5"),
        "qt6" => Some("Qt 6"),
        "rustup" => Some("rustup"),
        "sdl2" => Some("SDL 2"),
        "sdl3" => Some("SDL 3"),
        "snapd" => Some("snapd"),
        "ssh" => Some("SSH"),
        "ssl" => Some("SSL"),
        "systemd" => Some("systemd"),
        "tls" => Some("TLS"),
        "ucode" => Some("Microcode"),
        "uefi" => Some("UEFI"),
        "usb" => Some("USB"),
        "uv" => Some("uv"),
        "vlc" => Some("VLC"),
        "vulkan" => Some("Vulkan"),
        "wayland" => Some("Wayland"),
        "wireplumber" => Some("WirePlumber"),
        "xdg" => Some("XDG"),
        "xorg" => Some("X.Org"),
        "yarn" => Some("Yarn"),
        "yt-dlp" => Some("yt-dlp"),
        "zfs" => Some("ZFS"),
        "zsh" => Some("Zsh"),
        _ => None,
    }
}

fn exact_override(raw_lower: &str) -> Option<&'static str> {
    match raw_lower {
        "yt-dlp" => Some("yt-dlp"),
        "pavucontrol" => Some("PulseAudio Volume Control"),
        "gparted" => Some("GParted"),
        "xdg-desktop-portal" => Some("XDG Desktop Portal"),
        "xdg-desktop-portal-gnome" => Some("XDG Desktop Portal (GNOME)"),
        "xdg-desktop-portal-gtk" => Some("XDG Desktop Portal (GTK)"),
        "linux-firmware" => Some("Linux Firmware"),
        "amd-ucode" => Some("AMD Microcode"),
        "intel-ucode" => Some("Intel Microcode"),
        _ => None,
    }
}

fn normalize_alnum(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Tier 3: Token-Alignment Matcher without regex overhead.
/// Preserves authentic apostrophes (`'s`) and casing ONLY when present in authoritative text.
pub fn match_authoritative_name_in_text(raw_name: &str, text: &str) -> Option<String> {
    let mut cleaned = raw_name.trim();
    for pfx in ["lib32-", "ttf-", "otf-", "woff2-", "python3-", "python-", "nodejs-"] {
        if let Some(rest) = cleaned.strip_prefix(pfx) {
            cleaned = rest;
            break;
        }
    }
    for sfx in ["-bin", "-git", "-nightly", "-beta", "-appimage"] {
        if let Some(rest) = cleaned.strip_suffix(sfx)
            && rest.len() >= 2 {
                cleaned = rest;
                break;
            }
    }

    let raw_tokens: Vec<&str> = cleaned
        .split(|c: char| c == '-' || c == '_' || c == '.' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if raw_tokens.is_empty() || raw_tokens.len() > 6 {
        return None;
    }

    let expected_norm: Vec<String> = raw_tokens.iter().map(|t| normalize_alnum(t)).collect();
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < raw_tokens.len() {
        return None;
    }

    for start in 0..=(words.len() - raw_tokens.len()) {
        let slice = &words[start..start + raw_tokens.len()];
        let trimmed: Vec<&str> = slice
            .iter()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’' && c != '-'))
            .collect();

        let matched = trimmed
            .iter()
            .zip(expected_norm.iter())
            .all(|(cand, exp)| normalize_alnum(cand) == *exp);

        if matched {
            let candidate = trimmed.join(" ");
            if !candidate.is_empty() && candidate != raw_name {
                // Single-word lowercase prose words like "click" must not hijack display names
                if raw_tokens.len() == 1 && candidate.chars().next().is_some_and(|c| c.is_lowercase()) {
                    continue;
                }
                return Some(candidate);
            }
        }
    }
    None
}

fn format_token(tok: &str) -> (String, bool) {
    let lower = tok.to_lowercase();
    if let Some(brand) = brand_lookup(&lower) {
        return (brand.to_string(), true);
    }
    let mut chars = lower.chars();
    let out = match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    };
    (out, false)
}

pub struct NamingInput<'a> {
    pub raw_name: &'a str,
    pub appstream_name: Option<&'a str>,
    pub desktop_name: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub description: Option<&'a str>,
    pub user_overrides: Option<&'a HashMap<String, String>>,
}

pub fn resolve_display_name(input: &NamingInput<'_>) -> (String, &'static str) {
    let raw = input.raw_name.trim();
    if raw.is_empty() {
        return (String::new(), "fallback");
    }

    if let Some(ov) = input.user_overrides.and_then(|m| m.get(raw)) {
        let t = ov.trim();
        if !t.is_empty() {
            return (t.to_string(), "user_override");
        }
    }
    if let Some(as_name) = input.appstream_name.map(str::trim).filter(|s| !s.is_empty()) {
        return (as_name.to_string(), "appstream");
    }
    if let Some(dt_name) = input.desktop_name.map(str::trim).filter(|s| !s.is_empty()) {
        return (dt_name.to_string(), "desktop");
    }

    let corpus = [input.summary.unwrap_or(""), input.description.unwrap_or("")].join(" ");
    if let Some(matched) = match_authoritative_name_in_text(raw, &corpus) {
        return (matched, "description_match");
    }

    let lower_raw = raw.to_lowercase();
    if let Some(exact) = exact_override(&lower_raw) {
        return (exact.to_string(), "dictionary");
    }

    // Reverse-DNS Flatpak ID fallback (org.gnome.Loupe -> Loupe); guard against dotted version numbers (xorg-server-21.1.12)
    if raw.split('.').count() >= 3 && !raw.contains(' ')
        && let Some(last) = raw.split('.').next_back()
            && !last.is_empty() && !last.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                let (fmt, _) = format_token(last);
                return (fmt, "fallback");
            }

    let mut base = raw;
    let mut tags: Vec<&'static str> = Vec::new();
    if let Some(rest) = base.strip_prefix("lib32-") {
        base = rest;
        tags.push("32-bit");
    } else if let Some(rest) = base
        .strip_prefix("ttf-")
        .or_else(|| base.strip_prefix("otf-"))
        .or_else(|| base.strip_prefix("woff2-"))
    {
        base = rest;
        if !base.to_lowercase().contains("font") {
            tags.push("Font");
        }
    }

    if let Some(rest) = base.strip_suffix("-headers") {
        base = rest;
        tags.push("Headers");
    } else if let Some(rest) = base.strip_suffix("-dkms") {
        base = rest;
        tags.push("DKMS");
    }

    let mut used_dict = false;
    let formatted = base
        .split(['-', '_'])
        .filter(|t| !t.is_empty())
        .map(|tok| {
            let (f, d) = format_token(tok);
            if d {
                used_dict = true;
            }
            f
        })
        .collect::<Vec<_>>()
        .join(" ");

    let final_name = if tags.is_empty() {
        formatted
    } else {
        format!("{formatted} ({})", tags.join(", "))
    };
    (
        if final_name.is_empty() { raw.to_string() } else { final_name },
        if used_dict { "dictionary" } else { "fallback" },
    )
}

pub fn diff_versions(current: &str, new_ver: &str) -> VersionDiff {
    let old_s = current.trim();
    let new_s = new_ver.trim();
    if old_s.is_empty() || new_s.is_empty() || old_s == new_s {
        return VersionDiff {
            bump: VersionBump::Unknown,
            common_prefix: old_s.to_string(),
            old_diff: String::new(),
            new_diff: if new_s == old_s { String::new() } else { new_s.to_string() },
        };
    }

    let ob = old_s.as_bytes();
    let nb = new_s.as_bytes();
    let mut i = 0;
    while i < ob.len().min(nb.len()) && ob[i] == nb[i] {
        i += 1;
    }
    while i > 0 && (!old_s.is_char_boundary(i) || !new_s.is_char_boundary(i)) {
        i -= 1;
    }
    while i > 0
        && ob[i - 1].is_ascii_alphanumeric()
        && (ob.get(i).is_some_and(|b| b.is_ascii_alphanumeric())
            || nb.get(i).is_some_and(|b| b.is_ascii_alphanumeric()))
    {
        i -= 1;
    }

    let bump = match (
        crate::version::ParsedVersion::parse(old_s),
        crate::version::ParsedVersion::parse(new_s),
    ) {
        (Some(op), Some(np)) => {
            if op.epoch != np.epoch {
                VersionBump::Major
            } else if op.core == np.core && op.pre == np.pre && op.post == np.post {
                if op.pkgrel != np.pkgrel {
                    VersionBump::Rebuild
                } else {
                    VersionBump::Unknown
                }
            } else if op.core.len() == 1 && np.core.len() == 1 && op.core[0] >= 10_000_000 {
                // Date-based versions like 20240501 -> 20240601
                VersionBump::Minor
            } else if op.core.first().copied().unwrap_or(0) != np.core.first().copied().unwrap_or(0) {
                VersionBump::Major
            } else if op.core.get(1).copied().unwrap_or(0) != np.core.get(1).copied().unwrap_or(0) {
                VersionBump::Minor
            } else {
                VersionBump::Patch
            }
        }
        _ => VersionBump::Unknown,
    };

    VersionDiff {
        bump,
        common_prefix: old_s[..i].to_string(),
        old_diff: old_s[i..].to_string(),
        new_diff: new_s[i..].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_cases_fixture_matches() {
        let raw = include_str!("../../../tests/fixtures/parity_cases.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();

        for case in v["naming"].as_array().unwrap() {
            let input = NamingInput {
                raw_name: case["rawName"].as_str().unwrap(),
                appstream_name: case["appStreamName"].as_str(),
                desktop_name: case["desktopName"].as_str(),
                summary: case["summary"].as_str(),
                description: None,
                user_overrides: None,
            };
            let (disp, src) = resolve_display_name(&input);
            assert_eq!(disp, case["expectedDisplayName"].as_str().unwrap(), "naming displayName for {}", input.raw_name);
            assert_eq!(src, case["expectedSource"].as_str().unwrap(), "naming source for {}", input.raw_name);
        }

        for case in v["version_diff"].as_array().unwrap() {
            let diff = diff_versions(
                case["current"].as_str().unwrap(),
                case["next"].as_str().unwrap(),
            );
            let bump_str = match diff.bump {
                VersionBump::Major => "major",
                VersionBump::Minor => "minor",
                VersionBump::Patch => "patch",
                VersionBump::Rebuild => "rebuild",
                VersionBump::Unknown => "unknown",
            };
            assert_eq!(
                bump_str,
                case["expectedBump"].as_str().unwrap(),
                "diffVersions {} -> {}",
                case["current"],
                case["next"]
            );
        }
    }
}
