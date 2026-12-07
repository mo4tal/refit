// SPDX-License-Identifier: GPL-3.0-or-later
// `refitd` — On-Demand Session D-Bus Service (`dev.mo4tal.Refit`)
// Real execution for Silent Update (`StartUpdate`), Rollback (`RollbackCheckpoint`),
// GUI launch (`OpenGui` -> `dev.mo4tal.Refit.Gui`), and TUI launch (`OpenTui`).

use refit_core::checkpoint::{default_checkpoints_dir, list_checkpoints};
use refit_core::cleanup::{execute_cleanup_streaming, scan_cleanup_candidates, CleanupTier};
use refit_core::discovery::repair_app_desktop_entries;
use refit_core::executor::{execute_rollback_streaming, execute_updates_streaming, find_companion_bin};
use refit_core::harmony::apply_harmony_fix;
use refit_core::model::{UpdateSnapshot, Urgency};
use refit_core::preflight::{enriched_user_path, find_in_path};
use refit_core::providers::scan_all;
use refit_core::settings::{PostCleanupPolicy, RefitSettings};
use refit_core::storage::RefitStore;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Mutex;
use zbus::object_server::SignalEmitter;
use zbus::{connection, interface};

const BUS_NAME: &str = "dev.mo4tal.Refit";
const OBJECT_PATH: &str = "/dev/mo4tal/Refit";

struct DaemonState {
    status: String,
    snapshot: Option<UpdateSnapshot>,
    active_run_id: Option<String>,
}

struct RefitManager {
    state: Arc<Mutex<DaemonState>>,
}

/// Ensures D-Bus-activated child GUI/TUI processes always receive `XDG_RUNTIME_DIR`,
/// `WAYLAND_DISPLAY`, `DISPLAY`, and user toolchain `PATH` even if `dbus-daemon` omitted them.
fn configure_desktop_env(cmd: &mut Command) {
    let uid = fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(1000);
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("/run/user/{uid}"));

    cmd.env("XDG_RUNTIME_DIR", &runtime_dir);
    cmd.env("PATH", enriched_user_path());

    let has_wayland = std::env::var("WAYLAND_DISPLAY").ok().is_some_and(|v| !v.is_empty());
    if !has_wayland {
        let rt_path = PathBuf::from(&runtime_dir);
        if rt_path.join("wayland-0").exists() {
            cmd.env("WAYLAND_DISPLAY", "wayland-0");
        } else if let Ok(entries) = fs::read_dir(&rt_path) {
            for e in entries.flatten() {
                let name = e.file_name();
                let s = name.to_string_lossy();
                if s.starts_with("wayland-") && !s.ends_with(".lock") {
                    cmd.env("WAYLAND_DISPLAY", s.as_ref());
                    break;
                }
            }
        }
    }

    let has_x11 = std::env::var("DISPLAY").ok().is_some_and(|v| !v.is_empty());
    if !has_x11 && Path::new("/tmp/.X11-unix/X0").exists() {
        cmd.env("DISPLAY", ":0");
    }
}

fn snapshot_metrics(snap: &UpdateSnapshot) -> (u32, u32, u64) {
    let total = snap.items.len() as u32;
    let critical_hw = snap
        .items
        .iter()
        .filter(|i| matches!(i.urgency, Urgency::CriticalHardware | Urgency::CriticalKernel))
        .count() as u32;
    let dl_bytes: u64 = snap.items.iter().map(|i| i.download_bytes).sum();
    (total, critical_hw, dl_bytes)
}

#[interface(name = "dev.mo4tal.Refit.Manager1")]
impl RefitManager {
    async fn check_updates(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>, _force: bool) -> zbus::fdo::Result<()> {
        {
            let mut st = self.state.lock().await;
            if st.status == "checking" || st.status == "applying" {
                return Ok(());
            }
            st.status = "checking".to_string();
        }

        let snap = tokio::task::spawn_blocking(|| scan_all(&HashMap::new()))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
            let _ = store.save_snapshot(&snap);
        }

        let (total, critical_hw, dl_bytes) = snapshot_metrics(&snap);

        {
            let mut st = self.state.lock().await;
            st.status = if snap.reboot_required {
                "reboot_pending".to_string()
            } else {
                "idle".to_string()
            };
            st.snapshot = Some(snap);
        }

        let _ = Self::snapshot_updated(&emitter, total, critical_hw, dl_bytes).await;
        Ok(())
    }

    async fn reload_snapshot(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) -> zbus::fdo::Result<()> {
        let cached = tokio::task::spawn_blocking(|| {
            RefitStore::open(&RefitStore::default_db_path())
                .ok()
                .and_then(|s| s.load_snapshot().ok().flatten())
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        let Some(snap) = cached else {
            return Ok(());
        };
        let (total, critical_hw, dl_bytes) = snapshot_metrics(&snap);
        {
            let mut st = self.state.lock().await;
            if st.status != "applying" {
                st.status = if snap.reboot_required {
                    "reboot_pending".to_string()
                } else {
                    "idle".to_string()
                };
            }
            st.snapshot = Some(snap);
        }
        let _ = Self::snapshot_updated(&emitter, total, critical_hw, dl_bytes).await;
        Ok(())
    }

    async fn get_snapshot(&self) -> zbus::fdo::Result<String> {
        let mem_snap = {
            let st = self.state.lock().await;
            st.snapshot.clone()
        };
        let disk_snap = RefitStore::open(&RefitStore::default_db_path())
            .ok()
            .and_then(|s| s.load_snapshot().ok().flatten());

        let chosen = match (mem_snap, disk_snap) {
            (Some(m), Some(d)) => {
                if d.generated_at_epoch >= m.generated_at_epoch {
                    Some(d)
                } else {
                    Some(m)
                }
            }
            (Some(m), None) => Some(m),
            (None, Some(d)) => Some(d),
            (None, None) => None,
        };

        if let Some(snap) = chosen {
            return serde_json::to_string(&snap).map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
        }
        Ok(r#"{"items":[],"errors":[],"detected_providers":[],"reboot_required":false}"#.to_string())
    }

    async fn get_checkpoints(&self, limit: u32) -> zbus::fdo::Result<String> {
        let lim = (limit as usize).clamp(1, 100);
        let cps = tokio::task::spawn_blocking(move || list_checkpoints(&default_checkpoints_dir(), lim))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        serde_json::to_string(&cps).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn set_provider_enabled(&self, provider_id: String, enabled: bool) -> zbus::fdo::Result<()> {
        let mut cfg = RefitSettings::load();
        cfg.set_provider_enabled(&provider_id, enabled);
        cfg.save().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    async fn run_harmony_fix(&self, fix_id: String) -> zbus::fdo::Result<String> {
        tokio::task::spawn_blocking(move || apply_harmony_fix(&fix_id))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn get_cleanup_report(&self) -> zbus::fdo::Result<String> {
        let rep = tokio::task::spawn_blocking(|| scan_cleanup_candidates(&RefitSettings::load()))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        serde_json::to_string(&rep).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn run_cleanup(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        category_ids: Vec<String>,
        orphan_pkgs: Vec<String>,
    ) -> zbus::fdo::Result<String> {
        let res = tokio::task::spawn_blocking(move || {
            let settings = RefitSettings::load();
            execute_cleanup_streaming(&settings, &category_ids, &orphan_pkgs, |_p, _c| {})
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        if let Ok(snap) = tokio::task::spawn_blocking(|| scan_all(&HashMap::new())).await {
            let metrics = snapshot_metrics(&snap);
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(&snap);
            }
            {
                let mut st = self.state.lock().await;
                st.snapshot = Some(snap);
            }
            let _ = Self::snapshot_updated(&emitter, metrics.0, metrics.1, metrics.2).await;
        }
        serde_json::to_string(&res).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn repair_desktop_entry(&self, app_id: String) -> zbus::fdo::Result<String> {
        tokio::task::spawn_blocking(move || repair_app_desktop_entries(&app_id))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn bind_app_source(&self, app_id: String, url: String) -> zbus::fdo::Result<()> {
        let mut cfg = RefitSettings::load();
        let trimmed = url.trim().to_string();
        if trimmed.is_empty() {
            cfg.custom_app_sources.remove(&app_id);
        } else {
            cfg.custom_app_sources.insert(app_id, trimmed);
        }
        cfg.save().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    async fn start_update(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        mode: String,
        selected_ids: Vec<String>,
    ) -> zbus::fdo::Result<String> {
        {
            let mut st = self.state.lock().await;
            if st.status == "applying" {
                return Err(zbus::fdo::Error::Failed("An update is already running".into()));
            }
            st.status = "applying".to_string();
        }

        // Pre-check: ALWAYS perform a fresh verification scan before applying any updates
        let _ = Self::progress_changed(&emitter, "active", "checking", "refit", 0.05, 0).await;
        let fresh_pre = tokio::task::spawn_blocking(|| scan_all(&HashMap::new()))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let pre_metrics = snapshot_metrics(&fresh_pre);
        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
            let _ = store.save_snapshot(&fresh_pre);
        }

        let target_items: Vec<_> = if selected_ids.is_empty() {
            fresh_pre.items.iter().filter(|i| !i.held).cloned().collect()
        } else {
            fresh_pre
                .items
                .iter()
                .filter(|i| !i.held && selected_ids.contains(&i.id))
                .cloned()
                .collect()
        };

        if target_items.is_empty() {
            let reboot_req = fresh_pre.reboot_required;
            {
                let mut st = self.state.lock().await;
                st.status = if reboot_req {
                    "reboot_pending".to_string()
                } else {
                    "idle".to_string()
                };
                st.active_run_id = None;
                st.snapshot = Some(fresh_pre);
            }
            let _ = Self::snapshot_updated(&emitter, pre_metrics.0, pre_metrics.1, pre_metrics.2).await;
            let _ = Self::update_finished(&emitter, "already_up_to_date", "already_up_to_date", reboot_req, vec![]).await;
            return Ok("already_up_to_date".to_string());
        }

        {
            let mut st = self.state.lock().await;
            st.snapshot = Some(fresh_pre);
        }

        let _ = Self::progress_changed(&emitter, "active", "applying", "refit", 0.15, 0).await;

        let mode_c = mode.clone();
        let res = tokio::task::spawn_blocking(move || {
            execute_updates_streaming(&mode_c, &target_items, true, |_prov, _chunk| {})
        })
        .await;

        // Optional non-blocking safe auto-cleanup after updates when configured (`AutoSafeOnly`)
        let settings_after = RefitSettings::load();
        if settings_after.post_update_cleanup_policy == PostCleanupPolicy::AutoSafeOnly {
            let _ = tokio::task::spawn_blocking(move || {
                let rep = scan_cleanup_candidates(&settings_after);
                let safe_user_cats: Vec<String> = rep
                    .categories
                    .into_iter()
                    .filter(|c| c.tier == CleanupTier::Safe && !c.needs_root)
                    .map(|c| c.id)
                    .collect();
                if !safe_user_cats.is_empty() {
                    let _ = execute_cleanup_streaming(&settings_after, &safe_user_cats, &[], |_p, _c| {});
                }
            })
            .await;
        }

        // Post-check: ALWAYS perform a final verification scan after updating
        let refreshed = tokio::task::spawn_blocking(|| scan_all(&HashMap::new())).await.ok();
        let mut metrics = (0u32, 0u32, 0u64);
        let mut final_reboot = false;
        if let Some(ref snap) = refreshed {
            metrics = snapshot_metrics(snap);
            final_reboot = snap.reboot_required;
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(snap);
            }
        }

        {
            let mut st = self.state.lock().await;
            st.status = if final_reboot {
                "reboot_pending".to_string()
            } else {
                "idle".to_string()
            };
            st.active_run_id = None;
            if let Some(snap) = refreshed {
                st.snapshot = Some(snap);
            }
        }

        match res {
            Ok(Ok(manifest)) => {
                let _ = Self::snapshot_updated(&emitter, metrics.0, metrics.1, metrics.2).await;
                let _ = Self::update_finished(
                    &emitter,
                    &manifest.run_id,
                    &manifest.status,
                    manifest.reboot_required || final_reboot,
                    vec![],
                )
                .await;
                Ok(manifest.run_id)
            }
            _ => {
                let _ = Self::snapshot_updated(&emitter, metrics.0, metrics.1, metrics.2).await;
                let _ = Self::update_finished(&emitter, "err", "failed", final_reboot, vec![]).await;
                Err(zbus::fdo::Error::Failed("Update execution failed".into()))
            }
        }
    }

    async fn rollback_checkpoint(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        checkpoint_id: String,
    ) -> zbus::fdo::Result<String> {
        {
            let mut st = self.state.lock().await;
            if st.status == "applying" {
                return Err(zbus::fdo::Error::Failed("An operation is already running".into()));
            }
            st.status = "applying".to_string();
        }

        let cp_id = checkpoint_id.clone();
        let res = tokio::task::spawn_blocking(move || execute_rollback_streaming(&cp_id, |_p, _c| {})).await;

        let refreshed = tokio::task::spawn_blocking(|| scan_all(&HashMap::new())).await.ok();
        let mut metrics = (0u32, 0u32, 0u64);
        if let Some(ref snap) = refreshed {
            metrics = snapshot_metrics(snap);
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(snap);
            }
        }
        {
            let mut st = self.state.lock().await;
            st.status = "idle".to_string();
            if let Some(snap) = refreshed {
                st.snapshot = Some(snap);
            }
        }

        match res {
            Ok(Ok(manifest)) => {
                let _ = Self::update_finished(&emitter, &manifest.run_id, &manifest.status, manifest.reboot_required, vec![]).await;
                let _ = Self::snapshot_updated(&emitter, metrics.0, metrics.1, metrics.2).await;
                Ok(manifest.run_id)
            }
            Ok(Err(e)) => Err(zbus::fdo::Error::Failed(e.to_string())),
            Err(e) => Err(zbus::fdo::Error::Failed(e.to_string())),
        }
    }

    async fn cancel_update(&self, _run_id: String) -> zbus::fdo::Result<()> {
        let mut st = self.state.lock().await;
        st.active_run_id = None;
        if st.status == "applying" {
            st.status = "idle".to_string();
        }
        Ok(())
    }

    async fn open_gui(&self, view: String) -> zbus::fdo::Result<()> {
        let bin = find_companion_bin("refit-gui")
            .ok_or_else(|| zbus::fdo::Error::Failed("refit-gui executable not found".into()))?;
        let mut cmd = Command::new(bin);
        if !view.trim().is_empty() && view != "overview" {
            cmd.args(["--view", view.trim()]);
        }
        configure_desktop_env(&mut cmd);
        cmd.spawn()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    async fn open_tui(&self, _view: String) -> zbus::fdo::Result<()> {
        let tui = find_companion_bin("refit-tui")
            .ok_or_else(|| zbus::fdo::Error::Failed("refit-tui executable not found".into()))?;
        for (term, flag) in [
            ("xdg-terminal-exec", None),
            ("ptyxis", Some("--")),
            ("kgx", Some("-e")),
            ("ghostty", Some("-e")),
            ("gnome-terminal", Some("--")),
            ("alacritty", Some("-e")),
            ("kitty", Some("--")),
        ] {
            if let Some(tbin) = find_in_path(term) {
                let mut cmd = Command::new(tbin);
                configure_desktop_env(&mut cmd);
                if let Some(f) = flag {
                    cmd.arg(f);
                }
                cmd.arg(&tui);
                cmd.spawn().map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
                return Ok(());
            }
        }
        Err(zbus::fdo::Error::Failed("No terminal emulator found".into()))
    }

    #[zbus(signal)]
    async fn snapshot_updated(emitter: &SignalEmitter<'_>, total: u32, critical_hw: u32, download_bytes: u64) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn progress_changed(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        phase: &str,
        provider: &str,
        fraction: f64,
        bytes_per_sec: u64,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn update_finished(
        emitter: &SignalEmitter<'_>,
        run_id: &str,
        status: &str,
        reboot_required: bool,
        restart_apps: Vec<String>,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    async fn state(&self) -> String {
        self.state.lock().await.status.clone()
    }

    #[zbus(property)]
    async fn companion_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--once-scan") {
        let snap = scan_all(&HashMap::new());
        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
            let _ = store.save_snapshot(&snap);
        }
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(());
    }

    let cached = RefitStore::open(&RefitStore::default_db_path())
        .ok()
        .and_then(|s| s.load_snapshot().ok().flatten());

    let manager = RefitManager {
        state: Arc::new(Mutex::new(DaemonState {
            status: "idle".to_string(),
            snapshot: cached,
            active_run_id: None,
        })),
    };

    let _conn = connection::Builder::session()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, manager)?
        .build()
        .await?;

    std::future::pending::<()>().await;
    Ok(())
}
