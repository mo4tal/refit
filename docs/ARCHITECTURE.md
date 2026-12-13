# Refit Architecture & Engineering Reference

## 1. Workspace Layout

| Path | Responsibility |
| :--- | :--- |
| `crates/refit-core/` | Pure-Rust shared engine: 30-provider Arch/CachyOS &amp; universal/developer catalog (`catalog.rs`, `providers.rs`), unified version engine (`version.rs`), deep app discovery &amp; upstream radar (`discovery.rs`), anti-bloat Pacman dependency-graph &amp; Haskell chain analyzer + two-tier rollback-safe cleanup (`cleanup.rs`), 6-tier case-preserving icon resolver (`icons.rs`), Xcursor binary codec &amp; resizer, Git Blob SHA-1 &amp; archive verifier, EDID/PCIe/NVMe/USB/BT hardware scanner, 29-rule System Harmony engine (`harmony.rs`), SQLite store, checkpoints, and two-lane self-healing executor (`executor.rs`, `orchestrator.rs`). |
| `crates/refit-daemon/` | `refitd`: On-demand Session D-Bus service (`dev.mo4tal.Refit`, `/dev/mo4tal/Refit`, interface `dev.mo4tal.Refit.Manager1`). |
| `crates/refit-gui/` | `refit-gui` (`dev.mo4tal.Refit.Gui`): Adaptive GTK4 + Libadwaita desktop workstation split into dedicated view modules (`src/views/{updates,themes,hardware,harmony,apps_cleanup,history,providers}.rs`), `GtkPaned` resizable inspector, and `AdwBottomSheet` live raw log drawer. |
| `crates/refit-tui/` | `refit-tui`: Adaptive 4-breakpoint Ratatui + Crossterm terminal workstation with `TestBackend` SVG exporter and `NO_COLOR` support. |
| `extension/` | Pure GJS/ESM GNOME Shell 46–51 extension (`refit@mo4tal.dev`), strictly separated between Shell runtime (`extension.js`, `lib/`) and GTK4/Adwaita preferences (`prefs.js`). |
| `tests/` | 92 GJS core unit tests (`test_core.js`), 57 Rust workspace tests, automated EGO static compliance gate (`check_ego.py`), and D-Bus/smoke harnesses. |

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
3. **Cross-Distro Binary Resolution:** Privileged escalation (`resolve_pkexec_path`) dynamically probes `/run/wrappers/bin/pkexec` alongside `/usr/bin/pkexec` and `PATH`, while system package tools (`resolve_sys_bin`) probe `/run/current-system/sw/bin`, `/sbin`, `/usr/sbin`, `/usr/bin`, and `/bin`.
4. **Anti-Bloat & Ephemeral Dependency Hygiene:**
   - **AUR Build Hygiene (`executor.rs`, `extension/lib/updater.js`):** Passes `--removemake` to `paru`/`yay` by default (`remove_aur_makedepends: true`) so compile-time `makedepends` / `checkdepends` are removed immediately after installation.
   - **Post-Update Ephemeral Orphan Pruning (`executor.rs`):** Snapshots `pacman -Qdttq` before and after OS/AUR update lanes (`auto_prune_new_orphans: true`) and automatically removes only *newly* orphaned `--asdeps` packages (`post - pre`), strictly excluding pre-existing orphans and critical kernel/boot/driver packages (`dkms`, `linux*`, `nvidia*`, `mesa*`, `systemd*`, `limine*`, `grub*`).
   - **Pure-Rust Pacman Dependency-Graph & Haskell Bloat Analyzer (`cleanup.rs`, `harmony.rs`):** Parses `/var/lib/pacman/local/*/desc` (`%NAME%`, `%SIZE%`, `%REASON%`, `%DEPENDS%`, `%OPTDEPENDS%`, `%PROVIDES%`) in `< 5 ms` without subprocesses to separate `Safe` ephemeral build-only orphans (`pacman_build_orphans`) from `Caution` general orphans (`pacman_orphans`) and to identify isolated dynamic-Haskell library chains (e.g. `pandoc-cli` -> `ghc-libs` + 200+ `haskell-*`) with zero external required/optional dependents and no explicitly installed Haskell developer toolchain.
