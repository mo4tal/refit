// SPDX-License-Identifier: GPL-3.0-or-later
// Unified, Atomic User Configuration (`~/.config/refit/settings.json`)
// Every single package manager (39 total) and every diagnostic/theme/hardware/harmony subsystem
// can be individually toggled ON or OFF by the user across GUI, TUI, and D-Bus.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

fn default_workers() -> usize {
    4
}

fn default_keep_versions() -> u8 {
    2
}

fn default_threshold_mb() -> u64 {
    1024
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CleanupPolicy {
    AlwaysAsk,
    #[default]
    WhenThresholdOrLowSpace,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PostCleanupPolicy {
    #[default]
    AskWhenAvailable,
    AlwaysAsk,
    AutoSafeOnly,
    Never,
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

    /// Check AUR VCS (`-git`, `-svn`, `-hg`) packages using `--devel`.
    #[serde(default = "default_true")]
    pub check_aur_devel: bool,

    /// Check GNOME Shell extensions (`extensions.gnome.org`) for updates.
    #[serde(default = "default_true")]
    pub check_gnome_extensions: bool,

    /// Discover and check AppImages & standalone user applications across `.desktop`, `/opt`, and `~/.local/bin`.
    #[serde(default = "default_true")]
    pub check_appimages_and_standalone: bool,

    /// Read-only upstream release lag checks for distro/foreign apps.
    #[serde(default = "default_true")]
    pub check_upstream_radar: bool,

    /// Include beta/rc/pre-release tags in read-only Upstream Radar advisories.
    #[serde(default)]
    pub include_prereleases: bool,

    /// User-bound upstream source URLs for discovered apps (`app_id -> url`).
    #[serde(default)]
    pub custom_app_sources: HashMap<String, String>,

    /// Pre-update cleanup prompt policy.
    #[serde(default)]
    pub pre_update_cleanup_policy: CleanupPolicy,

    /// Post-update cleanup prompt/automation policy.
    #[serde(default)]
    pub post_update_cleanup_policy: PostCleanupPolicy,

    /// Number of old package versions to keep in pacman cache for rollback safety (1..=5).
    #[serde(default = "default_keep_versions")]
    pub cleanup_cache_keep_versions: u8,

    /// Minimum safe reclaimable cache size (MiB) before pre-update cleanup is recommended (128..=65536).
    #[serde(default = "default_threshold_mb")]
    pub cleanup_threshold_mb: u64,

    /// Pass `--removemake` to `paru`/`yay` so temporary AUR build dependencies (`makedepends`) are removed after install.
    #[serde(default = "default_true")]
    pub remove_aur_makedepends: bool,

    /// Automatically purge newly orphaned `--asdeps` packages created during a pacman/AUR update (never touches pre-existing orphans).
    #[serde(default = "default_true")]
    pub auto_prune_new_orphans: bool,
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
            check_aur_devel: true,
            check_gnome_extensions: true,
            check_appimages_and_standalone: true,
            check_upstream_radar: true,
            include_prereleases: false,
            custom_app_sources: HashMap::new(),
            pre_update_cleanup_policy: CleanupPolicy::WhenThresholdOrLowSpace,
            post_update_cleanup_policy: PostCleanupPolicy::AskWhenAvailable,
            cleanup_cache_keep_versions: 2,
            cleanup_threshold_mb: 1024,
            remove_aur_makedepends: true,
            auto_prune_new_orphans: true,
        }
    }
}

struct SettingsLock {
    _file: File,
}

impl Drop for SettingsLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn acquire_settings_lock(path: &Path, exclusive: bool) -> Option<SettingsLock> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let lock_path = path.with_extension("json.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    unsafe {
        libc::flock(file.as_raw_fd(), op);
    }
    Some(SettingsLock { _file: file })
}

impl RefitSettings {
    pub fn default_path() -> PathBuf {
        crate::paths::default_settings_path()
    }

    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let _lock = acquire_settings_lock(path, false);
        let mut s: Self = match fs::read_to_string(path) {
            Ok(txt) => match serde_json::from_str(&txt) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let _ = fs::copy(path, path.with_extension("json.corrupt"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        };
        s.max_parallel_workers = s.max_parallel_workers.clamp(1, 8);
        s.cleanup_cache_keep_versions = s.cleanup_cache_keep_versions.clamp(1, 5);
        s.cleanup_threshold_mb = s.cleanup_threshold_mb.clamp(128, 65536);
        s
    }

    pub fn save(&self) -> io::Result<()> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _lock = acquire_settings_lock(path, true);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = path.with_extension(format!("json.tmp.{}.{nanos}", std::process::id()));
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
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
        assert!(cfg.remove_aur_makedepends);
        assert!(cfg.auto_prune_new_orphans);
        cfg.set_provider_enabled("bun", false);
        cfg.check_active_icon_theme = false;
        cfg.include_prereleases = true;
        cfg.pre_update_cleanup_policy = CleanupPolicy::AlwaysAsk;
        cfg.post_update_cleanup_policy = PostCleanupPolicy::AutoSafeOnly;
        cfg.cleanup_cache_keep_versions = 3;
        cfg.remove_aur_makedepends = false;
        cfg.auto_prune_new_orphans = false;
        cfg.custom_app_sources.insert("appimage:pdfcraft".into(), "https://github.com/example/pdfcraft".into());
        cfg.save_to(&tmp).unwrap();

        let loaded = RefitSettings::load_from(&tmp);
        assert!(!loaded.is_provider_enabled("bun"));
        assert!(!loaded.check_active_icon_theme);
        assert!(loaded.check_hardware_peripherals);
        assert!(loaded.check_aur_devel);
        assert!(loaded.include_prereleases);
        assert!(!loaded.remove_aur_makedepends);
        assert!(!loaded.auto_prune_new_orphans);
        assert_eq!(loaded.pre_update_cleanup_policy, CleanupPolicy::AlwaysAsk);
        assert_eq!(loaded.post_update_cleanup_policy, PostCleanupPolicy::AutoSafeOnly);
        assert_eq!(loaded.cleanup_cache_keep_versions, 3);
        assert_eq!(
            loaded.custom_app_sources.get("appimage:pdfcraft").map(String::as_str),
            Some("https://github.com/example/pdfcraft")
        );

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn settings_deserialize_missing_anti_bloat_fields_defaults_true() {
        let legacy_json = r#"{"check_aur_devel": true, "cleanup_cache_keep_versions": 2}"#;
        let parsed: RefitSettings = serde_json::from_str(legacy_json).unwrap();
        assert!(parsed.remove_aur_makedepends);
        assert!(parsed.auto_prune_new_orphans);
    }
}
