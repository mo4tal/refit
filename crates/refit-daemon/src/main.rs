// SPDX-License-Identifier: GPL-3.0-or-later
// `refitd` — On-Demand Session D-Bus Service (`dev.mo4tal.Refit`)
// Non-blocking D-Bus methods, real progress & cancellation, zombie-free process launch,
// and unified `refit_core::orchestrator` execution.

use refit_core::checkpoint::{default_checkpoints_dir, list_checkpoints};
use refit_core::cleanup::{execute_cleanup_streaming, scan_cleanup_candidates};
use refit_core::discovery::repair_app_desktop_entries;
use refit_core::executor::{execute_rollback_streaming, find_companion_bin, CancelFlag};
use refit_core::harmony::apply_harmony_fix;
use refit_core::model::{RunManifest, UpdateSnapshot, Urgency};
use refit_core::orchestrator::{acquire_update_lock, run_verified_update, OrchestratedResult};
use refit_core::preflight::enriched_user_path;
use refit_core::providers::scan_all;
use refit_core::settings::RefitSettings;
use refit_core::storage::RefitStore;
use refit_core::util::resolve_terminal_argv;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use zbus::object_server::SignalEmitter;
use zbus::{connection, interface};

const BUS_NAME: &str = "dev.mo4tal.Refit";
const OBJECT_PATH: &str = "/dev/mo4tal/Refit";

#[derive(Clone)]
enum DaemonOpState {
    Idle { reboot_pending: bool },
    Checking { prev_reboot: bool },
    Applying { _op: &'static str, _run_id: Option<String>, prev_reboot: bool },
}

impl DaemonOpState {
    fn as_status_str(&self) -> &'static str {
        match self {
            Self::Idle { reboot_pending: true } => "reboot_pending",
            Self::Idle { reboot_pending: false } => "idle",
            Self::Checking { .. } => "checking",
            Self::Applying { .. } => "applying",
        }
    }

    fn is_busy(&self) -> bool {
        !matches!(self, Self::Idle { .. })
    }

    fn reboot_pending(&self) -> bool {
        match *self {
            Self::Idle { reboot_pending } => reboot_pending,
            Self::Checking { prev_reboot } | Self::Applying { prev_reboot, .. } => prev_reboot,
        }
    }
}

struct OpResetGuard {
    state: Arc<Mutex<DaemonState>>,
    fallback_reboot: bool,
    committed: bool,
}

impl OpResetGuard {
    fn new(state: Arc<Mutex<DaemonState>>, fallback_reboot: bool) -> Self {
        Self { state, fallback_reboot, committed: false }
    }

    fn disarm(&mut self) {
        self.committed = true;
    }
}

impl Drop for OpResetGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let state = Arc::clone(&self.state);
        let rb = self.fallback_reboot;
        if let Ok(mut st) = state.try_lock() {
            st.op_state = DaemonOpState::Idle { reboot_pending: rb };
            st.active_run_id = None;
            st.cancel_flag = None;
        } else {
            tokio::spawn(async move {
                let mut st = state.lock().await;
                st.op_state = DaemonOpState::Idle { reboot_pending: rb };
                st.active_run_id = None;
                st.cancel_flag = None;
            });
        }
    }
}

struct DaemonState {
    op_state: DaemonOpState,
    snapshot: Option<UpdateSnapshot>,
    active_run_id: Option<String>,
    cancel_flag: Option<CancelFlag>,
    last_run: Option<RunManifest>,
}

struct RefitManager {
    state: Arc<Mutex<DaemonState>>,
    conn: Arc<tokio::sync::OnceCell<zbus::Connection>>,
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

fn spawn_and_reap(mut cmd: Command) -> std::io::Result<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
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
    async fn check_updates(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>, force: bool) -> zbus::fdo::Result<()> {
        let prev_reboot = {
            let mut st = self.state.lock().await;
            if st.op_state.is_busy() {
                return Ok(());
            }
            if !force {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                if st.snapshot.as_ref().is_some_and(|s| now.saturating_sub(s.generated_at_epoch) < 60) {
                    return Ok(());
                }
            }
            let rb = st.op_state.reboot_pending();
            st.op_state = DaemonOpState::Checking { prev_reboot: rb };
            rb
        };
        let mut guard_reset = OpResetGuard::new(Arc::clone(&self.state), prev_reboot);

        let snap = tokio::task::spawn_blocking(|| {
            let s = scan_all(&HashMap::new());
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(&s);
            }
            s
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        let (total, critical_hw, dl_bytes) = snapshot_metrics(&snap);

        {
            let mut st = self.state.lock().await;
            st.op_state = DaemonOpState::Idle { reboot_pending: snap.reboot_required };
            st.snapshot = Some(snap);
        }
        guard_reset.disarm();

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
            if !st.op_state.is_busy() {
                st.op_state = DaemonOpState::Idle { reboot_pending: snap.reboot_required };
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
        let disk_snap = tokio::task::spawn_blocking(|| {
            RefitStore::open(&RefitStore::default_db_path())
                .ok()
                .and_then(|s| s.load_snapshot().ok().flatten())
        })
        .await
        .ok()
        .flatten();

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

    async fn get_last_run_manifest(&self) -> zbus::fdo::Result<String> {
        let mem = {
            let st = self.state.lock().await;
            st.last_run.clone()
        };
        if let Some(m) = mem {
            return serde_json::to_string(&m).map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
        }
        let disk = tokio::task::spawn_blocking(|| {
            RefitStore::open(&RefitStore::default_db_path())
                .ok()
                .and_then(|s| s.recent_runs(1).ok())
                .and_then(|mut v| v.pop())
        })
        .await
        .ok()
        .flatten();
        if let Some(m) = disk {
            return serde_json::to_string(&m).map_err(|e| zbus::fdo::Error::Failed(e.to_string()));
        }
        Ok("{}".to_string())
    }

    async fn get_checkpoints(&self, limit: u32) -> zbus::fdo::Result<String> {
        let lim = (limit as usize).clamp(1, 100);
        let cps = tokio::task::spawn_blocking(move || list_checkpoints(&default_checkpoints_dir(), lim))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        serde_json::to_string(&cps).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    async fn set_provider_enabled(&self, provider_id: String, enabled: bool) -> zbus::fdo::Result<()> {
        tokio::task::spawn_blocking(move || {
            let mut cfg = RefitSettings::load();
            cfg.set_provider_enabled(&provider_id, enabled);
            cfg.save()
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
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
        let prev_reboot = {
            let mut st = self.state.lock().await;
            if st.op_state.is_busy() {
                return Err(zbus::fdo::Error::Failed("An operation is already running".into()));
            }
            let rb = st.op_state.reboot_pending();
            st.op_state = DaemonOpState::Applying {
                _op: "cleanup",
                _run_id: None,
                prev_reboot: rb,
            };
            rb
        };
        let mut guard_reset = OpResetGuard::new(Arc::clone(&self.state), prev_reboot);

        let res = tokio::task::spawn_blocking(move || {
            let _lock = acquire_update_lock().map_err(std::io::Error::other)?;
            let settings = RefitSettings::load();
            execute_cleanup_streaming(&settings, &category_ids, &orphan_pkgs, |_p, _c| {})
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        if let Ok(snap) = tokio::task::spawn_blocking(|| {
            let s = scan_all(&HashMap::new());
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(&s);
            }
            s
        })
        .await
        {
            let metrics = snapshot_metrics(&snap);
            {
                let mut st = self.state.lock().await;
                st.op_state = DaemonOpState::Idle { reboot_pending: snap.reboot_required || prev_reboot };
                st.snapshot = Some(snap);
            }
            guard_reset.disarm();
            let _ = Self::snapshot_updated(&emitter, metrics.0, metrics.1, metrics.2).await;
        } else {
            let mut st = self.state.lock().await;
            st.op_state = DaemonOpState::Idle { reboot_pending: prev_reboot };
            guard_reset.disarm();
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
        tokio::task::spawn_blocking(move || {
            let mut cfg = RefitSettings::load();
            let trimmed = url.trim().to_string();
            if trimmed.is_empty() {
                cfg.custom_app_sources.remove(&app_id);
            } else {
                cfg.custom_app_sources.insert(app_id, trimmed);
            }
            cfg.save()
        })
        .await
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
        .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Starts an update asynchronously and returns a `run_id` immediately (zero D-Bus 25s timeout).
    /// Progress is streamed via `ProgressChanged`, and completion via `SnapshotUpdated` + `UpdateFinished`.
    async fn start_update(
        &self,
        mode: String,
        selected_ids: Vec<String>,
    ) -> zbus::fdo::Result<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let run_id = format!("run-{now}-{}", std::process::id());
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (prev_snap, prev_reboot) = {
            let mut st = self.state.lock().await;
            if st.op_state.is_busy() {
                return Err(zbus::fdo::Error::Failed("An operation is already running".into()));
            }
            let rb = st.op_state.reboot_pending();
            st.op_state = DaemonOpState::Applying {
                _op: "update",
                _run_id: Some(run_id.clone()),
                prev_reboot: rb,
            };
            st.active_run_id = Some(run_id.clone());
            st.cancel_flag = Some(Arc::clone(&cancel_flag));
            (st.snapshot.clone(), rb)
        };

        let state_arc = Arc::clone(&self.state);
        let conn_cell = Arc::clone(&self.conn);
        let run_id_bg = run_id.clone();

        tokio::spawn(async move {
            let mut guard_reset = OpResetGuard::new(Arc::clone(&state_arc), prev_reboot);
            let (ptx, mut prx) = tokio::sync::mpsc::unbounded_channel::<(String, String, f64)>();
            let conn_prog = Arc::clone(&conn_cell);
            let run_id_prog = run_id_bg.clone();
            let prog_task = tokio::spawn(async move {
                while let Some((phase, provider, fraction)) = prx.recv().await {
                    if let Some(conn) = conn_prog.get()
                        && let Ok(iface) = conn.object_server().interface::<_, RefitManager>(OBJECT_PATH).await {
                            let emitter = iface.signal_emitter();
                            let _ = RefitManager::progress_changed(emitter, &run_id_prog, &phase, &provider, fraction, 0).await;
                        }
                }
            });

            let selected_set: Option<HashSet<String>> = if selected_ids.is_empty() {
                None
            } else {
                Some(selected_ids.into_iter().collect())
            };
            let mode_c = if mode.trim().is_empty() { "silent".to_string() } else { mode };
            let res = tokio::task::spawn_blocking(move || {
                run_verified_update(
                    &mode_c,
                    selected_set.as_ref(),
                    prev_snap.as_ref(),
                    false,
                    Some(cancel_flag),
                    |_prov, _chunk| {},
                    move |ev| {
                        let _ = ptx.send((ev.phase, ev.provider, ev.fraction));
                    },
                )
            })
            .await;

            let _ = prog_task.await;

            let (final_run_id, final_status, final_reboot, final_snap) = match res {
                Ok(Ok(OrchestratedResult::AlreadyUpToDate(snap))) => {
                    let rb = snap.reboot_required || prev_reboot;
                    ("already_up_to_date".to_string(), "already_up_to_date".to_string(), rb, Some(snap))
                }
                Ok(Ok(OrchestratedResult::Completed { manifest, post_snapshot })) => {
                    let rb = manifest.reboot_required || post_snapshot.reboot_required || prev_reboot;
                    let rid = manifest.run_id.clone();
                    let st = manifest.status.clone();
                    {
                        let mut guard = state_arc.lock().await;
                        guard.last_run = Some(manifest);
                    }
                    (rid, st, rb, Some(post_snapshot))
                }
                Ok(Err(e)) => {
                    let now_ep = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                    let mut guard = state_arc.lock().await;
                    guard.last_run = Some(RunManifest {
                        run_id: run_id_bg.clone(),
                        mode: "silent".into(),
                        started_at_epoch: now_ep,
                        finished_at_epoch: now_ep,
                        status: "failed".into(),
                        updated_count: 0,
                        failed_count: 1,
                        skipped_count: 0,
                        reboot_required: prev_reboot,
                        providers: vec![],
                        failed_providers: vec![],
                        checkpoint_id: None,
                        diagnostics: vec![refit_core::diagnostics::DiagnosticFinding {
                            kind: refit_core::diagnostics::FailureKind::Unknown,
                            title: "Güncelleme Başlatılamadı".into(),
                            explanation: e,
                            auto_fix_argv: None,
                            retry_backoff_ms: None,
                        }],
                        self_healed_count: 0,
                        boot_health_warning: None,
                        pending_config_files: vec![],
                        log_bytes: 0,
                        truncated: false,
                    });
                    (run_id_bg.clone(), "failed".to_string(), prev_reboot, None)
                }
                Err(_) => (run_id_bg.clone(), "failed".to_string(), prev_reboot, None),
            };

            let metrics = final_snap.as_ref().map(snapshot_metrics);
            {
                let mut guard = state_arc.lock().await;
                guard.op_state = DaemonOpState::Idle { reboot_pending: final_reboot };
                guard.active_run_id = None;
                guard.cancel_flag = None;
                if let Some(snap) = final_snap {
                    guard.snapshot = Some(snap);
                }
            }
            guard_reset.disarm();

            if let Some(conn) = conn_cell.get()
                && let Ok(iface) = conn.object_server().interface::<_, RefitManager>(OBJECT_PATH).await {
                    let emitter = iface.signal_emitter();
                    if let Some((tot, crit, bytes)) = metrics {
                        let _ = RefitManager::snapshot_updated(emitter, tot, crit, bytes).await;
                    }
                    let _ = RefitManager::update_finished(
                        emitter,
                        &final_run_id,
                        &final_status,
                        final_reboot,
                        vec![],
                    )
                    .await;
                }
        });

        Ok(run_id)
    }

    async fn rollback_checkpoint(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        checkpoint_id: String,
    ) -> zbus::fdo::Result<String> {
        let prev_reboot = {
            let mut st = self.state.lock().await;
            if st.op_state.is_busy() {
                return Err(zbus::fdo::Error::Failed("An operation is already running".into()));
            }
            let rb = st.op_state.reboot_pending();
            st.op_state = DaemonOpState::Applying {
                _op: "rollback",
                _run_id: Some(checkpoint_id.clone()),
                prev_reboot: rb,
            };
            rb
        };
        let mut guard_reset = OpResetGuard::new(Arc::clone(&self.state), prev_reboot);

        let cp_id = checkpoint_id.clone();
        let res = tokio::task::spawn_blocking(move || {
            let _lock = acquire_update_lock().map_err(std::io::Error::other)?;
            execute_rollback_streaming(&cp_id, |_p, _c| {})
        })
        .await;

        let refreshed = tokio::task::spawn_blocking(|| {
            let s = scan_all(&HashMap::new());
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_snapshot(&s);
            }
            s
        })
        .await
        .ok();
        let mut metrics = (0u32, 0u32, 0u64);
        let mut rb_after = prev_reboot;
        if let Some(ref snap) = refreshed {
            metrics = snapshot_metrics(snap);
            rb_after = snap.reboot_required || prev_reboot;
        }
        {
            let mut st = self.state.lock().await;
            st.op_state = DaemonOpState::Idle { reboot_pending: rb_after };
            if let Some(snap) = refreshed {
                st.snapshot = Some(snap);
            }
            if let Ok(Ok(ref manifest)) = res {
                st.last_run = Some(manifest.clone());
            }
        }
        guard_reset.disarm();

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
        let st = self.state.lock().await;
        if let Some(ref flag) = st.cancel_flag {
            flag.store(true, Ordering::SeqCst);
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
        spawn_and_reap(cmd).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(())
    }

    async fn open_tui(&self, _view: String) -> zbus::fdo::Result<()> {
        let tui = find_companion_bin("refit-tui")
            .ok_or_else(|| zbus::fdo::Error::Failed("refit-tui executable not found".into()))?;
        let argv = resolve_terminal_argv(&tui)
            .ok_or_else(|| zbus::fdo::Error::Failed("No terminal emulator found".into()))?;
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]);
        configure_desktop_env(&mut cmd);
        spawn_and_reap(cmd).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(())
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
        self.state.lock().await.op_state.as_status_str().to_string()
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
    let init_reboot = cached.as_ref().is_some_and(|s| s.reboot_required);

    let conn_cell = Arc::new(tokio::sync::OnceCell::new());
    let manager = RefitManager {
        state: Arc::new(Mutex::new(DaemonState {
            op_state: DaemonOpState::Idle { reboot_pending: init_reboot },
            snapshot: cached,
            active_run_id: None,
            cancel_flag: None,
            last_run: None,
        })),
        conn: Arc::clone(&conn_cell),
    };

    let conn = connection::Builder::session()?
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, manager)?
        .build()
        .await?;
    let _ = conn_cell.set(conn);

    std::future::pending::<()>().await;
    Ok(())
}
