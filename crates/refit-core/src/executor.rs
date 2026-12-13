// SPDX-License-Identifier: GPL-3.0-or-later
// Universal Update, Self-Healing & Rollback Execution Engine
// Shared by `refitd` (Silent), `refit-gui` (GUI), and `refit-tui` (Terminal).
// Guarantees:
// 1. ZERO blind stdin prompts (`Stdio::null()` + non-interactive flags + graphical Polkit).
// 2. Concurrent 4 KiB raw-byte streaming (`stdout` + `stderr` without newline buffering).
// 3. Automatic pre-update `UpdateCheckpoint` creation (`0600` JSON) & one-click `execute_rollback_streaming`.
// 4. Automated 12-class failure root-cause analysis (`diagnostics.rs`) + bounded safe self-healing retry.
// 5. Post-update `/boot` kernel/initramfs non-zero verification & `.pacnew`/`.rpmnew`/`.dpkg-dist` tracking.

use crate::checkpoint::{build_rollback_plan, create_checkpoint, default_checkpoints_dir, list_checkpoints};
use crate::diagnostics::{
    analyze_step_failure, is_package_manager_process_alive, verify_post_update_boot_health, DiagnosticFinding, FailureKind,
};
use crate::model::{RunManifest, UpdateItem};
use crate::preflight::{
    check_reboot_required, detect_active_locks, enriched_user_path, find_in_path, resolve_pkexec_path,
    resolve_sys_bin, run_cmd_timeout, scan_pending_config_files,
};
pub use crate::preflight::find_user_tool;
use crate::rawlog::{prune_old_runs, write_manifest, RawLogRun};
use crate::settings::RefitSettings;
use crate::storage::RefitStore;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub type CancelFlag = Arc<AtomicBool>;

#[derive(Debug, Clone)]
pub struct UpdateProgressEvent {
    pub phase: String,
    pub provider: String,
    pub step_index: usize,
    pub total_steps: usize,
    pub fraction: f64,
}

#[derive(Debug, Clone)]
pub struct PlannedStep {
    pub provider: String,
    pub label: String,
    pub argv: Vec<String>,
    pub needs_root: bool,
    pub item_count: usize,
}

pub fn default_runs_dir() -> PathBuf {
    crate::paths::default_runs_dir()
}

/// Finds a companion binary (`refit-gui`, `refit-tui`, `refitd`) checking sibling dir, `~/.local/bin`, and PATH.
pub fn find_companion_bin(name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent() {
            let sib = dir.join(name);
            if sib.is_file() {
                return Some(sib);
            }
        }
    if let Some(home) = std::env::var_os("HOME") {
        let local = PathBuf::from(home).join(".local/bin").join(name);
        if local.is_file() {
            return Some(local);
        }
    }
    find_in_path(name)
}

/// Builds the ordered, allowlisted execution plan for all selected update items across OS & developer ecosystems.
/// Always uses non-blocking confirmation flags + graphical Polkit so child processes can NEVER hang on invisible TTY prompts.
pub fn build_execution_plan(items: &[UpdateItem], non_interactive: bool) -> Vec<PlannedStep> {
    build_execution_plan_with_settings(items, non_interactive, &RefitSettings::default())
}

/// Settings-aware execution plan builder honoring user anti-bloat policies (such as AUR `--removemake`).
pub fn build_execution_plan_with_settings(
    items: &[UpdateItem],
    _non_interactive: bool,
    settings: &RefitSettings,
) -> Vec<PlannedStep> {
    let active: Vec<&UpdateItem> = items.iter().filter(|i| !i.held).collect();
    let has_provider = |p: &str| active.iter().any(|i| i.provider == p);
    let count_provider = |p: &str| active.iter().filter(|i| i.provider == p).count();
    let selected_names = |p: &str| -> Vec<String> {
        active
            .iter()
            .filter(|i| i.provider == p)
            .map(|i| i.raw_name.clone())
            .collect()
    };
    let held_names = |p: &str| -> Vec<String> {
        items
            .iter()
            .filter(|i| i.held && i.provider == p)
            .map(|i| i.raw_name.clone())
            .collect()
    };

    let priv_cmd = resolve_pkexec_path();
    let mut steps = Vec::new();

    // 1. OS System Packages (strictly via Polkit, non-blocking confirmation)
    if has_provider("pacman") {
        let mut argv = vec![
            priv_cmd.clone(),
            resolve_sys_bin("pacman", "/usr/bin/pacman"),
            "-Syu".into(),
            "--noconfirm".into(),
            "--needed".into(),
        ];
        let held_pac = held_names("pacman");
        if !held_pac.is_empty() {
            argv.push("--ignore".into());
            argv.push(held_pac.join(","));
        }
        steps.push(PlannedStep {
            provider: "pacman".into(),
            label: "Sistem paketleri (pacman -Syu)".into(),
            argv,
            needs_root: true,
            item_count: count_provider("pacman"),
        });
    }

    // 2. AUR Helpers (runs unprivileged for makepkg, uses graphical Polkit `--sudo <pkexec>` for install)
    if has_provider("paru") {
        if let Some(bin) = find_user_tool("paru") {
            let mut argv = vec![
                bin.display().to_string(),
                "-Sua".into(),
            ];
            if settings.remove_aur_makedepends {
                argv.push("--removemake".into());
            }
            argv.extend([
                "--noconfirm".into(),
                "--skipreview".into(),
                "--nopgpfetch".into(),
                "--sudo".into(),
                priv_cmd.clone(),
            ]);
            let held_aur = held_names("paru");
            if !held_aur.is_empty() {
                argv.push("--ignore".into());
                argv.push(held_aur.join(","));
            }
            steps.push(PlannedStep {
                provider: "paru".into(),
                label: if settings.remove_aur_makedepends {
                    "AUR paketleri (paru -Sua --removemake)".into()
                } else {
                    "AUR paketleri (paru -Sua)".into()
                },
                argv,
                needs_root: false,
                item_count: count_provider("paru"),
            });
        }
    } else if has_provider("yay") {
        if let Some(bin) = find_user_tool("yay") {
            let mut argv = vec![
                bin.display().to_string(),
                "-Sua".into(),
            ];
            if settings.remove_aur_makedepends {
                argv.push("--removemake".into());
            }
            argv.extend([
                "--noconfirm".into(),
                "--answerdiff".into(),
                "None".into(),
                "--answerclean".into(),
                "None".into(),
                "--sudo".into(),
                priv_cmd.clone(),
            ]);
            let held_aur = held_names("yay");
            if !held_aur.is_empty() {
                argv.push("--ignore".into());
                argv.push(held_aur.join(","));
            }
            steps.push(PlannedStep {
                provider: "yay".into(),
                label: if settings.remove_aur_makedepends {
                    "AUR paketleri (yay -Sua --removemake)".into()
                } else {
                    "AUR paketleri (yay -Sua)".into()
                },
                argv,
                needs_root: false,
                item_count: count_provider("yay"),
            });
        }
    } else if has_provider("pikaur")
        && let Some(bin) = find_user_tool("pikaur") {
            steps.push(PlannedStep {
                provider: "pikaur".into(),
                label: "AUR paketleri (pikaur -Sua)".into(),
                argv: vec![
                    bin.display().to_string(),
                    "-Sua".into(),
                    "--noconfirm".into(),
                    "--noedit".into(),
                ],
                needs_root: false,
                item_count: count_provider("pikaur"),
            });
        }

    // 3. Flatpak (built-in Polkit for `--system`, passwordless for `--user`, respects exact selected refs)
    let flatpak_items: Vec<&&UpdateItem> = active.iter().filter(|i| i.provider == "flatpak").collect();
    if !flatpak_items.is_empty()
        && let Some(bin) = find_user_tool("flatpak") {
            let mut system_refs = Vec::new();
            let mut user_refs = Vec::new();
            let mut generic_fallback = false;
            for item in &flatpak_items {
                if let Some(rest) = item.id.strip_prefix("flatpak:system:") {
                    if !rest.is_empty() {
                        system_refs.push(rest.to_string());
                    }
                } else if let Some(rest) = item.id.strip_prefix("flatpak:user:") {
                    if !rest.is_empty() {
                        user_refs.push(rest.to_string());
                    }
                } else {
                    generic_fallback = true;
                }
            }
            if !system_refs.is_empty() {
                let mut argv = vec![
                    bin.display().to_string(),
                    "update".into(),
                    "--system".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                ];
                argv.extend(system_refs.clone());
                let sys_cnt = system_refs.len();
                steps.push(PlannedStep {
                    provider: "flatpak".into(),
                    label: format!("Flatpak sistem paketleri ({})", sys_cnt),
                    argv,
                    needs_root: false,
                    item_count: sys_cnt,
                });
            }
            if !user_refs.is_empty() {
                let mut argv = vec![
                    bin.display().to_string(),
                    "update".into(),
                    "--user".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                ];
                argv.extend(user_refs.clone());
                let usr_cnt = user_refs.len();
                steps.push(PlannedStep {
                    provider: "flatpak".into(),
                    label: format!("Flatpak kullanıcı paketleri ({})", usr_cnt),
                    argv,
                    needs_root: false,
                    item_count: usr_cnt,
                });
            }
            if generic_fallback || (system_refs.is_empty() && user_refs.is_empty()) {
                steps.push(PlannedStep {
                    provider: "flatpak".into(),
                    label: "Flatpak uygulamaları".into(),
                    argv: vec![
                        bin.display().to_string(),
                        "update".into(),
                        "-y".into(),
                        "--noninteractive".into(),
                    ],
                    needs_root: false,
                    item_count: flatpak_items.len(),
                });
            }
        }

    // 4. Snap
    if has_provider("snap") {
        let snap_bin = resolve_sys_bin("snap", "/usr/bin/snap");
        if Path::new(&snap_bin).is_file() {
            steps.push(PlannedStep {
                provider: "snap".into(),
                label: "Snap paketleri".into(),
                argv: vec![priv_cmd, snap_bin, "refresh".into()],
                needs_root: true,
                item_count: count_provider("snap"),
            });
        }
    }

    // 5. Hardware Firmware (fwupd — built-in Polkit)
    if has_provider("fwupd")
        && let Some(bin) = find_user_tool("fwupdmgr") {
            steps.push(PlannedStep {
                provider: "fwupd".into(),
                label: "Donanım Firmware (fwupd)".into(),
                argv: vec![bin.display().to_string(), "update".into(), "-y".into()],
                needs_root: false,
                item_count: count_provider("fwupd"),
            });
        }

    // 6. Developer & User Toolchains (bun, npm, pnpm, cargo, rustup, uv, pipx, brew, mise)
    let bun_pkgs = selected_names("bun");
    if !bun_pkgs.is_empty()
        && let Some(bin) = find_user_tool("bun") {
            let mut argv = vec![bin.display().to_string(), "add".into(), "-g".into()];
            for p in &bun_pkgs {
                argv.push(format!("{p}@latest"));
            }
            steps.push(PlannedStep {
                provider: "bun".into(),
                label: format!("Bun global paketleri ({})", bun_pkgs.join(", ")),
                argv,
                needs_root: false,
                item_count: bun_pkgs.len(),
            });
        }

    let npm_pkgs = selected_names("npm");
    if !npm_pkgs.is_empty()
        && let Some(bin) = find_user_tool("npm") {
            let mut argv = vec![bin.display().to_string(), "install".into(), "-g".into()];
            for p in &npm_pkgs {
                argv.push(format!("{p}@latest"));
            }
            steps.push(PlannedStep {
                provider: "npm".into(),
                label: format!("Global Node paketleri ({})", npm_pkgs.join(", ")),
                argv,
                needs_root: false,
                item_count: npm_pkgs.len(),
            });
        }

    let pnpm_pkgs = selected_names("pnpm");
    if !pnpm_pkgs.is_empty()
        && let Some(bin) = find_user_tool("pnpm") {
            let mut argv = vec![bin.display().to_string(), "add".into(), "-g".into()];
            for p in &pnpm_pkgs {
                argv.push(format!("{p}@latest"));
            }
            steps.push(PlannedStep {
                provider: "pnpm".into(),
                label: format!("pnpm global paketleri ({})", pnpm_pkgs.join(", ")),
                argv,
                needs_root: false,
                item_count: pnpm_pkgs.len(),
            });
        }

    let cargo_pkgs = selected_names("cargo");
    if !cargo_pkgs.is_empty()
        && let Some(bin) = find_user_tool("cargo") {
            let mut argv = vec![bin.display().to_string(), "install".into()];
            argv.extend(cargo_pkgs.clone());
            argv.push("--locked".into());
            steps.push(PlannedStep {
                provider: "cargo".into(),
                label: format!("Cargo ikilileri ({})", cargo_pkgs.join(", ")),
                argv,
                needs_root: false,
                item_count: cargo_pkgs.len(),
            });
        }

    if has_provider("rustup")
        && let Some(bin) = find_user_tool("rustup") {
            steps.push(PlannedStep {
                provider: "rustup".into(),
                label: "Rust toolchain (rustup update)".into(),
                argv: vec![bin.display().to_string(), "update".into()],
                needs_root: false,
                item_count: count_provider("rustup"),
            });
        }

    let uv_pkgs = selected_names("uv");
    if !uv_pkgs.is_empty()
        && let Some(bin) = find_user_tool("uv") {
            let mut argv = vec![bin.display().to_string(), "tool".into(), "upgrade".into()];
            let label = if !held_names("uv").is_empty() || uv_pkgs.len() == 1 {
                argv.extend(uv_pkgs.clone());
                format!("Python CLI araçları (uv tool upgrade {})", uv_pkgs.join(", "))
            } else {
                argv.push("--all".into());
                "Python CLI araçları (uv tool upgrade --all)".into()
            };
            steps.push(PlannedStep {
                provider: "uv".into(),
                label,
                argv,
                needs_root: false,
                item_count: uv_pkgs.len(),
            });
        }

    let pipx_pkgs = selected_names("pipx");
    if !pipx_pkgs.is_empty()
        && let Some(bin) = find_user_tool("pipx") {
            if !held_names("pipx").is_empty() || pipx_pkgs.len() == 1 {
                for p in &pipx_pkgs {
                    steps.push(PlannedStep {
                        provider: "pipx".into(),
                        label: format!("pipx uygulaması (pipx upgrade {p})"),
                        argv: vec![bin.display().to_string(), "upgrade".into(), p.clone()],
                        needs_root: false,
                        item_count: 1,
                    });
                }
            } else {
                steps.push(PlannedStep {
                    provider: "pipx".into(),
                    label: "pipx uygulamaları (pipx upgrade-all)".into(),
                    argv: vec![bin.display().to_string(), "upgrade-all".into()],
                    needs_root: false,
                    item_count: pipx_pkgs.len(),
                });
            }
        }

    let brew_pkgs = selected_names("brew");
    if !brew_pkgs.is_empty()
        && let Some(bin) = find_user_tool("brew") {
            let mut argv = vec![bin.display().to_string(), "upgrade".into()];
            argv.extend(brew_pkgs.clone());
            steps.push(PlannedStep {
                provider: "brew".into(),
                label: format!("Homebrew paketleri ({})", brew_pkgs.join(", ")),
                argv,
                needs_root: false,
                item_count: brew_pkgs.len(),
            });
        }

    if has_provider("mise")
        && let Some(bin) = find_user_tool("mise") {
            steps.push(PlannedStep {
                provider: "mise".into(),
                label: "mise araçları (mise upgrade)".into(),
                argv: vec![bin.display().to_string(), "upgrade".into(), "--yes".into()],
                needs_root: false,
                item_count: count_provider("mise"),
            });
        }

    if has_provider("deno")
        && let Some(bin) = find_user_tool("deno") {
            steps.push(PlannedStep {
                provider: "deno".into(),
                label: "Deno çalışma zamanı (deno upgrade)".into(),
                argv: vec![bin.display().to_string(), "upgrade".into()],
                needs_root: false,
                item_count: count_provider("deno"),
            });
        }

    if has_provider("composer")
        && let Some(bin) = find_user_tool("composer") {
            steps.push(PlannedStep {
                provider: "composer".into(),
                label: "Composer global PHP araçları".into(),
                argv: vec![bin.display().to_string(), "global".into(), "update".into(), "--no-interaction".into()],
                needs_root: false,
                item_count: count_provider("composer"),
            });
        }

    let gem_pkgs = selected_names("gem");
    if !gem_pkgs.is_empty()
        && let Some(bin) = find_user_tool("gem") {
            let mut argv = vec![bin.display().to_string(), "update".into(), "--user-install".into(), "--no-document".into()];
            argv.extend(gem_pkgs.clone());
            steps.push(PlannedStep {
                provider: "gem".into(),
                label: format!("RubyGems kullanıcı araçları ({})", gem_pkgs.join(", ")),
                argv,
                needs_root: false,
                item_count: gem_pkgs.len(),
            });
        }

    // 6b. Google Antigravity CLI (`agy update`); desktop app updates run natively via `crate::antigravity`
    let agy_items = selected_names("antigravity");
    if agy_items.iter().any(|n| n == "antigravity-cli")
        && let Some(agy_bin) = find_user_tool("agy").or_else(|| find_in_path("agy")) {
            steps.push(PlannedStep {
                provider: "antigravity".into(),
                label: "Google Antigravity CLI (agy update)".into(),
                argv: vec![agy_bin.display().to_string(), "update".into()],
                needs_root: false,
                item_count: 1,
            });
        }

    // 6c. .NET global tools & Widevine CDM
    let dotnet_pkgs = selected_names("dotnet");
    if !dotnet_pkgs.is_empty()
        && let Some(bin) = find_user_tool("dotnet") {
            let mut argv = vec![bin.display().to_string(), "tool".into(), "update".into(), "-g".into()];
            let cnt = dotnet_pkgs.len();
            argv.extend(dotnet_pkgs);
            steps.push(PlannedStep {
                provider: "dotnet".into(),
                label: ".NET global araçları".into(),
                argv,
                needs_root: false,
                item_count: cnt,
            });
        }

    if has_provider("widevine")
        && let Some(bin) = find_user_tool("helium-widevine-update").or_else(|| find_user_tool("widevine-installer")) {
            steps.push(PlannedStep {
                provider: "widevine".into(),
                label: "Widevine CDM bileşeni".into(),
                argv: vec![bin.display().to_string()],
                needs_root: false,
                item_count: count_provider("widevine"),
            });
        }

    // 7. Active & Installed Desktop Icon, Cursor, GTK/Shell Theme & Font Repositories (`hatter-update` / `git`)
    for theme_item in active.iter().filter(|i| i.provider == "desktop-themes") {
        if let Some(op) = crate::themes::decode_op_id(&theme_item.raw_name) {
            match op {
                crate::themes::ThemeUpdateOp::HatterManaged { target_commit } => {
                    if let Some(hbin) = find_user_tool("hatter-update") {
                        steps.push(PlannedStep {
                            provider: "desktop-themes".into(),
                            label: format!("Hatter İkon Ailesi ({})", &target_commit[..target_commit.len().min(8)]),
                            argv: vec![hbin.display().to_string(), "--install".into(), target_commit],
                            needs_root: false,
                            item_count: 1,
                        });
                    }
                }
                crate::themes::ThemeUpdateOp::GitPull { repo_dir } => {
                    if let Some(git) = find_user_tool("git") {
                        steps.push(PlannedStep {
                            provider: "desktop-themes".into(),
                            label: format!("Masaüstü teması/ikon paketi ({})", theme_item.display_name),
                            argv: vec![
                                git.display().to_string(),
                                "-C".into(),
                                repo_dir,
                                "pull".into(),
                                "--ff-only".into(),
                            ],
                            needs_root: false,
                            item_count: 1,
                        });
                    }
                }
                crate::themes::ThemeUpdateOp::ArchiveInstall { .. } => {
                    // Executed natively by `theme_updater::apply_theme_archive_update` in `execute_updates_streaming`
                }
            }
        } else if let Some(dir_str) = theme_item.raw_name.strip_prefix("git:")
            && let Some(git) = find_user_tool("git") {
                steps.push(PlannedStep {
                    provider: "desktop-themes".into(),
                    label: format!("Masaüstü teması/ikon paketi ({})", theme_item.display_name),
                    argv: vec![
                        git.display().to_string(),
                        "-C".into(),
                        dir_str.to_string(),
                        "pull".into(),
                        "--ff-only".into(),
                    ],
                    needs_root: false,
                    item_count: 1,
                });
            }
    }

    steps
}

fn wrap_with_inhibit(argv: &[String]) -> (String, Vec<String>) {
    if let Some(inhibit) = find_in_path("systemd-inhibit") {
        let mut args = vec![
            "--what=shutdown:sleep:idle".to_string(),
            "--who=Refit".to_string(),
            "--why=Applying system updates".to_string(),
            "--mode=block".to_string(),
        ];
        args.extend_from_slice(argv);
        (inhibit.display().to_string(), args)
    } else {
        (argv[0].clone(), argv[1..].to_vec())
    }
}

/// Spawns `argv` with `Stdio::null()` stdin and streams `stdout` + `stderr` concurrently via 4 KiB byte chunks
/// (zero newline buffering, zero deadlock even when a child writes prompts or progress bars without `\n`).
pub fn run_argv_streaming<F>(
    provider: &str,
    argv: &[String],
    use_inhibit: bool,
    raw_log: &mut RawLogRun,
    on_chunk: &mut F,
) -> std::io::Result<(ExitStatus, String)>
where
    F: FnMut(&str, &str),
{
    run_argv_streaming_cancellable(provider, argv, use_inhibit, None, raw_log, on_chunk)
}

pub fn run_argv_streaming_cancellable<F>(
    provider: &str,
    argv: &[String],
    use_inhibit: bool,
    cancel: Option<&CancelFlag>,
    raw_log: &mut RawLogRun,
    on_chunk: &mut F,
) -> std::io::Result<(ExitStatus, String)>
where
    F: FnMut(&str, &str),
{
    run_argv_streaming_sink(provider, argv, use_inhibit, cancel, |stream_name, bytes| {
        let _ = raw_log.append_raw(provider, stream_name, "chunk", bytes);
        let text = String::from_utf8_lossy(bytes);
        on_chunk(provider, &text);
    })
}

fn run_argv_streaming_sink<L>(
    _provider: &str,
    argv: &[String],
    use_inhibit: bool,
    cancel: Option<&CancelFlag>,
    mut on_bytes: L,
) -> std::io::Result<(ExitStatus, String)>
where
    L: FnMut(&str, &[u8]),
{
    let (prog, args) = if use_inhibit {
        wrap_with_inhibit(argv)
    } else {
        (argv[0].clone(), argv[1..].to_vec())
    };

    let mut child = Command::new(&prog)
        .args(&args)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env("NEEDRESTART_MODE", "a")
        .env("PATH", enriched_user_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let (tx, rx) = mpsc::channel::<(&'static str, Vec<u8>)>();

    let out_handle = child.stdout.take().map(|mut out| {
        let tx_out = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx_out.send(("stdout", buf[..n].to_vec())).is_err() {
                    break;
                }
            }
        })
    });

    let err_handle = child.stderr.take().map(|mut err| {
        let tx_err = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx_err.send(("stderr", buf[..n].to_vec())).is_err() {
                    break;
                }
            }
        })
    });
    drop(tx);

    let mut combined_text = String::new();
    let mut terminated_for_cancel = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok((stream_name, bytes)) => {
                on_bytes(stream_name, &bytes);
                let text = String::from_utf8_lossy(&bytes);
                combined_text.push_str(&text);
                if combined_text.len() > 128 * 1024 {
                    let mut drop_n = combined_text.len() - 96 * 1024;
                    while drop_n < combined_text.len() && !combined_text.is_char_boundary(drop_n) {
                        drop_n += 1;
                    }
                    combined_text.drain(..drop_n);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !terminated_for_cancel && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    terminated_for_cancel = true;
                    let pid = child.id() as libc::pid_t;
                    if pid > 0 {
                        unsafe {
                            libc::kill(pid, libc::SIGTERM);
                        }
                    }
                    for _ in 0..20 {
                        if let Ok(Some(_)) = child.try_wait() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    let _ = child.kill();
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if let Some(h) = out_handle {
        let _ = h.join();
    }
    if let Some(h) = err_handle {
        let _ = h.join();
    }

    let status = child.wait()?;
    // If systemd-inhibit failed to acquire inhibitor (e.g. container/headless), retry directly without inhibit
    if !terminated_for_cancel
        && use_inhibit
        && !status.success()
        && combined_text.to_ascii_lowercase().contains("inhibit")
    {
        return run_argv_streaming_sink(_provider, argv, false, cancel, on_bytes);
    }
    Ok((status, combined_text))
}

fn is_primary_os_provider(p: &str) -> bool {
    p == "pacman"
}

fn is_aur_provider(p: &str) -> bool {
    matches!(p, "paru" | "yay" | "pikaur")
}

/// Queries true pacman orphans (`pacman -Qdttq`: installed `--asdeps`, zero required AND zero optional dependents).
pub fn query_pacman_true_orphans() -> HashSet<String> {
    let Some(pac) = find_in_path("pacman") else {
        return HashSet::new();
    };
    let Ok(out) = run_cmd_timeout(&pac, &["-Qdttq"], None, Duration::from_secs(4)) else {
        return HashSet::new();
    };
    if !out.status.success() {
        return HashSet::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

fn is_protected_auto_prune_pkg(pkg: &str) -> bool {
    if matches!(
        pkg,
        "dkms"
            | "efibootmgr"
            | "btrfs-progs"
            | "snapper"
            | "base"
            | "glibc"
            | "pacman"
            | "polkit"
            | "sudo"
            | "grub"
            | "limine"
            | "refind"
    ) {
        return true;
    }
    pkg.starts_with("linux")
        || pkg.starts_with("nvidia")
        || pkg.starts_with("mesa")
        || pkg.starts_with("systemd")
        || pkg.starts_with("grub-")
        || pkg.starts_with("limine-")
        || pkg.starts_with("refind-")
}

/// Computes newly orphaned `--asdeps` packages created during an update transaction (`post - pre`),
/// excluding pre-existing orphans and critical kernel/boot/driver packages.
pub fn diff_newly_orphaned_packages(
    pre: &HashSet<String>,
    post: &HashSet<String>,
) -> Vec<String> {
    let mut newly: Vec<String> = post
        .difference(pre)
        .filter(|pkg| {
            crate::cleanup::is_valid_pacman_pkg_name(pkg) && !is_protected_auto_prune_pkg(pkg)
        })
        .cloned()
        .collect();
    newly.sort();
    newly
}

fn is_valid_gnome_ext_uuid(uuid: &str) -> bool {
    !uuid.is_empty()
        && !uuid.contains('/')
        && !uuid.contains('\\')
        && !uuid.contains("..")
        && !uuid.contains('\0')
        && uuid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_'))
}

/// Executes all planned steps sequentially with:
/// - Pre-update `UpdateCheckpoint` creation,
/// - Stale vs. live package lock handling,
/// - Concurrent 4 KiB streaming,
/// - Automated failure root-cause analysis + bounded safe self-healing retry,
/// - Smart OS/AUR isolation & independent provider continuation,
/// - Post-update `/boot` kernel/initramfs verification.
fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn partition_execution_steps(
    steps: &[PlannedStep],
) -> (Vec<&PlannedStep>, Vec<&PlannedStep>, Vec<&PlannedStep>) {
    let mut root_steps = Vec::new();
    let mut aur_steps = Vec::new();
    let mut user_steps = Vec::new();
    for s in steps {
        if is_aur_provider(&s.provider) {
            aur_steps.push(s);
        } else if s.needs_root {
            root_steps.push(s);
        } else {
            user_steps.push(s);
        }
    }
    (root_steps, aur_steps, user_steps)
}

fn extract_bundled_step_slice(combined: &str, idx: usize) -> &str {
    let start_marker = format!("__REFIT_STEP_START:{idx}__");
    let end_prefix = format!("__REFIT_STEP_END:{idx}:");
    let start = combined
        .find(&start_marker)
        .map(|p| p + start_marker.len())
        .unwrap_or(0);
    let end = combined[start..]
        .find(&end_prefix)
        .map(|rel| start + rel)
        .unwrap_or(combined.len());
    &combined[start..end]
}

fn parse_bundled_step_rc(combined: &str, idx: usize) -> Option<i32> {
    let prefix = format!("__REFIT_STEP_END:{idx}:");
    let pos = combined.find(&prefix)?;
    let rest = &combined[pos + prefix.len()..];
    let end = rest.find("__")?;
    rest[..end].trim().parse::<i32>().ok()
}

pub fn execute_updates_streaming<F>(
    mode: &str,
    items: &[UpdateItem],
    non_interactive: bool,
    on_line: F,
) -> std::io::Result<RunManifest>
where
    F: FnMut(&str, &str) + Send,
{
    execute_updates_with_control(mode, items, non_interactive, None, on_line, |_| {})
}

pub fn execute_updates_with_control<F, P>(
    mode: &str,
    items: &[UpdateItem],
    non_interactive: bool,
    cancel: Option<CancelFlag>,
    mut on_line: F,
    mut on_progress: P,
) -> std::io::Result<RunManifest>
where
    F: FnMut(&str, &str) + Send,
    P: FnMut(UpdateProgressEvent) + Send,
{
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let run_id = format!("{now}-{}", std::process::id());
    let runs_root = default_runs_dir();
    let run_dir = runs_root.join(&run_id);
    let mut raw_log = RawLogRun::create(&runs_root, &run_id)?;
    let mut diagnostics: Vec<DiagnosticFinding> = Vec::new();
    let mut self_healed_count = 0usize;

    // 0. Check package manager locks: clean stale crash locks safely, never delete active locks!
    let locks = detect_active_locks();
    if !locks.is_empty() {
        if Path::new("/var/lib/pacman/db.lck").exists()
            && !is_package_manager_process_alive(&["pacman", "paru", "yay", "pamac"])
        {
            let heal_msg = "[öz-iyileştirme] Çalışan pacman süreci olmayan bayat `/var/lib/pacman/db.lck` temizleniyor…\n";
            raw_log.append_raw("refit", "warn", "stale_lock_heal", heal_msg.as_bytes())?;
            on_line("refit", heal_msg);
            let rm_argv = vec![
                resolve_pkexec_path(),
                resolve_sys_bin("rm", "/bin/rm"),
                "-f".to_string(),
                "/var/lib/pacman/db.lck".to_string(),
            ];
            if let Ok((st, _)) = run_argv_streaming("refit", &rm_argv, false, &mut raw_log, &mut on_line)
                && st.success() {
                    self_healed_count += 1;
                }
        }

        let remaining_locks = detect_active_locks();
        if !remaining_locks.is_empty() {
            let msg = format!(
                "[refit] Başka bir paket yöneticisi aktif çalışıyor: {}\n",
                remaining_locks.join(", ")
            );
            raw_log.append_raw("refit", "error", "lock_active", msg.as_bytes())?;
            on_line("refit", &msg);
            let mut manifest = raw_log.finish(mode, "blocked_lock", 0, check_reboot_required(), vec![])?;
            let priv_cmd = resolve_pkexec_path();
            manifest.diagnostics.push(analyze_step_failure("pacman", Some(1), "unable to lock database", &priv_cmd));
            let _ = write_manifest(&run_dir, &manifest);
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_run(&manifest);
            }
            return Ok(manifest);
        }
    }

    let settings = RefitSettings::load();
    let steps = build_execution_plan_with_settings(items, non_interactive, &settings);
    let archive_theme_ops: Vec<crate::themes::ThemeUpdateOp> = items
        .iter()
        .filter(|i| !i.held && i.provider == "desktop-themes")
        .filter_map(|i| crate::themes::decode_op_id(&i.raw_name))
        .filter(|op| matches!(op, crate::themes::ThemeUpdateOp::ArchiveInstall { .. }))
        .collect();
    let run_antigravity_app = items
        .iter()
        .any(|i| !i.held && i.provider == "antigravity" && i.raw_name == "antigravity-app");
    let gnome_ext_uuids: Vec<String> = items
        .iter()
        .filter(|i| !i.held && i.provider == "gnome-extensions")
        .map(|i| i.raw_name.clone())
        .collect();

    let active_item_count = items.iter().filter(|i| !i.held).count();
    if steps.is_empty() && archive_theme_ops.is_empty() && !run_antigravity_app && gnome_ext_uuids.is_empty() {
        if active_item_count > 0 {
            let missing_provs: Vec<String> = {
                let mut v: Vec<String> = items.iter().filter(|i| !i.held).map(|i| i.provider.clone()).collect();
                v.sort();
                v.dedup();
                v
            };
            let msg = format!(
                "[refit] Seçili güncellemeler için çalıştırılabilir araç bulunamadı: {}\n",
                missing_provs.join(", ")
            );
            raw_log.append_raw("refit", "error", "unexecutable", msg.as_bytes())?;
            on_line("refit", &msg);
            let mut manifest = raw_log.finish(mode, "failed", 0, check_reboot_required(), missing_provs.clone())?;
            manifest.failed_count = active_item_count;
            manifest.failed_providers = missing_provs.clone();
            manifest.diagnostics.push(DiagnosticFinding {
                kind: FailureKind::UnexecutableStep,
                title: "Çalıştırılabilir Güncelleme Aracı Bulunamadı".into(),
                explanation: format!(
                    "Seçili sağlayıcılar ({}) için gerekli komut veya yürütücü bulunamadı; hiçbir paket güncellenmedi.",
                    missing_provs.join(", ")
                ),
                auto_fix_argv: None,
                retry_backoff_ms: None,
            });
            let _ = write_manifest(&run_dir, &manifest);
            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                let _ = store.save_run(&manifest);
            }
            return Ok(manifest);
        }
        let msg = "[refit] Uygulanacak güncelleme adımı bulunamadı.\n";
        raw_log.append_raw("refit", "info", "empty", msg.as_bytes())?;
        on_line("refit", msg);
        return raw_log.finish(mode, "already_up_to_date", 0, check_reboot_required(), vec![]);
    }

    // 1. Capture pre-update checkpoint BEFORE mutating anything on the system
    let checkpoint_id = match create_checkpoint(&default_checkpoints_dir(), &run_id, mode, items) {
        Ok(cp) => {
            let snap_note = cp
                .system_snapshot
                .as_ref()
                .map(|s| format!(" ({})", s.description))
                .unwrap_or_default();
            let cp_msg = format!(
                "[refit] Geri dönüş noktası oluşturuldu: {}{} ({} paket kaydedildi)\n",
                cp.checkpoint_id,
                snap_note,
                cp.packages.len()
            );
            let _ = raw_log.append_raw("refit", "info", "checkpoint_created", cp_msg.as_bytes());
            on_line("refit", &cp_msg);
            Some(cp.checkpoint_id)
        }
        Err(e) => {
            let warn = format!("[refit] Uyarı: Geri dönüş noktası yazılamadı: {e}\n");
            let _ = raw_log.append_raw("refit", "warn", "checkpoint_warn", warn.as_bytes());
            on_line("refit", &warn);
            None
        }
    };

    let mut providers_ran = Vec::new();
    let mut failed_providers = Vec::new();
    let mut had_error = false;
    let mut os_system_failed = false;
    let mut cancelled = false;
    let mut succeeded_items = 0usize;
    let mut failed_items = 0usize;
    let mut skipped_items = 0usize;

    let total_units = steps.len() + archive_theme_ops.len() + usize::from(run_antigravity_app) + gnome_ext_uuids.len();
    let theme_backups_dir = default_checkpoints_dir().join(format!("themes-{run_id}"));
    let pkexec_path = resolve_pkexec_path();
    let (root_steps, aur_steps, user_steps) = partition_execution_steps(&steps);
    let mut completed_units = 0usize;
    let track_new_orphans = settings.auto_prune_new_orphans
        && steps
            .iter()
            .any(|s| s.provider == "pacman" || is_aur_provider(&s.provider));
    let pre_update_orphans = if track_new_orphans {
        query_pacman_true_orphans()
    } else {
        HashSet::new()
    };

    #[allow(clippy::too_many_arguments)]
    fn run_cli_step_seq<F: FnMut(&str, &str), P: FnMut(UpdateProgressEvent)>(
        step: &PlannedStep,
        cancel: Option<&CancelFlag>,
        pkexec_path: &str,
        raw_log: &mut RawLogRun,
        on_line: &mut F,
        on_progress: &mut P,
        diagnostics: &mut Vec<DiagnosticFinding>,
        providers_ran: &mut Vec<String>,
        failed_providers: &mut Vec<String>,
        succeeded_items: &mut usize,
        failed_items: &mut usize,
        skipped_items: &mut usize,
        had_error: &mut bool,
        os_system_failed: &mut bool,
        cancelled: &mut bool,
        self_healed_count: &mut usize,
        completed_units: &mut usize,
        total_units: usize,
    ) -> std::io::Result<()> {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            *cancelled = true;
            *skipped_items += step.item_count;
            let cmsg = format!("\n[refit] İptal isteği üzerine {} adımı atlandı.\n", step.provider);
            let _ = raw_log.append_raw("refit", "warn", "cancelled", cmsg.as_bytes());
            on_line("refit", &cmsg);
            return Ok(());
        }
        *completed_units += 1;
        let cur_unit = *completed_units;
        let frac = 0.15 + (0.75 * ((cur_unit - 1) as f64 / total_units.max(1) as f64));
        on_progress(UpdateProgressEvent {
            phase: "applying".into(),
            provider: step.provider.clone(),
            step_index: cur_unit,
            total_steps: total_units,
            fraction: frac,
        });
        if !providers_ran.contains(&step.provider) {
            providers_ran.push(step.provider.clone());
        }
        let banner = format!("\n=== [{cur_unit}/{total_units}] {} ===\n", step.label);
        raw_log.append_raw(&step.provider, "info", "step_start", banner.as_bytes())?;
        on_line(&step.provider, &banner);

        match run_argv_streaming_cancellable(&step.provider, &step.argv, true, cancel, raw_log, on_line) {
            Ok((status, output)) if status.success() => {
                let _ = output;
                *succeeded_items += step.item_count;
                let ok_msg = format!("\n[{}] Tamamlandı (çıkış: 0)\n", step.provider);
                let _ = raw_log.append_raw(&step.provider, "info", "step_ok", ok_msg.as_bytes());
                on_line(&step.provider, &ok_msg);
            }
            Ok((status, output)) => {
                let finding = analyze_step_failure(&step.provider, status.code(), &output, pkexec_path);
                let diag_msg = format!("\n[tanı · {}] {}: {}\n", step.provider, finding.title, finding.explanation);
                let _ = raw_log.append_raw(&step.provider, "warn", "diagnostic", diag_msg.as_bytes());
                on_line(&step.provider, &diag_msg);

                let mut recovered = false;
                if !cancel.is_some_and(|c| c.load(Ordering::Relaxed))
                    && (finding.auto_fix_argv.is_some() || finding.retry_backoff_ms.is_some())
                {
                    if let Some(ms) = finding.retry_backoff_ms {
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                    let mut fix_ok = true;
                    if let Some(ref fix_argv) = finding.auto_fix_argv {
                        let heal_hdr = format!(
                            "[öz-iyileştirme · {}] Otomatik onarım çalıştırılıyor: {}\n",
                            step.provider,
                            fix_argv.join(" ")
                        );
                        let _ = raw_log.append_raw(&step.provider, "info", "self_heal_start", heal_hdr.as_bytes());
                        on_line(&step.provider, &heal_hdr);
                        fix_ok = run_argv_streaming_cancellable(&step.provider, fix_argv, false, cancel, raw_log, on_line)
                            .map(|(s, _)| s.success())
                            .unwrap_or(false);
                    }
                    if fix_ok {
                        let retry_hdr = format!(
                            "[öz-iyileştirme · {}] Onarım sonrası adım yeniden deneniyor…\n",
                            step.provider
                        );
                        let _ = raw_log.append_raw(&step.provider, "info", "self_heal_retry", retry_hdr.as_bytes());
                        on_line(&step.provider, &retry_hdr);
                        if let Ok((retry_status, retry_out)) = run_argv_streaming_cancellable(
                            &step.provider,
                            &step.argv,
                            true,
                            cancel,
                            raw_log,
                            on_line,
                        ) {
                            if retry_status.success() {
                                recovered = true;
                                *self_healed_count += 1;
                                *succeeded_items += step.item_count;
                                let ok_msg = format!("\n[{}] Otomatik onarım ile başarıyla tamamlandı!\n", step.provider);
                                let _ = raw_log.append_raw(&step.provider, "info", "self_heal_ok", ok_msg.as_bytes());
                                on_line(&step.provider, &ok_msg);
                            } else {
                                diagnostics.push(analyze_step_failure(
                                    &step.provider,
                                    retry_status.code(),
                                    &retry_out,
                                    pkexec_path,
                                ));
                            }
                        }
                    }
                }
                diagnostics.push(finding);
                if !recovered {
                    *had_error = true;
                    *failed_items += step.item_count;
                    if !failed_providers.contains(&step.provider) {
                        failed_providers.push(step.provider.clone());
                    }
                    if is_primary_os_provider(&step.provider) {
                        *os_system_failed = true;
                    }
                    let err_msg = format!("[{}] Hata ile sonlandı (çıkış: {:?})\n", step.provider, status.code());
                    let _ = raw_log.append_raw(&step.provider, "error", "step_fail", err_msg.as_bytes());
                    on_line(&step.provider, &err_msg);
                }
            }
            Err(e) => {
                *had_error = true;
                *failed_items += step.item_count;
                if !failed_providers.contains(&step.provider) {
                    failed_providers.push(step.provider.clone());
                }
                if is_primary_os_provider(&step.provider) {
                    *os_system_failed = true;
                }
                let err_msg = format!("[{}] Başlatılamadı: {e}\n", step.provider);
                let _ = raw_log.append_raw(&step.provider, "error", "spawn_fail", err_msg.as_bytes());
                on_line(&step.provider, &err_msg);
                diagnostics.push(DiagnosticFinding {
                    kind: FailureKind::UnexecutableStep,
                    title: format!("{} Başlatılamadı", step.provider),
                    explanation: e.to_string(),
                    auto_fix_argv: None,
                    retry_backoff_ms: None,
                });
            }
        }
        Ok(())
    }

    // 2a. Lane 1: Root steps (bundled into ONE `pkexec` prompt when multiple root steps share `pkexec`)
    let can_bundle_root = root_steps.len() > 1
        && root_steps
            .iter()
            .all(|s| s.argv.first().map(String::as_str) == Some(pkexec_path.as_str()) && s.argv.len() > 1);
    if can_bundle_root {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            cancelled = true;
            for step in &root_steps {
                skipped_items += step.item_count;
            }
        } else {
            let script_path = run_dir.join("root-bundle.sh");
            let mut script = String::from("#!/usr/bin/env bash\nset -u\n");
            for (bidx, step) in root_steps.iter().enumerate() {
                let cmd_str = step.argv[1..]
                    .iter()
                    .map(|a| shell_single_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ");
                script.push_str(&format!(
                    "printf '\\n__REFIT_STEP_START:{bidx}__\\n'\n{cmd_str}\nrc=$?\nprintf '\\n__REFIT_STEP_END:{bidx}:%d__\\n' \"$rc\"\n"
                ));
            }
            if let Ok(()) = fs::write(&script_path, &script) {
                let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700));
                completed_units += 1;
                on_progress(UpdateProgressEvent {
                    phase: "applying".into(),
                    provider: root_steps[0].provider.clone(),
                    step_index: completed_units,
                    total_steps: total_units,
                    fraction: 0.15 + (0.75 * ((completed_units - 1) as f64 / total_units.max(1) as f64)),
                });
                let labels: Vec<&str> = root_steps.iter().map(|s| s.provider.as_str()).collect();
                let banner = format!("\n=== [{completed_units}/{total_units}] Tek Yetki Oturumu ({}) ===\n", labels.join(" + "));
                raw_log.append_raw("refit", "info", "root_bundle_start", banner.as_bytes())?;
                on_line("refit", &banner);
                for s in &root_steps {
                    if !providers_ran.contains(&s.provider) {
                        providers_ran.push(s.provider.clone());
                    }
                }
                let bash_bin = resolve_sys_bin("bash", "/bin/bash");
                let bundle_argv = vec![
                    pkexec_path.clone(),
                    bash_bin,
                    script_path.display().to_string(),
                ];
                let bundle_res = run_argv_streaming_cancellable(
                    "refit",
                    &bundle_argv,
                    true,
                    cancel.as_ref(),
                    &mut raw_log,
                    &mut on_line,
                );
                let _ = fs::remove_file(&script_path);
                completed_units += root_steps.len().saturating_sub(1);

                match bundle_res {
                    Ok((status, combined)) => {
                        for (bidx, step) in root_steps.iter().enumerate() {
                            let rc = parse_bundled_step_rc(&combined, bidx).or_else(|| status.code());
                            if rc == Some(0) {
                                succeeded_items += step.item_count;
                                let ok_msg = format!("\n[{}] Tamamlandı (çıkış: 0)\n", step.provider);
                                let _ = raw_log.append_raw(&step.provider, "info", "step_ok", ok_msg.as_bytes());
                                on_line(&step.provider, &ok_msg);
                            } else {
                                let step_out = extract_bundled_step_slice(&combined, bidx);
                                let finding = analyze_step_failure(&step.provider, rc, step_out, &pkexec_path);
                                let diag_msg = format!("\n[tanı · {}] {}: {}\n", step.provider, finding.title, finding.explanation);
                                let _ = raw_log.append_raw(&step.provider, "warn", "diagnostic", diag_msg.as_bytes());
                                on_line(&step.provider, &diag_msg);

                                let mut recovered = false;
                                if !cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
                                    && (finding.auto_fix_argv.is_some() || finding.retry_backoff_ms.is_some())
                                {
                                    if let Some(ms) = finding.retry_backoff_ms {
                                        std::thread::sleep(Duration::from_millis(ms));
                                    }
                                    let fix_ok = if let Some(ref fix_argv) = finding.auto_fix_argv {
                                        run_argv_streaming_cancellable(&step.provider, fix_argv, false, cancel.as_ref(), &mut raw_log, &mut on_line)
                                            .map(|(s, _)| s.success())
                                            .unwrap_or(false)
                                    } else {
                                        true
                                    };
                                    if fix_ok
                                        && let Ok((rs, _)) = run_argv_streaming_cancellable(&step.provider, &step.argv, true, cancel.as_ref(), &mut raw_log, &mut on_line)
                                            && rs.success() {
                                                recovered = true;
                                                self_healed_count += 1;
                                                succeeded_items += step.item_count;
                                            }
                                }
                                diagnostics.push(finding);
                                if !recovered {
                                    had_error = true;
                                    failed_items += step.item_count;
                                    if !failed_providers.contains(&step.provider) {
                                        failed_providers.push(step.provider.clone());
                                    }
                                    if is_primary_os_provider(&step.provider) {
                                        os_system_failed = true;
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        had_error = true;
                        for step in &root_steps {
                            failed_items += step.item_count;
                            if !failed_providers.contains(&step.provider) {
                                failed_providers.push(step.provider.clone());
                            }
                            if is_primary_os_provider(&step.provider) {
                                os_system_failed = true;
                            }
                        }
                        let err_msg = format!("[refit] Kök yetki oturumu başlatılamadı: {e}\n");
                        let _ = raw_log.append_raw("refit", "error", "spawn_fail", err_msg.as_bytes());
                        on_line("refit", &err_msg);
                    }
                }
            }
        }
    } else {
        for step in &root_steps {
            run_cli_step_seq(
                step,
                cancel.as_ref(),
                &pkexec_path,
                &mut raw_log,
                &mut on_line,
                &mut on_progress,
                &mut diagnostics,
                &mut providers_ran,
                &mut failed_providers,
                &mut succeeded_items,
                &mut failed_items,
                &mut skipped_items,
                &mut had_error,
                &mut os_system_failed,
                &mut cancelled,
                &mut self_healed_count,
                &mut completed_units,
                total_units,
            )?;
        }
    }

    // 2b. AUR Lane: sequential after Lane 1, skipped if primary OS update failed
    for step in &aur_steps {
        if os_system_failed {
            skipped_items += step.item_count;
            let skip_msg = format!(
                "\n[{}] Sistem paketi güncellemesi başarısız olduğu için kısmi yükseltmeyi önlemek adına AUR adımı atlandı.\n",
                step.provider
            );
            let _ = raw_log.append_raw(&step.provider, "warn", "skipped_after_os_fail", skip_msg.as_bytes());
            on_line(&step.provider, &skip_msg);
            continue;
        }
        run_cli_step_seq(
            step,
            cancel.as_ref(),
            &pkexec_path,
            &mut raw_log,
            &mut on_line,
            &mut on_progress,
            &mut diagnostics,
            &mut providers_ran,
            &mut failed_providers,
            &mut succeeded_items,
            &mut failed_items,
            &mut skipped_items,
            &mut had_error,
            &mut os_system_failed,
            &mut cancelled,
            &mut self_healed_count,
            &mut completed_units,
            total_units,
        )?;
    }

    // 2b-post. Automatically prune newly orphaned `--asdeps` packages created by the pacman/AUR update
    if track_new_orphans
        && !cancelled
        && !os_system_failed
        && providers_ran
            .iter()
            .any(|p| p == "pacman" || is_aur_provider(p))
    {
        let post_update_orphans = query_pacman_true_orphans();
        let newly_orphaned = diff_newly_orphaned_packages(&pre_update_orphans, &post_update_orphans);
        if !newly_orphaned.is_empty() {
            let prune_msg = format!(
                "\n[öz-temizlik] Güncelleme sırasında boşa çıkan {} geçici bağımlılık kaldırılıyor: {}\n",
                newly_orphaned.len(),
                newly_orphaned.join(", ")
            );
            let _ = raw_log.append_raw("refit", "info", "auto_prune_orphans", prune_msg.as_bytes());
            on_line("refit", &prune_msg);
            let mut prune_argv = vec![
                pkexec_path.clone(),
                resolve_sys_bin("pacman", "/usr/bin/pacman"),
                "-Rns".into(),
                "--noconfirm".into(),
            ];
            prune_argv.extend(newly_orphaned);
            match run_argv_streaming_cancellable(
                "refit",
                &prune_argv,
                true,
                cancel.as_ref(),
                &mut raw_log,
                &mut on_line,
            ) {
                Ok((st, _)) if st.success() => {
                    self_healed_count += 1;
                    let ok_msg = "[öz-temizlik] Boşa çıkan geçici bağımlılıklar temizlendi.\n";
                    let _ = raw_log.append_raw("refit", "info", "auto_prune_ok", ok_msg.as_bytes());
                    on_line("refit", ok_msg);
                }
                _ => {
                    let warn_msg = "[öz-temizlik] Geçici bağımlılık temizliği atlandı veya iptal edildi (güncelleme sonucunu etkilemez).\n";
                    let _ = raw_log.append_raw("refit", "warn", "auto_prune_skip", warn_msg.as_bytes());
                    on_line("refit", warn_msg);
                }
            }
        }
    }

    // 2c. System-owned Antigravity Desktop App (if requires_root, keep sequential so it doesn't race Lane 2 Polkit)
    let antigravity_needs_root = run_antigravity_app
        && matches!(
            crate::antigravity::detect_antigravity_app(),
            Some(crate::antigravity::AntigravityInstall::Directory { requires_root: true, .. })
        );
    if run_antigravity_app && antigravity_needs_root {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
            cancelled = true;
            skipped_items += 1;
        } else {
            completed_units += 1;
            on_progress(UpdateProgressEvent {
                phase: "applying".into(),
                provider: "antigravity".into(),
                step_index: completed_units,
                total_steps: total_units,
                fraction: 0.15 + (0.75 * ((completed_units - 1) as f64 / total_units.max(1) as f64)),
            });
            if !providers_ran.iter().any(|p| p == "antigravity") {
                providers_ran.push("antigravity".into());
            }
            let banner = format!("\n=== [{completed_units}/{total_units}] Google Antigravity 2.0 Masaüstü Uygulaması ===\n");
            let _ = raw_log.append_raw("antigravity", "info", "antigravity_start", banner.as_bytes());
            on_line("antigravity", &banner);
            match crate::antigravity::apply_antigravity_app_update(|msg| {
                let _ = raw_log.append_raw("antigravity", "stdout", "antigravity_step", msg.as_bytes());
                on_line("antigravity", msg);
            }) {
                Ok(()) => succeeded_items += 1,
                Err(e) => {
                    had_error = true;
                    failed_items += 1;
                    if !failed_providers.iter().any(|p| p == "antigravity") {
                        failed_providers.push("antigravity".into());
                    }
                    let emsg = format!("[antigravity] Güncelleme başarısız: {e}\n");
                    let _ = raw_log.append_raw("antigravity", "error", "antigravity_fail", emsg.as_bytes());
                    on_line("antigravity", &emsg);
                    diagnostics.push(DiagnosticFinding {
                        kind: FailureKind::Unknown,
                        title: "Antigravity Uygulama Güncelleme Hatası".into(),
                        explanation: e.to_string(),
                        auto_fix_argv: None,
                        retry_backoff_ms: None,
                    });
                }
            }
        }
    }

    // 2d. Lane 2: Independent user-level ecosystems run concurrently (max 4 workers)
    enum Lane2Task<'a> {
        CliStep(&'a PlannedStep),
        ThemeArchive(&'a crate::themes::ThemeUpdateOp),
        AntigravityUserApp,
        GnomeExt(String),
    }

    let mut lane2_tasks: VecDeque<Lane2Task<'_>> = VecDeque::new();
    for step in &user_steps {
        lane2_tasks.push_back(Lane2Task::CliStep(step));
    }
    for op in &archive_theme_ops {
        lane2_tasks.push_back(Lane2Task::ThemeArchive(op));
    }
    if run_antigravity_app && !antigravity_needs_root {
        lane2_tasks.push_back(Lane2Task::AntigravityUserApp);
    }
    for uuid in &gnome_ext_uuids {
        lane2_tasks.push_back(Lane2Task::GnomeExt(uuid.clone()));
    }

    if !lane2_tasks.is_empty() {
        struct ExecSink<'a, F, P> {
            raw_log: &'a mut RawLogRun,
            on_line: &'a mut F,
            on_progress: &'a mut P,
            diagnostics: &'a mut Vec<DiagnosticFinding>,
            providers_ran: &'a mut Vec<String>,
            failed_providers: &'a mut Vec<String>,
            succeeded_items: &'a mut usize,
            failed_items: &'a mut usize,
            skipped_items: &'a mut usize,
            had_error: &'a mut bool,
            cancelled: &'a mut bool,
            self_healed_count: &'a mut usize,
            completed_units: &'a mut usize,
            total_units: usize,
        }

        let worker_count = lane2_tasks.len().clamp(1, 4);
        let queue_mutex = Mutex::new(lane2_tasks);
        let sink_mutex = Mutex::new(ExecSink {
            raw_log: &mut raw_log,
            on_line: &mut on_line,
            on_progress: &mut on_progress,
            diagnostics: &mut diagnostics,
            providers_ran: &mut providers_ran,
            failed_providers: &mut failed_providers,
            succeeded_items: &mut succeeded_items,
            failed_items: &mut failed_items,
            skipped_items: &mut skipped_items,
            had_error: &mut had_error,
            cancelled: &mut cancelled,
            self_healed_count: &mut self_healed_count,
            completed_units: &mut completed_units,
            total_units,
        });
        let cancel_ref = cancel.as_ref();
        let pkexec_ref = &pkexec_path;
        let backups_ref = &theme_backups_dir;
        let curl_bin = find_in_path("curl");
        let ge_bin = find_in_path("gnome-extensions");
        let shell_ver = crate::util::detect_gnome_shell_major();

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let next_task = queue_mutex.lock().unwrap().pop_front();
                    let Some(task) = next_task else {
                        break;
                    };
                    if cancel_ref.is_some_and(|c| c.load(Ordering::Relaxed)) {
                        let mut s = sink_mutex.lock().unwrap();
                        *s.cancelled = true;
                        match task {
                            Lane2Task::CliStep(st) => *s.skipped_items += st.item_count,
                            _ => *s.skipped_items += 1,
                        }
                        continue;
                    }

                    match task {
                        Lane2Task::CliStep(step) => {
                            {
                                let mut s = sink_mutex.lock().unwrap();
                                *s.completed_units += 1;
                                let idx = *s.completed_units;
                                let tot_units = s.total_units;
                                let tot = tot_units.max(1);
                                (s.on_progress)(UpdateProgressEvent {
                                    phase: "applying".into(),
                                    provider: step.provider.clone(),
                                    step_index: idx,
                                    total_steps: tot_units,
                                    fraction: 0.15 + (0.75 * ((idx - 1) as f64 / tot as f64)),
                                });
                                if !s.providers_ran.contains(&step.provider) {
                                    s.providers_ran.push(step.provider.clone());
                                }
                                let banner = format!("\n=== [{idx}/{tot_units}] {} ===\n", step.label);
                                let _ = s.raw_log.append_raw(&step.provider, "info", "step_start", banner.as_bytes());
                                (s.on_line)(&step.provider, &banner);
                            }

                            if step.provider == "desktop-themes"
                                && let Some(pos) = step.argv.iter().position(|a| a == "-C")
                                    && let Some(repo_dir) = step.argv.get(pos + 1) {
                                        let tname = Path::new(repo_dir)
                                            .file_name()
                                            .map(|n| n.to_string_lossy().to_string())
                                            .unwrap_or_else(|| "theme".into());
                                        let _ = crate::theme_updater::backup_theme_directory(Path::new(repo_dir), backups_ref, &tname);
                                    }

                            let res = run_argv_streaming_sink(&step.provider, &step.argv, true, cancel_ref, |stream_name, bytes| {
                                let text = String::from_utf8_lossy(bytes);
                                let mut s = sink_mutex.lock().unwrap();
                                let _ = s.raw_log.append_raw(&step.provider, stream_name, "chunk", bytes);
                                (s.on_line)(&step.provider, &text);
                            });

                            match res {
                                Ok((status, _)) if status.success() => {
                                    let mut s = sink_mutex.lock().unwrap();
                                    *s.succeeded_items += step.item_count;
                                    let ok_msg = format!("\n[{}] Tamamlandı (çıkış: 0)\n", step.provider);
                                    let _ = s.raw_log.append_raw(&step.provider, "info", "step_ok", ok_msg.as_bytes());
                                    (s.on_line)(&step.provider, &ok_msg);
                                }
                                Ok((status, output)) => {
                                    let finding = analyze_step_failure(&step.provider, status.code(), &output, pkexec_ref);
                                    {
                                        let mut s = sink_mutex.lock().unwrap();
                                        let diag_msg = format!("\n[tanı · {}] {}: {}\n", step.provider, finding.title, finding.explanation);
                                        let _ = s.raw_log.append_raw(&step.provider, "warn", "diagnostic", diag_msg.as_bytes());
                                        (s.on_line)(&step.provider, &diag_msg);
                                    }
                                    let mut recovered = false;
                                    if !cancel_ref.is_some_and(|c| c.load(Ordering::Relaxed))
                                        && (finding.auto_fix_argv.is_some() || finding.retry_backoff_ms.is_some())
                                    {
                                        if let Some(ms) = finding.retry_backoff_ms {
                                            std::thread::sleep(Duration::from_millis(ms));
                                        }
                                        let fix_ok = if let Some(ref fix_argv) = finding.auto_fix_argv {
                                            run_argv_streaming_sink(&step.provider, fix_argv, false, cancel_ref, |sn, bytes| {
                                                let text = String::from_utf8_lossy(bytes);
                                                let mut s = sink_mutex.lock().unwrap();
                                                let _ = s.raw_log.append_raw(&step.provider, sn, "chunk", bytes);
                                                (s.on_line)(&step.provider, &text);
                                            })
                                            .map(|(st, _)| st.success())
                                            .unwrap_or(false)
                                        } else {
                                            true
                                        };
                                        if fix_ok
                                            && let Ok((rs, _)) = run_argv_streaming_sink(&step.provider, &step.argv, true, cancel_ref, |sn, bytes| {
                                                let text = String::from_utf8_lossy(bytes);
                                                let mut s = sink_mutex.lock().unwrap();
                                                let _ = s.raw_log.append_raw(&step.provider, sn, "chunk", bytes);
                                                (s.on_line)(&step.provider, &text);
                                            })
                                                && rs.success() {
                                                    recovered = true;
                                                }
                                    }
                                    let mut s = sink_mutex.lock().unwrap();
                                    s.diagnostics.push(finding);
                                    if recovered {
                                        *s.self_healed_count += 1;
                                        *s.succeeded_items += step.item_count;
                                    } else {
                                        *s.had_error = true;
                                        *s.failed_items += step.item_count;
                                        if !s.failed_providers.contains(&step.provider) {
                                            s.failed_providers.push(step.provider.clone());
                                        }
                                        let err_msg = format!("[{}] Hata ile sonlandı (çıkış: {:?})\n", step.provider, status.code());
                                        let _ = s.raw_log.append_raw(&step.provider, "error", "step_fail", err_msg.as_bytes());
                                        (s.on_line)(&step.provider, &err_msg);
                                    }
                                }
                                Err(e) => {
                                    let mut s = sink_mutex.lock().unwrap();
                                    *s.had_error = true;
                                    *s.failed_items += step.item_count;
                                    if !s.failed_providers.contains(&step.provider) {
                                        s.failed_providers.push(step.provider.clone());
                                    }
                                    let err_msg = format!("[{}] Başlatılamadı: {e}\n", step.provider);
                                    let _ = s.raw_log.append_raw(&step.provider, "error", "spawn_fail", err_msg.as_bytes());
                                    (s.on_line)(&step.provider, &err_msg);
                                    s.diagnostics.push(DiagnosticFinding {
                                        kind: FailureKind::UnexecutableStep,
                                        title: format!("{} Başlatılamadı", step.provider),
                                        explanation: e.to_string(),
                                        auto_fix_argv: None,
                                        retry_backoff_ms: None,
                                    });
                                }
                            }
                        }
                        Lane2Task::ThemeArchive(op) => {
                            if let crate::themes::ThemeUpdateOp::ArchiveInstall {
                                theme_name,
                                target_dir,
                                download_url,
                                source_repo_url,
                                new_version,
                                new_commit,
                            } = op
                            {
                                {
                                    let mut s = sink_mutex.lock().unwrap();
                                    *s.completed_units += 1;
                                    let cur_idx = *s.completed_units;
                                    let tot_units = s.total_units;
                                    let tot = tot_units.max(1);
                                    (s.on_progress)(UpdateProgressEvent {
                                        phase: "applying".into(),
                                        provider: "desktop-themes".into(),
                                        step_index: cur_idx,
                                        total_steps: tot_units,
                                        fraction: 0.15 + (0.75 * ((cur_idx - 1) as f64 / tot as f64)),
                                    });
                                    if !s.providers_ran.iter().any(|p| p == "desktop-themes") {
                                        s.providers_ran.push("desktop-themes".into());
                                    }
                                    let banner = format!("\n=== [{cur_idx}/{tot_units}] İkon / İmleç / Tema Paketi: {} → {} ===\n", theme_name, new_version);
                                    let _ = s.raw_log.append_raw("desktop-themes", "info", "theme_start", banner.as_bytes());
                                    (s.on_line)("desktop-themes", &banner);
                                }
                                let res = crate::theme_updater::apply_theme_archive_update(
                                    theme_name,
                                    Path::new(target_dir),
                                    download_url,
                                    source_repo_url,
                                    new_version,
                                    new_commit.as_deref(),
                                    backups_ref,
                                    |msg| {
                                        let mut s = sink_mutex.lock().unwrap();
                                        let _ = s.raw_log.append_raw("desktop-themes", "stdout", "theme_step", msg.as_bytes());
                                        (s.on_line)("desktop-themes", msg);
                                    },
                                );
                                let mut s = sink_mutex.lock().unwrap();
                                match res {
                                    Ok(()) => *s.succeeded_items += 1,
                                    Err(e) => {
                                        *s.had_error = true;
                                        *s.failed_items += 1;
                                        if !s.failed_providers.iter().any(|p| p == "desktop-themes") {
                                            s.failed_providers.push("desktop-themes".into());
                                        }
                                        let emsg = format!("[desktop-themes] `{theme_name}` güncellenemedi: {e}\n");
                                        let _ = s.raw_log.append_raw("desktop-themes", "error", "theme_fail", emsg.as_bytes());
                                        (s.on_line)("desktop-themes", &emsg);
                                        s.diagnostics.push(DiagnosticFinding {
                                            kind: FailureKind::Unknown,
                                            title: format!("Tema Güncelleme Hatası ({theme_name})"),
                                            explanation: e.to_string(),
                                            auto_fix_argv: None,
                                            retry_backoff_ms: None,
                                        });
                                    }
                                }
                            }
                        }
                        Lane2Task::AntigravityUserApp => {
                            {
                                let mut s = sink_mutex.lock().unwrap();
                                *s.completed_units += 1;
                                let cur_idx = *s.completed_units;
                                let tot_units = s.total_units;
                                let tot = tot_units.max(1);
                                (s.on_progress)(UpdateProgressEvent {
                                    phase: "applying".into(),
                                    provider: "antigravity".into(),
                                    step_index: cur_idx,
                                    total_steps: tot_units,
                                    fraction: 0.15 + (0.75 * ((cur_idx - 1) as f64 / tot as f64)),
                                });
                                if !s.providers_ran.iter().any(|p| p == "antigravity") {
                                    s.providers_ran.push("antigravity".into());
                                }
                                let banner = format!("\n=== [{cur_idx}/{tot_units}] Google Antigravity 2.0 Masaüstü Uygulaması ===\n");
                                let _ = s.raw_log.append_raw("antigravity", "info", "antigravity_start", banner.as_bytes());
                                (s.on_line)("antigravity", &banner);
                            }
                            let res = crate::antigravity::apply_antigravity_app_update(|msg| {
                                let mut s = sink_mutex.lock().unwrap();
                                let _ = s.raw_log.append_raw("antigravity", "stdout", "antigravity_step", msg.as_bytes());
                                (s.on_line)("antigravity", msg);
                            });
                            let mut s = sink_mutex.lock().unwrap();
                            match res {
                                Ok(()) => *s.succeeded_items += 1,
                                Err(e) => {
                                    *s.had_error = true;
                                    *s.failed_items += 1;
                                    if !s.failed_providers.iter().any(|p| p == "antigravity") {
                                        s.failed_providers.push("antigravity".into());
                                    }
                                    let emsg = format!("[antigravity] Güncelleme başarısız: {e}\n");
                                    let _ = s.raw_log.append_raw("antigravity", "error", "antigravity_fail", emsg.as_bytes());
                                    (s.on_line)("antigravity", &emsg);
                                    s.diagnostics.push(DiagnosticFinding {
                                        kind: FailureKind::Unknown,
                                        title: "Antigravity Uygulama Güncelleme Hatası".into(),
                                        explanation: e.to_string(),
                                        auto_fix_argv: None,
                                        retry_backoff_ms: None,
                                    });
                                }
                            }
                        }
                        Lane2Task::GnomeExt(uuid) => {
                            if !is_valid_gnome_ext_uuid(&uuid) {
                                let mut s = sink_mutex.lock().unwrap();
                                *s.had_error = true;
                                *s.failed_items += 1;
                                if !s.failed_providers.iter().any(|p| p == "gnome-extensions") {
                                    s.failed_providers.push("gnome-extensions".into());
                                }
                                let emsg = format!("[gnome-extensions] Geçersiz uzantı kimliği atlandı: {uuid}\n");
                                let _ = s.raw_log.append_raw("gnome-extensions", "error", "invalid_uuid", emsg.as_bytes());
                                (s.on_line)("gnome-extensions", &emsg);
                                continue;
                            }
                            {
                                let mut s = sink_mutex.lock().unwrap();
                                *s.completed_units += 1;
                                let cur_idx = *s.completed_units;
                                let tot_units = s.total_units;
                                let tot = tot_units.max(1);
                                (s.on_progress)(UpdateProgressEvent {
                                    phase: "applying".into(),
                                    provider: "gnome-extensions".into(),
                                    step_index: cur_idx,
                                    total_steps: tot_units,
                                    fraction: 0.15 + (0.75 * ((cur_idx - 1) as f64 / tot as f64)),
                                });
                                if !s.providers_ran.iter().any(|p| p == "gnome-extensions") {
                                    s.providers_ran.push("gnome-extensions".into());
                                }
                                let banner = format!("\n=== [{cur_idx}/{tot_units}] GNOME Uzantısı: {uuid} ===\n");
                                let _ = s.raw_log.append_raw("gnome-extensions", "info", "ext_start", banner.as_bytes());
                                (s.on_line)("gnome-extensions", &banner);
                            }
                            match (curl_bin.as_ref(), ge_bin.as_ref()) {
                                (Some(curl), Some(ge)) => {
                                    let dl_dir = crate::paths::xdg_cache_dir().join(format!("refit/ext-tmp-{}", std::process::id()));
                                    let _ = std::os::unix::fs::DirBuilderExt::mode(
                                        std::fs::DirBuilder::new().recursive(true),
                                        0o700,
                                    )
                                    .create(&dl_dir);
                                    let zip_path = dl_dir.join(format!("{uuid}.shell-extension.zip"));
                                    let dl_url = format!(
                                        "https://extensions.gnome.org/download-extension/{uuid}.shell-extension.zip?shell_version={shell_ver}"
                                    );
                                    let dl_argv = vec![
                                        curl.display().to_string(),
                                        "-fSL".into(),
                                        "--proto".into(),
                                        "=https".into(),
                                        "--proto-redir".into(),
                                        "=https".into(),
                                        "--max-time".into(),
                                        "20".into(),
                                        "-o".into(),
                                        zip_path.display().to_string(),
                                        dl_url,
                                    ];
                                    let dl_ok = run_argv_streaming_sink("gnome-extensions", &dl_argv, false, cancel_ref, |sn, bytes| {
                                        let text = String::from_utf8_lossy(bytes);
                                        let mut s = sink_mutex.lock().unwrap();
                                        let _ = s.raw_log.append_raw("gnome-extensions", sn, "chunk", bytes);
                                        (s.on_line)("gnome-extensions", &text);
                                    })
                                    .is_ok_and(|(st, _)| st.success());
                                    if dl_ok {
                                        let inst_argv = vec![
                                            ge.display().to_string(),
                                            "install".into(),
                                            "--force".into(),
                                            zip_path.display().to_string(),
                                        ];
                                        let inst_ok = run_argv_streaming_sink("gnome-extensions", &inst_argv, false, cancel_ref, |sn, bytes| {
                                            let text = String::from_utf8_lossy(bytes);
                                            let mut s = sink_mutex.lock().unwrap();
                                            let _ = s.raw_log.append_raw("gnome-extensions", sn, "chunk", bytes);
                                            (s.on_line)("gnome-extensions", &text);
                                        })
                                        .is_ok_and(|(st, _)| st.success());
                                        let _ = fs::remove_file(&zip_path);
                                        let mut s = sink_mutex.lock().unwrap();
                                        if inst_ok {
                                            *s.succeeded_items += 1;
                                            let ok_msg = format!("[gnome-extensions] {uuid} güncellendi.\n");
                                            let _ = s.raw_log.append_raw("gnome-extensions", "info", "ext_ok", ok_msg.as_bytes());
                                            (s.on_line)("gnome-extensions", &ok_msg);
                                        } else {
                                            *s.had_error = true;
                                            *s.failed_items += 1;
                                            if !s.failed_providers.iter().any(|p| p == "gnome-extensions") {
                                                s.failed_providers.push("gnome-extensions".into());
                                            }
                                            let emsg = format!("[gnome-extensions] {uuid} kurulumu başarısız.\n");
                                            let _ = s.raw_log.append_raw("gnome-extensions", "error", "ext_install_fail", emsg.as_bytes());
                                            (s.on_line)("gnome-extensions", &emsg);
                                            s.diagnostics.push(DiagnosticFinding {
                                                kind: FailureKind::Unknown,
                                                title: format!("GNOME Uzantı Kurulum Hatası ({uuid})"),
                                                explanation: "gnome-extensions install --force başarısız oldu.".into(),
                                                auto_fix_argv: None,
                                                retry_backoff_ms: None,
                                            });
                                        }
                                    } else {
                                        let _ = fs::remove_file(&zip_path);
                                        let mut s = sink_mutex.lock().unwrap();
                                        *s.had_error = true;
                                        *s.failed_items += 1;
                                        if !s.failed_providers.iter().any(|p| p == "gnome-extensions") {
                                            s.failed_providers.push("gnome-extensions".into());
                                        }
                                        let emsg = format!("[gnome-extensions] {uuid} indirilemedi.\n");
                                        let _ = s.raw_log.append_raw("gnome-extensions", "error", "ext_dl_fail", emsg.as_bytes());
                                        (s.on_line)("gnome-extensions", &emsg);
                                        s.diagnostics.push(DiagnosticFinding {
                                            kind: FailureKind::TransientNetwork,
                                            title: format!("GNOME Uzantısı İndirilemedi ({uuid})"),
                                            explanation: "extensions.gnome.org üzerinden arşiv indirilemedi.".into(),
                                            auto_fix_argv: None,
                                            retry_backoff_ms: None,
                                        });
                                    }
                                }
                                _ => {
                                    let mut s = sink_mutex.lock().unwrap();
                                    *s.had_error = true;
                                    *s.failed_items += 1;
                                    if !s.failed_providers.iter().any(|p| p == "gnome-extensions") {
                                        s.failed_providers.push("gnome-extensions".into());
                                    }
                                    let emsg = "[gnome-extensions] curl veya gnome-extensions bulunamadı.\n";
                                    let _ = s.raw_log.append_raw("gnome-extensions", "error", "ext_missing_bin", emsg.as_bytes());
                                    (s.on_line)("gnome-extensions", emsg);
                                }
                            }
                        }
                    }
                });
            }
        });
    }

    // 3. Post-update boot & kernel/initramfs verification + pending config check
    let boot_health_warning = verify_post_update_boot_health();
    if let Some(ref bwarn) = boot_health_warning {
        let line = format!("\n[refit] {bwarn}\n");
        let _ = raw_log.append_raw("refit", "error", "boot_health", line.as_bytes());
        on_line("refit", &line);
    }
    let pending_configs = scan_pending_config_files();
    if !pending_configs.is_empty() {
        let cfg_line = format!(
            "\n[refit] Bilgi: İncelenmesi önerilen {} yapılandırma dosyası (.pacnew/.rpmnew/.dpkg-dist) mevcut.\n",
            pending_configs.len()
        );
        let _ = raw_log.append_raw("refit", "info", "pending_configs", cfg_line.as_bytes());
        on_line("refit", &cfg_line);
    }

    let final_status = if cancelled {
        if succeeded_items > 0 { "partial" } else { "cancelled" }
    } else if !had_error && failed_items == 0 {
        "success"
    } else if succeeded_items > 0 {
        "partial"
    } else {
        "failed"
    };

    let reboot = check_reboot_required();
    let mut manifest = raw_log.finish(mode, final_status, succeeded_items, reboot, providers_ran)?;
    manifest.failed_count = failed_items;
    manifest.skipped_count = skipped_items;
    manifest.failed_providers = failed_providers;
    manifest.checkpoint_id = checkpoint_id;
    manifest.diagnostics = diagnostics;
    manifest.self_healed_count = self_healed_count;
    manifest.boot_health_warning = boot_health_warning;
    manifest.pending_config_files = pending_configs;
    let _ = write_manifest(&run_dir, &manifest);

    if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
        let _ = store.save_run(&manifest);
    }
    let _ = prune_old_runs(&runs_root);
    Ok(manifest)
}

/// Executes a full rollback to a saved `UpdateCheckpoint`, streaming raw output and saving a rollback `RunManifest`.
pub fn execute_rollback_streaming<F>(checkpoint_id: &str, mut on_chunk: F) -> std::io::Result<RunManifest>
where
    F: FnMut(&str, &str),
{
    let all_cps = list_checkpoints(&default_checkpoints_dir(), 100);
    let cp = all_cps
        .into_iter()
        .find(|c| c.checkpoint_id == checkpoint_id)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("Checkpoint bulunamadı: {checkpoint_id}")))?;

    let priv_cmd = resolve_pkexec_path();
    let plan = build_rollback_plan(&cp, &priv_cmd);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let run_id = format!("rollback-{now}-{}", std::process::id());
    let runs_root = default_runs_dir();
    let run_dir = runs_root.join(&run_id);
    let mut raw_log = RawLogRun::create(&runs_root, &run_id)?;

    if plan.is_empty() {
        let msg = "[geri-dönüş] Bu nokta için yerel önbellekte veya kullanıcı araçlarında geri alınabilir adım bulunamadı.\n";
        raw_log.append_raw("rollback", "warn", "empty_plan", msg.as_bytes())?;
        on_chunk("rollback", msg);
        return raw_log.finish("rollback", "partial", 0, check_reboot_required(), vec![]);
    }

    let mut had_error = false;
    let mut ok_count = 0usize;
    for (idx, (label, argv)) in plan.iter().enumerate() {
        let hdr = format!("\n=== [Geri Dönüş {}/{}] {} ===\n", idx + 1, plan.len(), label);
        raw_log.append_raw("rollback", "info", "step_start", hdr.as_bytes())?;
        on_chunk("rollback", &hdr);

        match run_argv_streaming("rollback", argv, true, &mut raw_log, &mut on_chunk) {
            Ok((st, _)) if st.success() => ok_count += 1,
            _ => had_error = true,
        }
    }

    let status = if !had_error {
        "success"
    } else if ok_count > 0 {
        "partial"
    } else {
        "failed"
    };
    let mut manifest = raw_log.finish("rollback", status, ok_count, check_reboot_required(), vec!["rollback".into()])?;
    manifest.checkpoint_id = Some(checkpoint_id.to_string());
    let _ = write_manifest(&run_dir, &manifest);
    if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
        let _ = store.save_run(&manifest);
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Urgency, VersionBump, VersionDiff};

    fn dummy_item(provider: &str, raw: &str) -> UpdateItem {
        UpdateItem {
            id: format!("{provider}:{raw}"),
            provider: provider.into(),
            category: "system".into(),
            sub_group: None,
            raw_name: raw.into(),
            display_name: raw.into(),
            name_source: "fallback".into(),
            summary: String::new(),
            icon_name: "package-x-generic-symbolic".into(),
            current_version: "1.0".into(),
            new_version: "1.1".into(),
            version_bump: VersionBump::Minor,
            version_diff: VersionDiff {
                bump: VersionBump::Minor,
                common_prefix: "1.".into(),
                old_diff: "0".into(),
                new_diff: "1".into(),
            },
            download_bytes: 0,
            installed_delta_bytes: 0,
            urgency: Urgency::Standard,
            requires_reboot: false,
            selectable: true,
            held: false,
            advisories: Vec::new(),
        }
    }

    #[test]
    fn execution_plan_always_passes_non_blocking_flags_even_in_tui_mode() {
        let items = vec![
            dummy_item("pacman", "linux-cachyos"),
            dummy_item("bun", "vercel"),
            dummy_item("cargo", "ripgrep"),
        ];
        // Even with non_interactive = false, `--noconfirm` MUST be present so blind 'e' prompts never occur!
        let plan = build_execution_plan(&items, false);
        assert!(plan[0].argv.iter().any(|a| a.ends_with("pkexec")));
        assert!(plan[0].argv.iter().any(|a| a == "--noconfirm"));
        assert!(plan[0].argv.iter().any(|a| a == "--needed"));
        if find_user_tool("bun").is_some() {
            let bun_step = plan.iter().find(|s| s.provider == "bun").unwrap();
            assert!(bun_step.argv.iter().any(|a| a == "vercel@latest"));
        }
        if find_user_tool("cargo").is_some() {
            let cargo_step = plan.iter().find(|s| s.provider == "cargo").unwrap();
            assert!(cargo_step.argv.iter().any(|a| a == "ripgrep"));
            assert!(cargo_step.argv.iter().any(|a| a == "--locked"));
        }
    }

    #[test]
    fn raw_4kib_streaming_never_hangs_on_prompt_without_newline() {
        let tmp = std::env::temp_dir().join(format!("refit-stream-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let mut raw_log = RawLogRun::create(&tmp, "stream-1").unwrap();
        let mut received = String::new();
        // `printf` emits prompt without trailing newline; stdin is null so any read returns EOF immediately!
        let argv = vec!["/usr/bin/printf".to_string(), ":: Proceed with installation? [Y/n] ".to_string()];
        let (st, out) = run_argv_streaming("test", &argv, false, &mut raw_log, &mut |_p, chunk| {
            received.push_str(chunk);
        })
        .unwrap();
        assert!(st.success());
        assert_eq!(out, ":: Proceed with installation? [Y/n] ");
        assert_eq!(received, ":: Proceed with installation? [Y/n] ");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn execution_plan_schedules_antigravity_cli_step() {
        let items = vec![
            dummy_item("antigravity", "antigravity-app"),
            dummy_item("antigravity", "antigravity-cli"),
        ];
        let plan = build_execution_plan(&items, true);
        if find_user_tool("agy").or_else(|| find_in_path("agy")).is_some() {
            assert!(plan.iter().any(|s| s.provider == "antigravity" && s.argv.iter().any(|a| a == "update")));
        }
    }

    #[test]
    fn execution_plan_passes_ignore_for_held_pacman_packages() {
        let mut held_pkg = dummy_item("pacman", "nvidia");
        held_pkg.held = true;
        let active_pkg = dummy_item("pacman", "bash");
        let plan = build_execution_plan(&[held_pkg, active_pkg], true);
        let pac = plan.iter().find(|s| s.provider == "pacman").unwrap();
        assert_eq!(pac.item_count, 1);
        let pos = pac.argv.iter().position(|a| a == "--ignore").unwrap();
        assert_eq!(pac.argv[pos + 1], "nvidia");
    }

    #[test]
    fn isolation_helpers_and_uuid_validation_work() {
        assert!(is_primary_os_provider("pacman"));
        assert!(is_aur_provider("paru"));
        assert!(!is_aur_provider("flatpak"));
        assert!(is_valid_gnome_ext_uuid("blur-my-shell@aunetx"));
        assert!(!is_valid_gnome_ext_uuid("../evil@aunetx"));
        assert!(!is_valid_gnome_ext_uuid("a/b@c"));
    }

    #[test]
    fn two_lane_partition_and_shell_quote_work() {
        assert_eq!(shell_single_quote("foo'bar baz"), "'foo'\\''bar baz'");
        let steps = vec![
            PlannedStep { provider: "pacman".into(), label: "".into(), argv: vec![], needs_root: true, item_count: 1 },
            PlannedStep { provider: "flatpak".into(), label: "".into(), argv: vec![], needs_root: true, item_count: 1 },
            PlannedStep { provider: "paru".into(), label: "".into(), argv: vec![], needs_root: false, item_count: 1 },
            PlannedStep { provider: "bun".into(), label: "".into(), argv: vec![], needs_root: false, item_count: 1 },
            PlannedStep { provider: "uv".into(), label: "".into(), argv: vec![], needs_root: false, item_count: 1 },
        ];
        let (r, a, u) = partition_execution_steps(&steps);
        assert_eq!(r.len(), 2);
        assert_eq!(a.len(), 1);
        assert_eq!(u.len(), 2);
    }

    #[test]
    fn execution_plan_toggles_removemake_for_aur_helpers() {
        let on_cfg = RefitSettings {
            remove_aur_makedepends: true,
            ..Default::default()
        };
        let off_cfg = RefitSettings {
            remove_aur_makedepends: false,
            ..Default::default()
        };

        if find_user_tool("paru").is_some() {
            let items = vec![dummy_item("paru", "spoofdpi-bin")];
            let plan_on = build_execution_plan_with_settings(&items, true, &on_cfg);
            let step_on = plan_on.iter().find(|s| s.provider == "paru").unwrap();
            assert!(step_on.argv.iter().any(|a| a == "--removemake"));

            let plan_off = build_execution_plan_with_settings(&items, true, &off_cfg);
            let step_off = plan_off.iter().find(|s| s.provider == "paru").unwrap();
            assert!(!step_off.argv.iter().any(|a| a == "--removemake"));
        }

        if find_user_tool("yay").is_some() {
            let items = vec![dummy_item("yay", "spoofdpi-bin")];
            let plan_on = build_execution_plan_with_settings(&items, true, &on_cfg);
            let step_on = plan_on.iter().find(|s| s.provider == "yay").unwrap();
            assert!(step_on.argv.iter().any(|a| a == "--removemake"));

            let plan_off = build_execution_plan_with_settings(&items, true, &off_cfg);
            let step_off = plan_off.iter().find(|s| s.provider == "yay").unwrap();
            assert!(!step_off.argv.iter().any(|a| a == "--removemake"));
        }
    }

    #[test]
    fn diff_newly_orphaned_packages_protects_preexisting_and_critical_pkgs() {
        let pre: HashSet<String> = ["dkms", "zip", "imagemagick"]
            .into_iter()
            .map(String::from)
            .collect();
        let post: HashSet<String> = [
            "dkms",
            "zip",
            "imagemagick",
            "haskell-http2",
            "ghc-libs",
            "meson",
            "vala",
            "linux-cachyos",
            "nvidia-open-dkms",
            "systemd-libs",
            "limine-mkinitcpio-hook",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let diff = diff_newly_orphaned_packages(&pre, &post);
        assert_eq!(
            diff,
            vec![
                "ghc-libs".to_string(),
                "haskell-http2".to_string(),
                "meson".to_string(),
                "vala".to_string()
            ]
        );
    }
}
