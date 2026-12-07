# Refit Architecture & Engineering Reference

## 1. Workspace Layout

| Path | Responsibility |
| :--- | :--- |
| `crates/refit-core/` | Pure-Rust shared engine: 44-provider catalog & parsers (including universal Antigravity 2.0 & CLI updater), deep app discovery & upstream radar (`discovery.rs`), two-tier rollback-safe cleanup (`cleanup.rs`), 6-tier case-preserving icon resolver (`icons.rs`), Xcursor binary codec & resizer, Git Blob SHA-1 & archive verifier, EDID/PCIe/NVMe/USB/BT hardware scanner, 28-rule System Harmony engine, SQLite store, checkpoints, and 12-class self-healing executor. |
| `crates/refit-daemon/` | `refitd`: On-demand Session D-Bus service (`dev.mo4tal.Refit`, `/dev/mo4tal/Refit`, interface `dev.mo4tal.Refit.Manager1`). |
| `crates/refit-gui/` | `refit-gui` (`dev.mo4tal.Refit.Gui`): Adaptive GTK4 + Libadwaita desktop workstation with `GtkPaned` resizable inspector and `AdwBottomSheet` live raw log drawer. |
| `crates/refit-tui/` | `refit-tui`: Adaptive 4-breakpoint Ratatui + Crossterm terminal workstation with `TestBackend` SVG exporter and `NO_COLOR` support. |
| `crates/refit-helper/` | Optional root Polkit broker verifying caller identity with `SO_PEERCRED` over a `0600` Unix socket. |
| `extension/` | Pure GJS/ESM GNOME Shell 46–51 extension (`refit@mo4tal.dev`), strictly separated between Shell runtime (`extension.js`, `lib/`) and GTK4/Adwaita preferences (`prefs.js`). |
| `tests/` | 64 GJS core unit tests (`test_core.js`), automated EGO static compliance gate (`check_ego.py`), and D-Bus/smoke harnesses. |

## 2. D-Bus Contract (`dev.mo4tal.Refit.Manager1`)

- **Bus Name:** `dev.mo4tal.Refit` (Session Bus, auto-activated via `~/.local/share/dbus-1/services/dev.mo4tal.Refit.service` or `/usr/share/dbus-1/services/dev.mo4tal.Refit.service`)
- **Object Path:** `/dev/mo4tal/Refit`
- **Methods:**
  - `CheckUpdates(force: b) -> ()` (emits `SnapshotUpdated(total: u, critical_hw: u, download_bytes: t)`)
  - `GetSnapshot() -> s` (JSON `UpdateSnapshot`)
  - `StartUpdate(mode: s, item_ids: as) -> s`
  - `GetCheckpoints(limit: u) -> s`
  - `RollbackCheckpoint(checkpoint_id: s) -> s`
  - `SetProviderEnabled(provider_id: s, enabled: b) -> ()`
  - `RunHarmonyFix(fix_id: s) -> s`
  - `GetCleanupReport() -> s`
  - `RunCleanup(category_ids: as, orphan_packages: as) -> s`
  - `RepairDesktopEntry(app_id: s) -> s`
  - `BindAppSource(app_id: s, source_url: s) -> s`
  - `OpenGui(view: s) -> ()` / `OpenTui() -> ()`

## 3. Non-Blocking Scheduler & Execution Guarantees

1. **Idle Priority Scanning:** Worker threads invoke `sched_setscheduler(0, SCHED_IDLE, ...)` and `syscall(SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, IOPRIO_PRIO_VALUE(IOPRIO_CLASS_IDLE, 0))` so package metadata decompression never competes with the Wayland compositor or audio threads.
2. **Bounded Wall-Clock Timeouts:** Every external probe (`run_cmd_timeout`) drains `stdout` and `stderr` on dedicated reader threads with `Stdio::null()` stdin and hard timeouts (`800 ms` – `25 s`), terminating hung child processes cleanly.
3. **Cross-Distro Binary Resolution:** Privileged escalation (`resolve_pkexec_path`) dynamically probes `/run/wrappers/bin/pkexec` (NixOS) alongside `/usr/bin/pkexec` and `PATH`, while system package tools (`resolve_sys_bin`) probe `/run/current-system/sw/bin`, `/sbin`, `/usr/sbin`, `/usr/bin`, and `/bin`.
