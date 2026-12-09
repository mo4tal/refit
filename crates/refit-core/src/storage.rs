// SPDX-License-Identifier: GPL-3.0-or-later
// SQLite WAL Cache & Run History Store (`~/.cache/refit/refit.db`)

use crate::model::{RunManifest, UpdateSnapshot};
use crate::preflight::find_in_path;
use rusqlite::{params, Connection};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Non-blockingly notifies a running `refitd` session daemon (`dev.mo4tal.Refit`)
/// that SQLite holds a fresh snapshot, so the GNOME Shell top bar & Quick Settings
/// indicator immediately clear stale update counts after GUI/TUI scans or updates.
/// Checks `NameHasOwner` first inside the background thread so saving snapshots
/// never auto-activates `refitd` when the daemon is not running.
pub fn notify_daemon_snapshot_updated() {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() && std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        return;
    }
    let Some(gdbus) = find_in_path("gdbus") else {
        return;
    };
    std::thread::spawn(move || {
        let Ok(owner_out) = Command::new(&gdbus)
            .args([
                "call",
                "--session",
                "--timeout",
                "1",
                "--dest",
                "org.freedesktop.DBus",
                "--object-path",
                "/org/freedesktop/DBus",
                "--method",
                "org.freedesktop.DBus.NameHasOwner",
                "dev.mo4tal.Refit",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return;
        };
        if !owner_out.status.success() || !String::from_utf8_lossy(&owner_out.stdout).contains("true") {
            return;
        }
        let _ = Command::new(&gdbus)
            .args([
                "call",
                "--session",
                "--timeout",
                "2",
                "--dest",
                "dev.mo4tal.Refit",
                "--object-path",
                "/dev/mo4tal/Refit",
                "--method",
                "dev.mo4tal.Refit.Manager1.ReloadSnapshot",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

const SCHEMA_VERSION: i64 = 1;

pub struct RefitStore {
    conn: Connection,
}

impl RefitStore {
    pub fn open(db_path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = db_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let conn = Connection::open(db_path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let user_ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap_or(0);
        if user_ver < SCHEMA_VERSION {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS snapshots (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    updated_at INTEGER NOT NULL,
                    payload_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS runs (
                    run_id TEXT PRIMARY KEY,
                    mode TEXT NOT NULL,
                    started_at INTEGER NOT NULL,
                    finished_at INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    updated_count INTEGER NOT NULL,
                    reboot_required INTEGER NOT NULL,
                    manifest_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS meta_kv (
                    k TEXT PRIMARY KEY,
                    v TEXT NOT NULL
                );",
            )?;
            conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(Self { conn })
    }

    pub fn default_db_path() -> PathBuf {
        crate::paths::default_db_path()
    }

    pub fn save_snapshot(&self, snap: &UpdateSnapshot) -> rusqlite::Result<()> {
        let json = serde_json::to_string(snap)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        self.conn.execute(
            "INSERT INTO snapshots (id, updated_at, payload_json) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at, payload_json = excluded.payload_json",
            params![snap.generated_at_epoch as i64, json],
        )?;
        Ok(())
    }

    pub fn load_snapshot(&self) -> rusqlite::Result<Option<UpdateSnapshot>> {
        let mut stmt = self.conn.prepare("SELECT payload_json FROM snapshots WHERE id = 1")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            Ok(serde_json::from_str(&json).ok())
        } else {
            Ok(None)
        }
    }

    pub fn save_run(&self, manifest: &RunManifest) -> rusqlite::Result<()> {
        let json = serde_json::to_string(manifest)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        self.conn.execute(
            "INSERT OR REPLACE INTO runs (run_id, mode, started_at, finished_at, status, updated_count, reboot_required, manifest_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                manifest.run_id,
                manifest.mode,
                manifest.started_at_epoch as i64,
                manifest.finished_at_epoch as i64,
                manifest.status,
                manifest.updated_count as i64,
                manifest.reboot_required as i64,
                json,
            ],
        )?;
        let _ = self.prune_runs(100);
        Ok(())
    }

    pub fn prune_runs(&self, keep: usize) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM runs WHERE run_id NOT IN (
                SELECT run_id FROM runs ORDER BY finished_at DESC LIMIT ?1
            )",
            params![keep as i64],
        )
    }

    pub fn recent_runs(&self, limit: usize) -> rusqlite::Result<Vec<RunManifest>> {
        let mut stmt = self
            .conn
            .prepare("SELECT manifest_json FROM runs ORDER BY finished_at DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            if let Ok(m) = serde_json::from_str::<RunManifest>(&r) {
                out.push(m);
            }
        }
        Ok(out)
    }

    pub fn get_meta(&self, key: &str) -> rusqlite::Result<Option<String>> {
        let mut stmt = self.conn.prepare("SELECT v FROM meta_kv WHERE k = ?1")?;
        let mut rows = stmt.query(params![key])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get(0)?))
        } else {
            Ok(None)
        }
    }

    pub fn set_meta(&self, key: &str, value: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO meta_kv (k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![key, value],
        )?;
        Ok(())
    }
}
