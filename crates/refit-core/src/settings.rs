// SPDX-License-Identifier: GPL-3.0-or-later
// Unified, Atomic User Configuration (`~/.config/refit/settings.json`)
// Every single package manager (39 total) and every diagnostic/theme/hardware/harmony subsystem
// can be individually toggled ON or OFF by the user across GUI, TUI, and D-Bus.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

fn default_workers() -> usize {
    4
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefitSettings {
    /// Provider IDs explicitly disabled by the user (all detected providers are enabled by default).
    #[serde(default)]
    pub disabled_providers: HashSet<String>,

    /// Check updates for the currently active GNOME/GTK icon theme.
    #[serde(default = "default_true")]
    pub check_active_icon_theme: bool,

    /// Check updates for the currently active cursor theme.
    #[serde(default = "default_true")]
    pub check_active_cursor_theme: bool,

    /// Check updates for the currently active GTK & Shell themes.
    #[serde(default = "default_true")]
    pub check_active_gtk_shell_theme: bool,

    /// Check updates & file integrity for currently active UI, document, and monospace fonts.
    #[serde(default = "default_true")]
    pub check_active_fonts: bool,

    /// Scan wired USB, 2.4GHz wireless receivers, Bluetooth peripherals, and PCIe devices.
    #[serde(default = "default_true")]
    pub check_hardware_peripherals: bool,

    /// Detect unbound PCI/USB drivers, missing Vulkan/VA-API libraries, and missing CPU microcode.
    #[serde(default = "default_true")]
    pub check_missing_drivers: bool,

    /// Run multi-layer System Harmony checks (165Hz GDM/GTK/KMS continuity, Flatpak theme sync, USB autosuspend, etc.).
    #[serde(default = "default_true")]
    pub check_system_harmony: bool,

    /// Specific harmony rule IDs muted/disabled by the user.
    #[serde(default)]
    pub disabled_harmony_rules: HashSet<String>,

    /// User-bound upstream GitHub/GitLab/Codeberg URLs for custom local icon/cursor/GTK/font packs (`theme_name -> url`).
    #[serde(default)]
    pub custom_theme_urls: HashMap<String, String>,

    /// Package IDs pinned/held by the user inside Refit (`provider:raw_name`).
    #[serde(default)]
    pub pinned_package_ids: HashSet<String>,

    /// Maximum parallel worker threads during provider scans (bounded 1..=8).
    #[serde(default = "default_workers")]
    pub max_parallel_workers: usize,
}

impl Default for RefitSettings {
    fn default() -> Self {
        Self {
            disabled_providers: HashSet::new(),
            check_active_icon_theme: true,
            check_active_cursor_theme: true,
            check_active_gtk_shell_theme: true,
            check_active_fonts: true,
            check_hardware_peripherals: true,
            check_missing_drivers: true,
            check_system_harmony: true,
            disabled_harmony_rules: HashSet::new(),
            custom_theme_urls: HashMap::new(),
            pinned_package_ids: HashSet::new(),
            max_parallel_workers: 4,
        }
    }
}

impl RefitSettings {
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        base.join("refit").join("settings.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let mut s: Self = fs::read_to_string(path)
            .ok()
            .and_then(|txt| serde_json::from_str(&txt).ok())
            .unwrap_or_default();
        s.max_parallel_workers = s.max_parallel_workers.clamp(1, 8);
        s
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.flush()?;
        }
        fs::rename(&tmp, path)
    }

    pub fn is_provider_enabled(&self, provider_id: &str) -> bool {
        !self.disabled_providers.contains(provider_id)
    }

    pub fn set_provider_enabled(&mut self, provider_id: &str, enabled: bool) {
        if enabled {
            self.disabled_providers.remove(provider_id);
        } else {
            self.disabled_providers.insert(provider_id.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_atomic_roundtrip_and_provider_toggles() {
        let tmp = std::env::temp_dir().join(format!("refit-settings-test-{}.json", std::process::id()));
        let _ = fs::remove_file(&tmp);

        let mut cfg = RefitSettings::default();
        assert!(cfg.is_provider_enabled("bun"));
        cfg.set_provider_enabled("bun", false);
        cfg.check_active_icon_theme = false;
        cfg.save_to(&tmp).unwrap();

        let loaded = RefitSettings::load_from(&tmp);
        assert!(!loaded.is_provider_enabled("bun"));
        assert!(!loaded.check_active_icon_theme);
        assert!(loaded.check_hardware_peripherals);

        let _ = fs::remove_file(&tmp);
    }
}
