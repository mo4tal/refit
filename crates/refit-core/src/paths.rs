// SPDX-License-Identifier: GPL-3.0-or-later
// Centralized XDG directory & file path helpers for Refit.

use std::path::PathBuf;

fn non_empty_env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn private_fallback_dir() -> PathBuf {
    if let Some(rt) = non_empty_env_dir("XDG_RUNTIME_DIR") {
        return rt;
    }
    let uid = unsafe { libc::geteuid() };
    let dir = std::env::temp_dir().join(format!("refit-uid-{uid}"));
    if !dir.exists() {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir);
    }
    dir
}

pub fn home_dir() -> Option<PathBuf> {
    non_empty_env_dir("HOME")
}

pub fn xdg_config_dir() -> PathBuf {
    non_empty_env_dir("XDG_CONFIG_HOME")
        .or_else(|| home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(private_fallback_dir)
}

pub fn xdg_state_dir() -> PathBuf {
    non_empty_env_dir("XDG_STATE_HOME")
        .or_else(|| home_dir().map(|h| h.join(".local/state")))
        .unwrap_or_else(private_fallback_dir)
}

pub fn xdg_cache_dir() -> PathBuf {
    non_empty_env_dir("XDG_CACHE_HOME")
        .or_else(|| home_dir().map(|h| h.join(".cache")))
        .unwrap_or_else(private_fallback_dir)
}

pub fn xdg_data_dir() -> PathBuf {
    non_empty_env_dir("XDG_DATA_HOME")
        .or_else(|| home_dir().map(|h| h.join(".local/share")))
        .unwrap_or_else(private_fallback_dir)
}

pub fn default_runs_dir() -> PathBuf {
    xdg_state_dir().join("refit").join("runs")
}

pub fn default_checkpoints_dir() -> PathBuf {
    xdg_state_dir().join("refit").join("checkpoints")
}

pub fn default_update_lock_path() -> PathBuf {
    xdg_state_dir().join("refit").join("update.lock")
}

pub fn default_db_path() -> PathBuf {
    xdg_cache_dir().join("refit").join("refit.db")
}

pub fn default_settings_path() -> PathBuf {
    xdg_config_dir().join("refit").join("settings.json")
}

pub fn default_assets_path() -> PathBuf {
    xdg_config_dir().join("refit").join("assets.json")
}

pub fn antigravity_appimage_version_path() -> Option<PathBuf> {
    if std::env::var_os("XDG_DATA_HOME").is_none() && home_dir().is_none() {
        return None;
    }
    Some(xdg_data_dir().join("refit/antigravity-appimage.version"))
}
