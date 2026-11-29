<div align="center">

# Refit

**Universal Linux Update Workstation, Theme & Xcursor Engine, Hardware Telemetry & System Harmony Observatory**

[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg)](LICENSE)
[![GNOME Shell](https://img.shields.io/badge/GNOME_Shell-46%E2%80%9351-4A86CF?logo=gnome&logoColor=white)](extension/metadata.json)
[![GTK4 + Libadwaita](https://img.shields.io/badge/UI-GTK4_%2B_Libadwaita_%2B_Ratatui-8b5cf6)](#visual-tour)
[![Rust](https://img.shields.io/badge/Engine-Rust_2024-f97316?logo=rust&logoColor=white)](Cargo.toml)
[![Ecosystems](https://img.shields.io/badge/Package_Managers-42_Supported-10b981)](#42-supported-ecosystems)

**English** · **[Türkçe Dokümantasyon (README.tr.md)](docs/README.tr.md)** · **[Architecture & Security](docs/ARCHITECTURE.md)** · **[Security Policy](SECURITY.md)**

</div>

---

**Refit** unifies **42 Linux package managers, immutable OS updaters, developer toolchains, LVFS hardware firmware, and desktop icon/cursor/GTK/font packs** into a zero-stutter GNOME Shell extension (`refit@mo4tal.dev`), an adaptive **GTK4 + Libadwaita** desktop app (`refit-gui`), an adaptive **Ratatui** terminal UI (`refit-tui`), and an on-demand **Session D-Bus** daemon (`refitd`).

Beyond package updates, Refit inspects **low-level `/sys` & EDID hardware telemetry** and evaluates **28 cross-layer System Harmony invariants** (such as eliminating 60Hz → 165Hz login modeset blackouts across Early KMS, GDM, Mutter, and GTK4, verifying GPU PCIe lane width & Resizable BAR, and preserving custom `14×14 px` Xcursor sizes across upstream cursor theme updates).

---

## Visual Tour

### 1. Adaptive Overview & Drag-Resizable Inspector (`refit-gui`)
4-card live system health strip, semantic version bump pills, partial-upgrade locks for system packages, per-package **Hold/Pin**, and a freely drag-resizable detail pane with zero horizontal scrolling.

![Refit Overview and Resizable Detail Inspector](docs/assets/01-overview-split.png)

### 2. Icon, Xcursor (`14px` Pixel Synthesis), GTK/Shell Theme & Font Engine
Tracks both **active desktop selections** and **all installed local packs** (`~/.local/share/icons`, `~/.icons`, `~/.local/share/themes`, `~/.local/share/fonts`) using `git ls-remote`, Git Blob SHA-1 (`git hash-object`), and GitHub Releases — with 1-click updates, `.tar.zst` rollback backups, and automatic custom Xcursor pixel-size synthesis.

![Refit Icon, Xcursor and Theme Observatory](docs/assets/02-themes-xcursor.png)

### 3. Low-Level Hardware, DRM/EDID, NVMe, 2.4GHz Wireless & Bluetooth Telemetry
Pure-Rust EDID 1.3/1.4 monitor decoding, GPU PCIe GT/s & lane width, VRAM & Resizable BAR/SAM aperture, NVMe controller firmware revisions, USB link speeds & autosuspend states, Bluetooth audio profiles & battery levels, and missing kernel/Vulkan/VA-API driver diagnostics.

![Refit Hardware and Driver Telemetry](docs/assets/03-hardware-telemetry.png)

### 4. 28-Rule Cross-Layer System Harmony Engine
Audits 2,400+ hardware/session/distro permutations across display refresh rates (EDID ↔ GDM ↔ Session ↔ GTK4 ↔ Kernel KMS), Xcursor nominal pixel sizes, icon `Inherits=` fallback chains, Flatpak `~/.icons` sandbox visibility, USB 2.4GHz dongle autosuspend, `vm.max_map_count`, `inotify`, `zram`, Secure Boot, and `/boot` integrity — with backed-up 1-click fixes.

![Refit System Harmony Matrix](docs/assets/04-system-harmony.png)

### 5. 42 Auto-Detected Package Managers & Individual Controls
Every supported OS, container, runtime, firmware, and language package manager is probed in `< 3 ms` (zero child processes), exposing exact binary, config, and cache paths with individual ON/OFF switches.

![Refit 42-Provider Catalog](docs/assets/05-providers-catalog.png)

### 6. Live 4 KiB Raw Byte Stream & Automated Self-Healing Drawer
Concurrent `stdout`/`stderr` raw 4 KiB chunk streaming (`Stdio::null()` prevents invisible TTY prompt hangs) paired with a 12-class failure root-cause analyzer and automatic recovery.

![Refit Live Raw Log and Self-Healing Drawer](docs/assets/06-live-raw-log.png)

### 7. Adaptive 4-Breakpoint Terminal UI (`refit-tui`)
Full keyboard & mouse navigation, single-item (`U`) or batch (`u`) execution, package pinning (`p`), provider toggles (`Space`), live log view (`l`), and checkpoint rollback (`R`) — including full `NO_COLOR=1` accessibility support.

![Refit Adaptive Terminal UI](docs/assets/07-tui-terminal.svg)

---

## Architecture Overview

```mermaid
flowchart TB
    subgraph Shell["GNOME Shell 46–51 (refit@mo4tal.dev)"]
        Ext["Top Bar / Quick Settings Indicator\nSmart Boot Gate + Consolidated Notifications"]
        Prefs["4-Page Libadwaita Preferences\nLive D-Bus & Path Diagnostics"]
    end

    subgraph Companion["Native Rust Workspace (Zero Standing Root Daemon)"]
        Daemon["refitd\nOn-Demand Session D-Bus (dev.mo4tal.Refit)"]
        GUI["refit-gui\nGTK4 + Libadwaita Observatory"]
        TUI["refit-tui\nRatatui + Crossterm TUI"]
        Core["refit-core\n42 Providers · Xcursor Synth · EDID/PCIe Telemetry\n28 Harmony Rules · Checkpoints · 12-Class Self-Healing"]
        Helper["refit-helper (Optional)\nSO_PEERCRED 0600 Socket Broker"]
    end

    Ext <-->|"Session D-Bus\n0 ms Compositor Blocking"| Daemon
    Prefs <-->|"Shared ~/.config/refit/settings.json"| Core
    Daemon --> Core
    GUI --> Core
    TUI --> Core
    Core -->|"Polkit (pkexec) Explicit Argv"| Helper
```

### Dual-Mode Flexibility
1. **Standalone Extension Mode:** Works immediately as a pure EGO-compliant GNOME Shell extension with zero external binaries required.
2. **Full Engine Mode (Recommended):** Installing the Rust companion registers `dev.mo4tal.Refit` for on-demand Session D-Bus activation — offloading all scanning, SQLite snapshot caching, theme/cursor binary synthesis, checkpointing, and GUI/TUI execution out of GNOME Shell (`0 ms` frame jitter).

---

## Key Engineering Highlights

### Lossless Custom Xcursor Size Synthesis (`theme_updater.rs`)
Many Linux users customize cursor packs with non-standard nominal sizes (e.g. `14×14 px` in `*-14` themes), whereas upstream GitHub Release tarballs typically ship `[22, 24, 28, 32, 40, 48, 56, 64, 72, 80, 88, 96]`.
- Refit parses raw `"Xcur"` binaries (`0xfffd0002` ARGB32 chunks, multi-frame animation delays, and `xhot`/`yhot` coordinates) in **pure Rust**.
- During an archive update, Refit verifies Zip-Slip and symlink containment, synthesizes missing custom sizes from the crispest donor frame using **premultiplied-alpha area-box resampling**, backs up the previous theme as `.tar.zst`, swaps directories atomically, and records `.refit-manifest.json`.

### Zero-Rate-Limit Icon & Theme Update Detection (`themes.rs`)
- Uses `git ls-remote` (`HEAD` & `--tags --refs`) and pure-Rust **Git Blob SHA-1** (`git hash-object` standard) instead of `mtime` date guessing or unauthenticated 60-req/hr GitHub REST calls.
- Protects dynamically generated local accent/wallpaper GTK themes (`rewaita*`, `matugen*`, `gradience*`, `*-gtk-*-dark/light`) from accidental remote overwrite.

### Zero-Stutter Background Scanning & Zero-Hang Execution
- Worker threads apply Linux `SCHED_IDLE` CPU scheduling and `IOPRIO_CLASS_IDLE` disk I/O priority so background scans never drop a single 165Hz/240Hz desktop frame.
- Child update processes run with `Stdio::null()`, explicit non-interactive flags (`--noconfirm`, `--noninteractive`, `Dpkg::Options::=--force-confdef`), and graphical Polkit (`pkexec` auto-resolved across `/run/wrappers/bin/pkexec` on NixOS and `/usr/bin/pkexec` on FHS distros) — eliminating blind stdin hangs permanently.

---

## 42 Supported Ecosystems

| Category | Supported Providers & Engines |
| :--- | :--- |
| **OS & Immutable System (15)** | `pacman` (`checkupdates`), `apt`, `dnf5`, `dnf`, `rpm-ostree` (Silverblue/Bazzite), `bootc`, `zypper` (Tumbleweed `dup` / Leap `up`), `xbps` (Void), `apk` (Alpine/Chimera), `emerge` (Gentoo), `eopkg` (Solus), `nixos` (`nixos-rebuild`), plus AUR helpers `paru`, `yay`, `pikaur` |
| **Universal Apps & Sandboxes (8)** | `flatpak`, `flatpak-unused` (unused runtime hygiene), `snap` (direct `/run/snapd.socket` HTTP), `brew` (Homebrew/Linuxbrew), `nix` (`nix profile` / `nix-env`), `guix`, `appimage`, `widevine` |
| **Toolchain & Runtime Managers (4)** | `mise`, `asdf`, `rustup`, `volta` |
| **Developer CLI Ecosystems (12)** | `bun`, `npm` (filters OS-owned `/usr/lib/node_modules`), `pnpm`, `yarn`, `deno`, `cargo` (`.crates2.json`), `uv`, `pipx`, `conda` / `mamba` / `micromamba`, `gem`, `composer`, `dotnet` |
| **Firmware & Desktop Appearance (3)** | `fwupd` / LVFS, `hatter` (atomic multi-variant icon engine), `desktop-themes` (universal Icon, Xcursor, GTK/Shell & Font engine) |

---

## Installation

### Prerequisites

<details>
<summary><b>Arch Linux / CachyOS / Manjaro / EndeavourOS</b></summary>

```bash
sudo pacman -S --needed base-devel rust gtk4 libadwaita sqlite gettext zip zstd pacman-contrib git curl
```
</details>

<details>
<summary><b>Fedora / Nobara / Ultramarine</b></summary>

```bash
sudo dnf install -y cargo rust gtk4-devel libadwaita-devel sqlite-devel gettext glib2-devel zip zstd git curl
```
</details>

<details>
<summary><b>Debian / Ubuntu / Linux Mint / Pop!_OS</b></summary>

```bash
sudo apt update
sudo apt install -y build-essential cargo rustc pkg-config libgtk-4-dev libadwaita-1-dev \
  libsqlite3-dev gettext libglib2.0-bin zip zstd git curl
```
</details>

<details>
<summary><b>openSUSE Tumbleweed / Leap</b></summary>

```bash
sudo zypper install -y cargo rust gcc pkg-config gtk4-devel libadwaita-devel sqlite3-devel gettext-tools glib2-tools zip zstd git curl
```
</details>

<details>
<summary><b>Void Linux / NixOS</b></summary>

- **Void Linux:** `sudo xbps-install -S base-devel rust cargo pkg-config gtk4-devel libadwaita-devel sqlite-devel gettext glib-devel zip zstd git curl`
- **NixOS:** Run inside a `nix-shell -p rustc cargo pkg-config gtk4 libadwaita sqlite gettext glib zip zstd` environment; Refit automatically resolves `/run/wrappers/bin/pkexec` and `/run/current-system/sw/bin/*`.
</details>

### Build & Install (User Companion + GNOME Shell Extension)

```bash
git clone https://github.com/mo4tal/refit.git
cd refit

# Build release binaries, compile GSettings schemas & locales, pass EGO gate, and install to ~/.local
make install
```

> **Note (Wayland):** Log out and log back in once so GNOME Shell discovers `refit@mo4tal.dev`, then enable it with:
> ```bash
> gnome-extensions enable refit@mo4tal.dev
> ```
> You can also launch `refit-gui` (from your app grid as **Refit**) or `refit-tui` immediately on ANY desktop environment (GNOME, KDE Plasma, Hyprland, Sway, Cosmic, Niri) without even needing GNOME Shell!

### Optional: Arch `PKGBUILD`
```bash
cd packaging/arch
makepkg -si
```

### Uninstall
```bash
make uninstall
```

---

## CLI & Verification Suite

```bash
# Launch adaptive GTK4 + Libadwaita desktop app
refit-gui

# Launch adaptive 4-breakpoint terminal UI
refit-tui

# Run full read-only test & EGO compliance suite (44 GJS tests + 24 Rust tests + self-tests)
make verify-all
```

### Keyboard Shortcuts

| Interface | Shortcut | Action |
| :--- | :--- | :--- |
| **`refit-gui`** | `Ctrl+R` / `Ctrl+F` / `Ctrl+L` / `Ctrl+Q` | Rescan All / Search / Toggle Live Raw Log Drawer / Quit |
| **`refit-tui`** | `j` / `k` or `↑` / `↓` (or Mouse) | Navigate items |
| **`refit-tui`** | `Space` | Toggle package selection OR enable/disable provider in tab `7` |
| **`refit-tui`** | `u` / `U` | Update all selected (`u`) OR update only highlighted item (`U`) |
| **`refit-tui`** | `p` | Pin / Hold (skip) highlighted package |
| **`refit-tui`** | `1`..`8` / `l` / `R` / `/` | Switch tabs / Live Raw Log / Rollback Checkpoint / Search |

---

## Standard XDG Paths & Privacy

Refit never scatters files in `$HOME` root and never transmits telemetry:
- **User Config:** `~/.config/refit/settings.json` & `assets.json`
- **SQLite Snapshot & Run Index:** `~/.cache/refit/refit.db`
- **Rollback Checkpoints (`0700`):** `~/.local/state/refit/checkpoints/` (includes `.tar.zst` theme/cursor archives)
- **Lossless Raw Logs (`0700`):** `~/.local/state/refit/runs/<run-id>/raw.log`

---

## License

Released under the [GNU General Public License v3.0 or later (`GPL-3.0-or-later`)](LICENSE).
