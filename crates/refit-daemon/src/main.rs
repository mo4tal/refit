// SPDX-License-Identifier: GPL-3.0-or-later
// `refitd` — On-Demand Session D-Bus Service (`dev.mo4tal.Refit`)
// Real execution for Silent Update (`StartUpdate`), Rollback (`RollbackCheckpoint`),
// GUI launch (`OpenGui` -> `dev.mo4tal.Refit.Gui`), and TUI launch (`OpenTui`).

use refit_core::checkpoint::{default_checkpoints_dir, list_checkpoints};
use refit_core::executor::{execute_rollback_streaming, execute_updates_streaming, find_companion_bin};
use refit_core::harmony::apply_harmony_fix;
use refit_core::model::{UpdateSnapshot, Urgency};
use refit_core::preflight::{enriched_user_path, find_in_path};
use refit_core::providers::scan_all;
use refit_core::settings::RefitSettings;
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

    async fn get_snapshot(&self) -> zbus::fdo::Result<String> {
        let st = self.state.lock().await;
        if let Some(snap) = &st.snapshot {
            return serde_json::to_string(snap).map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
        }
        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
            if let Ok(Some(cached)) = store.load_snapshot() {
                return serde_json::to_string(&cached).map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
            }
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

    async fn start_update(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        mode: String,
        selected_ids: Vec<String>,
    ) -> zbus::fdo::Result<String> {
        let mut maybe_items = {
            let mut st = self.state.lock().await;
            if st.status == "applying" {
                return Err(zbus::fdo::Error::Failed("An update is already running".into()));
            }
            st.status = "applying".to_string();
            st.snapshot.as_ref().map(|s| s.items.clone())
        };

        // Ensure D-Bus-activated daemon never starts with empty items if extension didn't push snapshot yet
        if maybe_items.as_ref().is_none_or(|v| v.is_empty()) {
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                if let Ok(Some(cached)) = store.load_snapshot() {
                    if !cached.items.is_empty() {
                        maybe_items = Some(cached.items);
                    }
                }
            }
        }
        if maybe_items.as_ref().is_none_or(|v| v.is_empty()) {
            if let Ok(fresh) = tokio::task::spawn_blocking(|| scan_all(&HashMap::new())).await {
                maybe_items = Some(fresh.items);
            }
        }

        let all_items = maybe_items.unwrap_or_default();
        let target_items = if selected_ids.is_empty() {
            all_items
        } else {
            all_items
                .into_iter()
                .filter(|i| selected_ids.contains(&i.id))
                .collect()
        };

        let _ = Self::progress_changed(&emitter, "active", "applying", "refit", 0.15, 0).await;

        let mode_c = mode.clone();
        let res = tokio::task::spawn_blocking(move || {
            execute_updates_streaming(&mode_c, &target_items, true, |_prov, _chunk| {})
        })
        .await;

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
            st.active_run_id = None;
            if let Some(snap) = refreshed {
                st.snapshot = Some(snap);
            }
        }

        match res {
            Ok(Ok(manifest)) => {
                let _ = Self::update_finished(
                    &emitter,
                    &manifest.run_id,
                    &manifest.status,
                    manifest.reboot_required,
                    vec![],
                )
                .await;
                let _ = Self::snapshot_updated(&emitter, metrics.0, metrics.1, metrics.2).await;
                Ok(manifest.run_id)
            }
            _ => {
                let _ = Self::update_finished(&emitter, "err", "failed", false, vec![]).await;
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

    async fn open_gui(&self, _view: String) -> zbus::fdo::Result<()> {
        let bin = find_companion_bin("refit-gui")
            .ok_or_else(|| zbus::fdo::Error::Failed("refit-gui executable not found".into()))?;
        let mut cmd = Command::new(bin);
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
