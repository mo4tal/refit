<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/refit-banner.svg">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/refit-banner.svg">
  <img alt="Refit — Universal Linux Update Workstation" src="docs/assets/refit-banner.svg" width="100%">
</picture>

<br/>

[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-6366f1?style=for-the-badge)](LICENSE)
[![GNOME Shell](https://img.shields.io/badge/GNOME_Shell-46%E2%80%9351-4A86CF?style=for-the-badge&logo=gnome&logoColor=white)](extension/metadata.json)
[![GTK4 + Libadwaita](https://img.shields.io/badge/UI-GTK4_%2B_Adwaita_%2B_TUI-8b5cf6?style=for-the-badge)](#visual-tour)
[![Rust](https://img.shields.io/badge/Engine-Rust_2024-f97316?style=for-the-badge&logo=rust&logoColor=white)](Cargo.toml)
[![Ecosystems](https://img.shields.io/badge/Package_Managers-30_Supported-10b981?style=for-the-badge)](#30-supported-ecosystems)

<br/>

**English** · **[Türkçe Kılavuz (README.tr.md)](docs/README.tr.md)** · **[Architecture & Security](docs/ARCHITECTURE.md)** · **[Security Policy](SECURITY.md)**

</div>

---

## What is Refit?

Updating Linux shouldn't mean juggling 5 different terminals, guessing whether your custom `14px` cursor pack will break, or wondering why your 165Hz monitor drops to 60Hz on login.

**Refit** brings **30 Arch/CachyOS, universal &amp; developer package managers, hardware firmware (`fwupd`), desktop icon/cursor/GTK/font packs, deep app discovery, anti-bloat ephemeral dependency hygiene &amp; rollback-safe cleanup, low-level hardware diagnostics, and 29 cross-layer System Harmony checks** into one clear, fast, rollback-safe workstation — with **zero background clutter** and **zero telemetry**.

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>🧩 GNOME Shell Extension</h3>
      <b>Always calm, never noisy.</b> Lives in your Top Bar or Quick Settings (GNOME 46–51), waits until startup settles, shows only real updates with our custom Refit status icon, and lets you update in the background or launch the full app in one click.
    </td>
    <td width="50%" valign="top">
      <h3>🖥️ Desktop App (<code>refit-gui</code>)</h3>
      <b>Adaptive GTK4 + Libadwaita workstation.</b> Works on <i>any</i> Linux desktop (GNOME, KDE, Hyprland, Sway, Cosmic). Features a live sidebar System Health card, plain-language badges, drag-resizable inspector, and live raw output drawer.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>⌨️ Terminal UI (<code>refit-tui</code>)</h3>
      <b>Fast Ratatui interface over SSH or local terminal.</b> Full mouse &amp; Vim-style keyboard navigation, sidebar system status box, single or batch updates, package pinning, rollback, and <code>NO_COLOR=1</code> accessibility support.
    </td>
    <td width="50%" valign="top">
      <h3>⚡ On-Demand Engine (<code>refitd</code>)</h3>
      <b>Zero standing root daemon.</b> Starts on demand over Session D-Bus (<code>dev.mo4tal.Refit</code>), scans at Linux <code>SCHED_IDLE</code> + <code>IOPRIO_CLASS_IDLE</code> so 165Hz/240Hz desktops never drop a frame, and creates automatic rollback checkpoints.
    </td>
  </tr>
</table>

---

## Visual Tour

### 1. Overview, Live System Health Card & Resizable Inspector (`refit-gui`)
Everything you need at a glance: a **Sidebar System Health Card** (root `/` usage bar, `/boot` space, snapshot readiness, active sources), clear non-alarming badges, plain-language update types, partial-upgrade safety locks for OS packages, and a freely drag-resizable detail inspector.

<p align="center">
  <img src="docs/assets/01-overview-split.png" alt="Refit Overview, System Health Card and Resizable Inspector" width="100%">
</p>

---

### 2. Icon, Custom-Size Xcursor (`14px` Synthesis), GTK/Shell Theme & Font Engine
Monitors both your **active selections** and **all locally installed packs** (`~/.local/share/icons`, `~/.icons`, `~/.local/share/themes`, `~/.local/share/fonts`) using `git ls-remote`, Git Blob SHA-1 (`git hash-object`), and GitHub Releases — with **1-click updates**, automatic `.tar.zst` rollback backups, and **lossless custom pixel-size Xcursor synthesis**.

<p align="center">
  <img src="docs/assets/02-themes-xcursor.png" alt="Refit Icon, Xcursor and Theme Observatory" width="100%">
</p>

---

### 3. Low-Level Hardware, DRM/EDID, NVMe, 2.4GHz Wireless & Bluetooth Telemetry
Pure-Rust EDID 1.3/1.4 monitor decoding, GPU PCIe GT/s &amp; lane width, VRAM &amp; Resizable BAR/SAM aperture, NVMe firmware revisions, wired USB &amp; 2.4GHz wireless receiver speeds/autosuspend, Bluetooth audio profiles &amp; battery levels, and missing kernel/Vulkan/VA-API driver diagnostics.

<p align="center">
  <img src="docs/assets/03-hardware-telemetry.png" alt="Refit Hardware and Driver Telemetry" width="100%">
</p>

---

### 4. 29-Rule Cross-Layer System Harmony Engine
Audits 2,500+ hardware/session/distro permutations across display refresh rates (`EDID ↔ GDM ↔ Session ↔ GTK4 ↔ Kernel KMS`), Xcursor nominal pixel sizes, icon `Inherits=` fallback chains, Flatpak `~/.icons` sandbox visibility, USB 2.4GHz dongle autosuspend, `vm.max_map_count`, `inotify`, `zram`, Secure Boot, root-only `0700` `/boot` ESP Limine/BLS integrity, and **isolated Haskell dynamic-library bloat chains** — with **backed-up 1-click fixes**.

<p align="center">
  <img src="docs/assets/04-system-harmony.png" alt="Refit System Harmony Matrix" width="100%">
</p>

---

### 5. Installed Sources First — Clean 30-Ecosystem Manager
Only package managers actually installed on your machine appear at the top with individual ON/OFF switches, alongside anti-bloat dependency hygiene policies (`--removemake` and automatic post-update orphan pruning). The remaining supported ecosystems stay neatly collapsed below so you never wonder why an uninstalled manager looks "active".

<p align="center">
  <img src="docs/assets/05-providers-catalog.png" alt="Refit Installed Package Managers Catalog" width="100%">
</p>

---

### 6. Live 4 KiB Raw Byte Stream & Automated Self-Healing Drawer
Concurrent `stdout`/`stderr` raw streaming (`Stdio::null()` prevents blind TTY prompt hangs forever) paired with a 12-class root-cause diagnostic engine and automatic recovery.

<p align="center">
  <img src="docs/assets/06-live-raw-log.png" alt="Refit Live Raw Log and Self-Healing Drawer" width="100%">
</p>

---

### 7. Adaptive 4-Breakpoint Terminal UI (`refit-tui`)
Includes the same structured **System Status** panel, clear `[x]` / `[=]` / `[P]` markers, mouse &amp; keyboard controls, single (`U`) or batch (`u`) updates, rollback (`R`), and full `NO_COLOR=1` accessibility.

<p align="center">
  <img src="docs/assets/07-tui-terminal.svg" alt="Refit Adaptive Terminal UI" width="100%">
</p>

---

## Plain-Language Design Decisions

| Question | How Refit Handles It |
| :--- | :--- |
| **Why do some OS packages have a lock icon instead of a checkbox?** | On rolling distributions (Arch, CachyOS, Manjaro, Tumbleweed), partially upgrading a single system library or kernel can leave the system unbootable. Refit locks OS repository packages into a safe atomic batch. |
| **Will updating my custom `14px` cursor theme wipe out the `14px` size?** | No. Refit parses raw `"Xcur"` binaries in pure Rust, synthesizes missing custom sizes with premultiplied-alpha area-box resampling while preserving animation delays &amp; hotspots, and backs up the previous theme as `.tar.zst`. |
| **Do the other 20+ uninstalled package managers slow down scans?** | Never. Every provider is probed in `< 3 ms` via filesystem checks with zero child processes; only installed and enabled sources are scanned. |
| **Why don't AUR builds leave temporary compilers (`ghc`, `meson`, `vala`, `cmake`) behind?** | Refit passes `--removemake` to `paru`/`yay` by default (`remove_aur_makedepends`) and diffs pre/post `pacman -Qdttq` true orphans (`auto_prune_new_orphans`), automatically purging newly orphaned `--asdeps` build tools right after an update while never touching pre-existing tools like `dkms`. |
| **Why do dozens of `haskell-*` packages keep updating every day?** | On Arch/CachyOS, dynamically linked CLI tools like `pandoc-cli` pull in `ghc-libs` and 200+ `haskell-*` libraries (~500 MiB) that rebuild almost daily. Refit's pure-Rust `/var/lib/pacman/local` dependency-graph analyzer detects isolated Haskell chains (while respecting explicit `ghc`/`stack` developers and virtual `%PROVIDES%` optdepends) and offers 1-click atomic removal in both System Harmony and Cleanup. |
| **What if an update goes wrong?** | Before applying updates, Refit records a rollback checkpoint (Snapper/Timeshift snapshot reference, `.tar.zst` theme archives, and package versions) so you can revert cleanly from History. |

---

## Architecture Overview

```mermaid
flowchart TB
    subgraph Shell["GNOME Shell 46–51 (refit@mo4tal.dev)"]
        Ext["Top Bar / Quick Settings Indicator\nCustom Refit Icon · Smart Boot Gate · Calm Notifications"]
        Prefs["4-Page Libadwaita Preferences\nLive D-Bus & Path Diagnostics"]
    end

    subgraph Companion["Native Rust Workspace (Zero Standing Root Daemon)"]
        Daemon["refitd\nOn-Demand Session D-Bus (dev.mo4tal.Refit)"]
        GUI["refit-gui\nGTK4 + Libadwaita Observatory"]
        TUI["refit-tui\nRatatui + Crossterm TUI"]
        Core["refit-core\n30 Providers · Anti-Bloat & Haskell Analyzer · Cleanup · Xcursor Synth\nEDID/PCIe Telemetry · 29 Harmony Rules · Checkpoints"]
        OS["System & User Package Managers\nTwo-Lane Executor (Polkit pkexec + AUR --removemake)"]
    end

    Ext <-->|"Session D-Bus\n0 ms Compositor Blocking"| Daemon
    Prefs <-->|"Shared ~/.config/refit/settings.json"| Core
    Daemon --> Core
    GUI --> Core
    TUI --> Core
    Core -->|"Explicit Argv · Zero Shell"| OS
```

### Dual-Mode Flexibility
1. **Standalone Extension Mode:** Works immediately as a 100% EGO-compliant GNOME Shell extension with zero external binaries required.
2. **Full Engine Mode (Recommended):** Installing the Rust companion registers `dev.mo4tal.Refit` for on-demand Session D-Bus activation — offloading scanning, SQLite snapshot caching, theme/cursor binary synthesis, checkpoints, and GUI/TUI execution out of GNOME Shell (`0 ms` frame jitter).

---

## 30 Supported Ecosystems

| Category | Supported Providers &amp; Engines |
| :--- | :--- |
| **Arch / CachyOS &amp; AUR (4)** | `pacman` (`checkupdates` isolated sync DB), plus AUR helpers `paru`, `yay`, `pikaur` (with `--removemake` &amp; post-update ephemeral orphan pruning) |
| **Universal Apps &amp; Sandboxes (8)** | `flatpak`, `flatpak-unused` (unused runtime hygiene), `snap` (direct `/run/snapd.socket` HTTP), `brew` (Homebrew/Linuxbrew), `appimage`, `widevine`, `antigravity`, `gnome-extensions` (GNOME Shell Extensions) |
| **Toolchain &amp; Runtime Managers (4)** | `mise`, `asdf`, `rustup`, `volta` |
| **Developer CLI Ecosystems (11)** | `bun`, `npm` (filters OS-owned `/usr/lib/node_modules`), `pnpm`, `deno`, `cargo` (`.crates2.json`), `uv`, `pipx`, `conda` / `mamba` / `micromamba`, `gem`, `composer`, `dotnet` |
| **Firmware &amp; Desktop Appearance (3)** | `fwupd` / LVFS, `hatter` (atomic multi-variant icon engine), `desktop-themes` (universal Icon, Xcursor, GTK/Shell &amp; Font engine) |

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

### Build &amp; Install (User Companion + Desktop Icons + GNOME Extension)

```bash
git clone https://github.com/mo4tal/refit.git
cd refit

# Builds release binaries, installs custom Refit app/symbolic icons, compiles schemas/locales, passes EGO gate, and installs to ~/.local
make install
```

> **Tip (Wayland):** Log out and log back in once so GNOME Shell loads `refit@mo4tal.dev`, then run:
> ```bash
> gnome-extensions enable refit@mo4tal.dev
> ```
> You can launch `refit-gui` (from your app launcher as **Refit**) or `refit-tui` right away on **any** desktop environment (GNOME, KDE Plasma, Hyprland, Sway, Cosmic, Niri).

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

## CLI, Verification &amp; Shortcuts

```bash
refit-gui          # Launch GTK4 + Libadwaita desktop app
refit-tui          # Launch adaptive terminal UI
make verify-all    # Run full test suite (92 GJS tests + 57 Rust tests + EGO gate + smoke tests)
```

| Interface | Shortcut | Action |
| :--- | :--- | :--- |
| **`refit-gui`** | `Ctrl+R` / `Ctrl+F` / `Ctrl+L` / `Ctrl+Q` | Rescan All / Search / Toggle Live Output Drawer / Quit |
| **`refit-tui`** | `j` / `k` or `↑` / `↓` (or Mouse) | Navigate items |
| **`refit-tui`** | `Space` | Toggle package selection OR toggle installed provider in tab `7` |
| **`refit-tui`** | `u` / `U` | Update all selected (`u`) OR update only highlighted item (`U`) |
| **`refit-tui`** | `p` | Hold/Skip highlighted package |
| **`refit-tui`** | `1`..`9` / `c` / `l` / `R` / `/` / `?` | Switch tabs (incl. Apps &amp; Cleanup) / Cleanup modal / Live Raw Log / Rollback / Search / Help |

---

## Standard XDG Paths &amp; Privacy

Refit keeps your `$HOME` root completely clean and transmits **zero telemetry**:
- **User Config:** `~/.config/refit/settings.json` &amp; `assets.json`
- **App &amp; Symbolic Icons:** `~/.local/share/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg`
- **SQLite Cache &amp; Run Index:** `~/.cache/refit/refit.db`
- **Rollback Checkpoints (`0700`):** `~/.local/state/refit/checkpoints/`
- **Lossless Raw Logs (`0700`):** `~/.local/state/refit/runs/<run-id>/raw.log`

---

## License

Released under the [GNU General Public License v3.0 or later (`GPL-3.0-or-later`)](LICENSE).
