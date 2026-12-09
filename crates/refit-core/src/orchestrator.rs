// SPDX-License-Identifier: GPL-3.0-or-later
// Unified, lock-protected update orchestration shared by `refitd`, `refit-gui`, and `refit-tui`.

use crate::cleanup::{execute_cleanup_streaming_with_report, scan_cleanup_candidates, CleanupTier};
use crate::executor::{execute_updates_with_control, CancelFlag, UpdateProgressEvent};
use crate::model::{RunManifest, UpdateItem, UpdateSnapshot};
use crate::paths::default_update_lock_path;
use crate::providers::{scan_all_scoped, ScanScope};
use crate::settings::{PostCleanupPolicy, RefitSettings};
use crate::storage::{notify_daemon_snapshot_updated, RefitStore};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

pub struct UpdateProcessLock {
    _file: File,
}

impl Drop for UpdateProcessLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Acquires an exclusive non-blocking advisory lock across `refitd`, `refit-gui`, and `refit-tui`
/// so two Refit frontends can never execute concurrent updates.
pub fn acquire_update_lock() -> Result<UpdateProcessLock, String> {
    let lock_path = default_update_lock_path();
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("Güncelleme kilidi açılamadı: {e}"))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err("Başka bir Refit güncelleme işlemi şu an çalışıyor.".into());
    }
    Ok(UpdateProcessLock { _file: file })
}

#[allow(clippy::large_enum_variant)]
pub enum OrchestratedResult {
    AlreadyUpToDate(UpdateSnapshot),
    Completed {
        manifest: RunManifest,
        post_snapshot: UpdateSnapshot,
    },
}

/// Runs the canonical pre-check -> verified update -> optional AutoSafeOnly cleanup -> post-check flow.
pub fn run_verified_update<F, P>(
    mode: &str,
    selected_ids: Option<&HashSet<String>>,
    previous_snapshot: Option<&UpdateSnapshot>,
    notify_daemon: bool,
    cancel: Option<CancelFlag>,
    mut on_line: F,
    mut on_progress: P,
) -> Result<OrchestratedResult, String>
where
    F: FnMut(&str, &str) + Send,
    P: FnMut(UpdateProgressEvent) + Send,
{
    let _lock = acquire_update_lock()?;
    let settings = RefitSettings::load();

    on_progress(UpdateProgressEvent {
        phase: "checking".into(),
        provider: "refit".into(),
        step_index: 0,
        total_steps: 1,
        fraction: 0.05,
    });
    on_line("refit", "=== [refit] Güncelleme öncesi son denetim yapılıyor… ===\n");

    let pre_scope = if let (Some(sel), Some(prev)) = (selected_ids, previous_snapshot) {
        let target_providers: HashSet<String> = prev
            .items
            .iter()
            .filter(|i| sel.contains(&i.id))
            .map(|i| i.provider.clone())
            .collect();
        if target_providers.is_empty() {
            ScanScope::UpdatesOnly
        } else {
            ScanScope::Providers(target_providers)
        }
    } else {
        ScanScope::UpdatesOnly
    };
    let pre_snap = scan_all_scoped(&HashMap::new(), &settings, pre_scope.clone(), previous_snapshot);
    if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
        let _ = store.save_snapshot(&pre_snap);
        if notify_daemon {
            notify_daemon_snapshot_updated();
        }
    }

    let target_items: Vec<UpdateItem> = match selected_ids {
        Some(ids) if !ids.is_empty() => pre_snap
            .items
            .iter()
            .filter(|i| !i.held && ids.contains(&i.id))
            .cloned()
            .collect(),
        _ => pre_snap.items.iter().filter(|i| !i.held).cloned().collect(),
    };

    if target_items.is_empty() {
        on_line(
            "refit",
            "=== [refit] Son denetimde bekleyen güncelleme kalmadı (sistem zaten güncel). ===\n",
        );
        return Ok(OrchestratedResult::AlreadyUpToDate(pre_snap));
    }

    // Include held items AND unselected pacman items as `held = true` so `build_execution_plan` passes `--ignore`
    let mut exec_items = target_items;
    let selected_set: HashSet<String> = exec_items.iter().map(|i| i.id.clone()).collect();
    for item in &pre_snap.items {
        if item.held {
            exec_items.push(item.clone());
        } else if item.provider == "pacman" && !selected_set.contains(&item.id) {
            let mut ignored = item.clone();
            ignored.held = true;
            exec_items.push(ignored);
        }
    }

    on_progress(UpdateProgressEvent {
        phase: "applying".into(),
        provider: "refit".into(),
        step_index: 0,
        total_steps: exec_items.iter().filter(|i| !i.held).count(),
        fraction: 0.15,
    });

    let manifest = execute_updates_with_control(
        mode,
        &exec_items,
        true,
        cancel,
        &mut on_line,
        &mut on_progress,
    )
    .map_err(|e| e.to_string())?;

    // Only run post-update AutoSafeOnly cleanup when updates actually succeeded (or partially succeeded with real updates)
    let allow_post_cleanup = manifest.status == "success"
        || (manifest.status == "partial" && manifest.updated_count > 0);
    if allow_post_cleanup {
        let settings_after = RefitSettings::load();
        if settings_after.post_update_cleanup_policy == PostCleanupPolicy::AutoSafeOnly {
            let rep = scan_cleanup_candidates(&settings_after);
            let safe_user_cats: Vec<String> = rep
                .categories
                .into_iter()
                .filter(|c| c.tier == CleanupTier::Safe && !c.needs_root)
                .map(|c| c.id)
                .collect();
            if !safe_user_cats.is_empty() {
                let cached_cleanup = (!pre_snap.cleanup_report.categories.is_empty()).then_some(&pre_snap.cleanup_report);
        let _ = execute_cleanup_streaming_with_report(&settings_after, &safe_user_cats, &[], cached_cleanup, &mut on_line);
            }
        }
    }

    on_progress(UpdateProgressEvent {
        phase: "verifying".into(),
        provider: "refit".into(),
        step_index: 1,
        total_steps: 1,
        fraction: 0.95,
    });

    let settings_post = RefitSettings::load();
    let post_snapshot = scan_all_scoped(&HashMap::new(), &settings_post, pre_scope, Some(&pre_snap));
    if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
        let _ = store.save_snapshot(&post_snapshot);
        if notify_daemon {
            notify_daemon_snapshot_updated();
        }
    }

    Ok(OrchestratedResult::Completed {
        manifest,
        post_snapshot,
    })
}
