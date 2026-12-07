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
    analyze_step_failure, is_package_manager_process_alive, verify_post_update_boot_health, DiagnosticFinding,
};
use crate::model::{RunManifest, UpdateItem};
use crate::preflight::{
    check_reboot_required, detect_active_locks, enriched_user_path, find_in_path, resolve_pkexec_path,
    resolve_sys_bin, scan_pending_config_files,
};
pub use crate::preflight::find_user_tool;
use crate::rawlog::{prune_old_runs, write_manifest, RawLogRun};
use crate::storage::RefitStore;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct PlannedStep {
    pub provider: String,
    pub label: String,
    pub argv: Vec<String>,
    pub needs_root: bool,
}

pub fn default_runs_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("refit").join("runs")
}

/// Finds a companion binary (`refit-gui`, `refit-tui`, `refitd`) checking sibling dir, `~/.local/bin`, and PATH.
pub fn find_companion_bin(name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sib = dir.join(name);
            if sib.is_file() {
                return Some(sib);
            }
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

fn is_opensuse_rolling() -> bool {
    fs::read_to_string("/etc/os-release")
        .map(|s| {
            let l = s.to_lowercase();
            l.contains("tumbleweed") || l.contains("slowroll")
        })
        .unwrap_or(false)
}

/// Builds the ordered, allowlisted execution plan for all selected update items across OS & developer ecosystems.
/// Always uses non-blocking confirmation flags + graphical Polkit so child processes can NEVER hang on invisible TTY prompts.
pub fn build_execution_plan(items: &[UpdateItem], _non_interactive: bool) -> Vec<PlannedStep> {
    let active: Vec<&UpdateItem> = items.iter().filter(|i| !i.held).collect();
    let has_provider = |p: &str| active.iter().any(|i| i.provider == p);
    let selected_names = |p: &str| -> Vec<String> {
        active
            .iter()
            .filter(|i| i.provider == p)
            .map(|i| i.raw_name.clone())
            .collect()
    };

    let priv_cmd = resolve_pkexec_path();
    let mut steps = Vec::new();

    // 1. OS System Packages (strictly via Polkit, non-blocking confirmation)
    if has_provider("pacman") {
        steps.push(PlannedStep {
            provider: "pacman".into(),
            label: "Sistem paketleri (pacman -Syu)".into(),
            argv: vec![
                priv_cmd.clone(),
                resolve_sys_bin("pacman", "/usr/bin/pacman"),
                "-Syu".into(),
                "--noconfirm".into(),
                "--needed".into(),
            ],
            needs_root: true,
        });
    } else if has_provider("rpm-ostree") {
        steps.push(PlannedStep {
            provider: "rpm-ostree".into(),
            label: "Atomik sistem imajı (rpm-ostree upgrade)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("rpm-ostree", "/usr/bin/rpm-ostree"), "upgrade".into()],
            needs_root: true,
        });
    } else if has_provider("bootc") {
        steps.push(PlannedStep {
            provider: "bootc".into(),
            label: "Konteyner sistem imajı (bootc upgrade)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("bootc", "/usr/bin/bootc"), "upgrade".into()],
            needs_root: true,
        });
    } else if has_provider("eopkg") {
        steps.push(PlannedStep {
            provider: "eopkg".into(),
            label: "Sistem paketleri (eopkg up -y)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("eopkg", "/usr/bin/eopkg"), "up".into(), "-y".into()],
            needs_root: true,
        });
    } else if has_provider("emerge") {
        steps.push(PlannedStep {
            provider: "emerge".into(),
            label: "Gentoo Portage (emerge -uDN @world)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("emerge", "/usr/bin/emerge"), "-uDN".into(), "@world".into()],
            needs_root: true,
        });
    } else if has_provider("dnf5") {
        steps.push(PlannedStep {
            provider: "dnf5".into(),
            label: "Sistem paketleri (dnf5 upgrade)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("dnf5", "/usr/bin/dnf5"), "upgrade".into(), "-y".into()],
            needs_root: true,
        });
    } else if has_provider("dnf") {
        steps.push(PlannedStep {
            provider: "dnf".into(),
            label: "Sistem paketleri (dnf upgrade)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("dnf", "/usr/bin/dnf"), "upgrade".into(), "-y".into()],
            needs_root: true,
        });
    } else if has_provider("apt") {
        steps.push(PlannedStep {
            provider: "apt".into(),
            label: "Sistem paketleri (apt-get dist-upgrade)".into(),
            argv: vec![
                priv_cmd.clone(),
                resolve_sys_bin("apt-get", "/usr/bin/apt-get"),
                "dist-upgrade".into(),
                "-y".into(),
                "-o".into(),
                "Dpkg::Options::=--force-confdef".into(),
                "-o".into(),
                "Dpkg::Options::=--force-confold".into(),
            ],
            needs_root: true,
        });
    } else if has_provider("zypper") {
        let sub = if is_opensuse_rolling() { "dup" } else { "update" };
        steps.push(PlannedStep {
            provider: "zypper".into(),
            label: format!("Sistem paketleri (zypper {sub})"),
            argv: vec![
                priv_cmd.clone(),
                resolve_sys_bin("zypper", "/usr/bin/zypper"),
                "--non-interactive".into(),
                sub.into(),
            ],
            needs_root: true,
        });
    } else if has_provider("xbps") {
        steps.push(PlannedStep {
            provider: "xbps".into(),
            label: "Sistem paketleri (xbps-install -Suy)".into(),
            argv: vec![priv_cmd.clone(), resolve_sys_bin("xbps-install", "/usr/bin/xbps-install"), "-Suy".into()],
            needs_root: true,
        });
    } else if has_provider("apk") {
        let apk_bin = resolve_sys_bin("apk", "/sbin/apk");
        steps.push(PlannedStep {
            provider: "apk".into(),
            label: "Sistem paketleri (apk upgrade)".into(),
            argv: vec![priv_cmd.clone(), apk_bin, "upgrade".into()],
            needs_root: true,
        });
    } else if has_provider("nixos") {
        steps.push(PlannedStep {
            provider: "nixos".into(),
            label: "NixOS sistem nesli (nixos-rebuild switch --upgrade)".into(),
            argv: vec![
                priv_cmd.clone(),
                resolve_sys_bin("nixos-rebuild", "/run/current-system/sw/bin/nixos-rebuild"),
                "switch".into(),
                "--upgrade".into(),
            ],
            needs_root: true,
        });
    }

    // 2. AUR Helpers (runs unprivileged for makepkg, uses graphical Polkit `--sudo <pkexec>` for install)
    if has_provider("paru") {
        if let Some(bin) = find_user_tool("paru") {
            steps.push(PlannedStep {
                provider: "paru".into(),
                label: "AUR paketleri (paru -Sua)".into(),
                argv: vec![
                    bin.display().to_string(),
                    "-Sua".into(),
                    "--noconfirm".into(),
                    "--skipreview".into(),
                    "--nopgpfetch".into(),
                    "--sudo".into(),
                    priv_cmd.clone(),
                ],
                needs_root: false,
            });
        }
    } else if has_provider("yay") {
        if let Some(bin) = find_user_tool("yay") {
            steps.push(PlannedStep {
                provider: "yay".into(),
                label: "AUR paketleri (yay -Sua)".into(),
                argv: vec![
                    bin.display().to_string(),
                    "-Sua".into(),
                    "--noconfirm".into(),
                    "--answerdiff".into(),
                    "None".into(),
                    "--answerclean".into(),
                    "None".into(),
                    "--sudo".into(),
                    priv_cmd.clone(),
                ],
                needs_root: false,
            });
        }
    } else if has_provider("pikaur") {
        if let Some(bin) = find_user_tool("pikaur") {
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
            });
        }
    }

    // 3. Flatpak (built-in Polkit for `--system`, passwordless for `--user`, respects exact selected refs)
    let flatpak_items: Vec<&&UpdateItem> = active.iter().filter(|i| i.provider == "flatpak").collect();
    if !flatpak_items.is_empty() {
        if let Some(bin) = find_user_tool("flatpak") {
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
                steps.push(PlannedStep {
                    provider: "flatpak".into(),
                    label: format!("Flatpak sistem paketleri ({})", system_refs.len()),
                    argv,
                    needs_root: false,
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
                steps.push(PlannedStep {
                    provider: "flatpak".into(),
                    label: format!("Flatpak kullanıcı paketleri ({})", user_refs.len()),
                    argv,
                    needs_root: false,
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
                });
            }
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
            });
        }
    }

    // 5. Hardware Firmware (fwupd — built-in Polkit)
    if has_provider("fwupd") {
        if let Some(bin) = find_user_tool("fwupdmgr") {
            steps.push(PlannedStep {
                provider: "fwupd".into(),
                label: "Donanım Firmware (fwupd)".into(),
                argv: vec![bin.display().to_string(), "update".into(), "-y".into()],
                needs_root: false,
            });
        }
    }

    // 6. Developer & User Toolchains (bun, npm, pnpm, cargo, rustup, uv, pipx, brew, mise)
    let bun_pkgs = selected_names("bun");
    if !bun_pkgs.is_empty() {
        if let Some(bin) = find_user_tool("bun") {
            let mut argv = vec![bin.display().to_string(), "add".into(), "-g".into()];
            for p in &bun_pkgs {
                argv.push(format!("{p}@latest"));
            }
            steps.push(PlannedStep {
                provider: "bun".into(),
                label: format!("Bun global paketleri ({})", bun_pkgs.join(", ")),
                argv,
                needs_root: false,
            });
        }
    }

    let npm_pkgs = selected_names("npm");
    if !npm_pkgs.is_empty() {
        if let Some(bin) = find_user_tool("npm") {
            let mut argv = vec![bin.display().to_string(), "install".into(), "-g".into()];
            for p in &npm_pkgs {
                argv.push(format!("{p}@latest"));
            }
            steps.push(PlannedStep {
                provider: "npm".into(),
                label: format!("Global Node paketleri ({})", npm_pkgs.join(", ")),
                argv,
                needs_root: false,
            });
        }
    }

    let pnpm_pkgs = selected_names("pnpm");
    if !pnpm_pkgs.is_empty() {
        if let Some(bin) = find_user_tool("pnpm") {
            let mut argv = vec![bin.display().to_string(), "add".into(), "-g".into()];
            for p in &pnpm_pkgs {
                argv.push(format!("{p}@latest"));
            }
            steps.push(PlannedStep {
                provider: "pnpm".into(),
                label: format!("pnpm global paketleri ({})", pnpm_pkgs.join(", ")),
                argv,
                needs_root: false,
            });
        }
    }

    let cargo_pkgs = selected_names("cargo");
    if !cargo_pkgs.is_empty() {
        if let Some(bin) = find_user_tool("cargo") {
            let mut argv = vec![bin.display().to_string(), "install".into()];
            argv.extend(cargo_pkgs.clone());
            argv.push("--locked".into());
            steps.push(PlannedStep {
                provider: "cargo".into(),
                label: format!("Cargo ikilileri ({})", cargo_pkgs.join(", ")),
                argv,
                needs_root: false,
            });
        }
    }

    if has_provider("rustup") {
        if let Some(bin) = find_user_tool("rustup") {
            steps.push(PlannedStep {
                provider: "rustup".into(),
                label: "Rust toolchain (rustup update)".into(),
                argv: vec![bin.display().to_string(), "update".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("uv") {
        if let Some(bin) = find_user_tool("uv") {
            steps.push(PlannedStep {
                provider: "uv".into(),
                label: "Python CLI araçları (uv tool upgrade --all)".into(),
                argv: vec![bin.display().to_string(), "tool".into(), "upgrade".into(), "--all".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("pipx") {
        if let Some(bin) = find_user_tool("pipx") {
            steps.push(PlannedStep {
                provider: "pipx".into(),
                label: "pipx uygulamaları (pipx upgrade-all)".into(),
                argv: vec![bin.display().to_string(), "upgrade-all".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("brew") {
        if let Some(bin) = find_user_tool("brew") {
            steps.push(PlannedStep {
                provider: "brew".into(),
                label: "Homebrew paketleri (brew upgrade)".into(),
                argv: vec![bin.display().to_string(), "upgrade".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("mise") {
        if let Some(bin) = find_user_tool("mise") {
            steps.push(PlannedStep {
                provider: "mise".into(),
                label: "mise araçları (mise upgrade)".into(),
                argv: vec![bin.display().to_string(), "upgrade".into(), "--yes".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("deno") {
        if let Some(bin) = find_user_tool("deno") {
            steps.push(PlannedStep {
                provider: "deno".into(),
                label: "Deno çalışma zamanı (deno upgrade)".into(),
                argv: vec![bin.display().to_string(), "upgrade".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("yarn") {
        if let Some(bin) = find_user_tool("yarn") {
            steps.push(PlannedStep {
                provider: "yarn".into(),
                label: "Yarn global paketleri".into(),
                argv: vec![bin.display().to_string(), "global".into(), "upgrade".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("composer") {
        if let Some(bin) = find_user_tool("composer") {
            steps.push(PlannedStep {
                provider: "composer".into(),
                label: "Composer global PHP araçları".into(),
                argv: vec![bin.display().to_string(), "global".into(), "update".into(), "--no-interaction".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("gem") {
        if let Some(bin) = find_user_tool("gem") {
            steps.push(PlannedStep {
                provider: "gem".into(),
                label: "RubyGems kullanıcı araçları".into(),
                argv: vec![bin.display().to_string(), "update".into(), "--user-install".into(), "--no-document".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("nix") {
        if let Some(bin) = find_user_tool("nix") {
            steps.push(PlannedStep {
                provider: "nix".into(),
                label: "Nix kullanıcı profili (nix profile upgrade)".into(),
                argv: vec![bin.display().to_string(), "profile".into(), "upgrade".into(), "--all".into()],
                needs_root: false,
            });
        }
    }

    if has_provider("guix") {
        if let Some(bin) = find_user_tool("guix") {
            steps.push(PlannedStep {
                provider: "guix".into(),
                label: "GNU Guix profili (guix upgrade)".into(),
                argv: vec![bin.display().to_string(), "upgrade".into()],
                needs_root: false,
            });
        }
    }

    // 6b. Google Antigravity CLI (`agy update`); desktop app updates run natively via `crate::antigravity`
    let agy_items = selected_names("antigravity");
    if agy_items.iter().any(|n| n == "antigravity-cli") {
        if let Some(agy_bin) = find_user_tool("agy").or_else(|| find_in_path("agy")) {
            steps.push(PlannedStep {
                provider: "antigravity".into(),
                label: "Google Antigravity CLI (agy update)".into(),
                argv: vec![agy_bin.display().to_string(), "update".into()],
                needs_root: false,
            });
        }
    }

    // 6c. .NET global tools & Widevine CDM
    let dotnet_pkgs = selected_names("dotnet");
    if !dotnet_pkgs.is_empty() {
        if let Some(bin) = find_user_tool("dotnet") {
            let mut argv = vec![bin.display().to_string(), "tool".into(), "update".into(), "-g".into()];
            argv.extend(dotnet_pkgs);
            steps.push(PlannedStep {
                provider: "dotnet".into(),
                label: ".NET global araçları".into(),
                argv,
                needs_root: false,
            });
        }
    }

    if has_provider("widevine") {
        if let Some(bin) = find_user_tool("helium-widevine-update").or_else(|| find_user_tool("widevine-installer")) {
            steps.push(PlannedStep {
                provider: "widevine".into(),
                label: "Widevine CDM bileşeni".into(),
                argv: vec![bin.display().to_string()],
                needs_root: false,
            });
        }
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
                        });
                    }
                }
                crate::themes::ThemeUpdateOp::ArchiveInstall { .. } => {
                    // Executed natively by `theme_updater::apply_theme_archive_update` in `execute_updates_streaming`
                }
            }
        } else if let Some(dir_str) = theme_item.raw_name.strip_prefix("git:") {
            if let Some(git) = find_user_tool("git") {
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
                });
            }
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
    while let Ok((stream_name, bytes)) = rx.recv() {
        let _ = raw_log.append_raw(provider, stream_name, "chunk", &bytes);
        let text = String::from_utf8_lossy(&bytes);
        if combined_text.len() < 128 * 1024 {
            combined_text.push_str(&text);
        }
        on_chunk(provider, &text);
    }

    if let Some(h) = out_handle {
        let _ = h.join();
    }
    if let Some(h) = err_handle {
        let _ = h.join();
    }

    let status = child.wait()?;
    Ok((status, combined_text))
}

/// Executes all planned steps sequentially with:
/// - Pre-update `UpdateCheckpoint` creation,
/// - Stale vs. live package lock handling,
/// - Concurrent 4 KiB streaming,
/// - Automated failure root-cause analysis + bounded safe self-healing retry,
/// - Post-update `/boot` kernel/initramfs verification.
pub fn execute_updates_streaming<F>(
    mode: &str,
    items: &[UpdateItem],
    non_interactive: bool,
    mut on_line: F,
) -> std::io::Result<RunManifest>
where
    F: FnMut(&str, &str),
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
            if let Ok((st, _)) = run_argv_streaming("refit", &rm_argv, false, &mut raw_log, &mut on_line) {
                if st.success() {
                    self_healed_count += 1;
                }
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

    let steps = build_execution_plan(items, non_interactive);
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

    if steps.is_empty() && archive_theme_ops.is_empty() && !run_antigravity_app && gnome_ext_uuids.is_empty() {
        let msg = "[refit] Uygulanacak güncelleme adımı bulunamadı.\n";
        raw_log.append_raw("refit", "info", "empty", msg.as_bytes())?;
        on_line("refit", msg);
        return raw_log.finish(mode, "success", 0, check_reboot_required(), vec![]);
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
    let mut had_error = false;
    let mut succeeded_steps = 0usize;

    let total_units = steps.len() + archive_theme_ops.len() + usize::from(run_antigravity_app) + gnome_ext_uuids.len();

    // 2. Execute each CLI step with live 4 KiB streaming + automated diagnostics & safe self-healing
    for (idx, step) in steps.iter().enumerate() {
        providers_ran.push(step.provider.clone());
        let banner = format!("\n=== [{}/{}] {} ===\n", idx + 1, total_units, step.label);
        raw_log.append_raw(&step.provider, "info", "step_start", banner.as_bytes())?;
        on_line(&step.provider, &banner);

        match run_argv_streaming(&step.provider, &step.argv, true, &mut raw_log, &mut on_line) {
            Ok((status, output)) if status.success() => {
                let _ = output;
                succeeded_steps += 1;
                let ok_msg = format!("\n[{}] Tamamlandı (çıkış: 0)\n", step.provider);
                let _ = raw_log.append_raw(&step.provider, "info", "step_ok", ok_msg.as_bytes());
                on_line(&step.provider, &ok_msg);
            }
            Ok((status, output)) => {
                let priv_cmd = resolve_pkexec_path();
                let finding = analyze_step_failure(&step.provider, status.code(), &output, &priv_cmd);
                let diag_msg = format!(
                    "\n[tanı · {}] {}: {}\n",
                    step.provider, finding.title, finding.explanation
                );
                let _ = raw_log.append_raw(&step.provider, "warn", "diagnostic", diag_msg.as_bytes());
                on_line(&step.provider, &diag_msg);

                let mut recovered = false;
                if finding.auto_fix_argv.is_some() || finding.retry_backoff_ms.is_some() {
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
                        fix_ok = run_argv_streaming(&step.provider, fix_argv, false, &mut raw_log, &mut on_line)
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
                        if let Ok((retry_status, _)) =
                            run_argv_streaming(&step.provider, &step.argv, true, &mut raw_log, &mut on_line)
                        {
                            if retry_status.success() {
                                recovered = true;
                                self_healed_count += 1;
                                succeeded_steps += 1;
                                let ok_msg = format!(
                                    "\n[{}] Otomatik onarım ile başarıyla tamamlandı!\n",
                                    step.provider
                                );
                                let _ = raw_log.append_raw(&step.provider, "info", "self_heal_ok", ok_msg.as_bytes());
                                on_line(&step.provider, &ok_msg);
                            }
                        }
                    }
                }

                diagnostics.push(finding);

                if !recovered {
                    had_error = true;
                    let err_msg = format!(
                        "[{}] Hata ile sonlandı (çıkış: {:?})\n",
                        step.provider,
                        status.code()
                    );
                    let _ = raw_log.append_raw(&step.provider, "error", "step_fail", err_msg.as_bytes());
                    on_line(&step.provider, &err_msg);
                    if step.needs_root {
                        break;
                    }
                }
            }
            Err(e) => {
                had_error = true;
                let err_msg = format!("[{}] Başlatılamadı: {e}\n", step.provider);
                let _ = raw_log.append_raw(&step.provider, "error", "spawn_fail", err_msg.as_bytes());
                on_line(&step.provider, &err_msg);
            }
        }
    }

    // 2b. Execute Native Rust Icon / Cursor / GTK Archive Updates (preserving custom Xcursor sizes + rollback backups!)
    let theme_backups_dir = default_checkpoints_dir().join(format!("themes-{run_id}"));
    for (aidx, op) in archive_theme_ops.iter().enumerate() {
        if let crate::themes::ThemeUpdateOp::ArchiveInstall {
            theme_name,
            target_dir,
            download_url,
            source_repo_url,
            new_version,
            new_commit,
        } = op
        {
            if !providers_ran.iter().any(|p| p == "desktop-themes") {
                providers_ran.push("desktop-themes".into());
            }
            let banner = format!(
                "\n=== [{}/{}] İkon / İmleç / Tema Paketi: {} → {} ===\n",
                steps.len() + aidx + 1,
                total_units,
                theme_name,
                new_version
            );
            let _ = raw_log.append_raw("desktop-themes", "info", "theme_start", banner.as_bytes());
            on_line("desktop-themes", &banner);

            let res = crate::theme_updater::apply_theme_archive_update(
                theme_name,
                Path::new(target_dir),
                download_url,
                source_repo_url,
                new_version,
                new_commit.as_deref(),
                &theme_backups_dir,
                |msg| {
                    let _ = raw_log.append_raw("desktop-themes", "stdout", "theme_step", msg.as_bytes());
                    on_line("desktop-themes", msg);
                },
            );

            match res {
                Ok(()) => {
                    succeeded_steps += 1;
                }
                Err(e) => {
                    had_error = true;
                    let emsg = format!("[desktop-themes] `{theme_name}` güncellenemedi: {e}\n");
                    let _ = raw_log.append_raw("desktop-themes", "error", "theme_fail", emsg.as_bytes());
                    on_line("desktop-themes", &emsg);
                }
            }
        }
    }

    // 2c. Execute Native Rust Google Antigravity 2.0 Desktop App Update (universal Linux, SHA-512 verified, atomic)
    if run_antigravity_app {
        if !providers_ran.iter().any(|p| p == "antigravity") {
            providers_ran.push("antigravity".into());
        }
        let banner = format!(
            "\n=== [{}/{}] Google Antigravity 2.0 Masaüstü Uygulaması ===\n",
            steps.len() + archive_theme_ops.len() + 1,
            total_units
        );
        let _ = raw_log.append_raw("antigravity", "info", "antigravity_start", banner.as_bytes());
        on_line("antigravity", &banner);

        match crate::antigravity::apply_antigravity_app_update(|msg| {
            let _ = raw_log.append_raw("antigravity", "stdout", "antigravity_step", msg.as_bytes());
            on_line("antigravity", msg);
        }) {
            Ok(()) => {
                succeeded_steps += 1;
            }
            Err(e) => {
                had_error = true;
                let emsg = format!("[antigravity] Güncelleme başarısız: {e}\n");
                let _ = raw_log.append_raw("antigravity", "error", "antigravity_fail", emsg.as_bytes());
                on_line("antigravity", &emsg);
            }
        }
    }

    // 2d. Execute GNOME Shell Extension Updates (`extensions.gnome.org` -> `gnome-extensions install --force`)
    if !gnome_ext_uuids.is_empty() {
        if !providers_ran.iter().any(|p| p == "gnome-extensions") {
            providers_ran.push("gnome-extensions".into());
        }
        let curl_bin = find_in_path("curl");
        let ge_bin = find_in_path("gnome-extensions");
        let shell_ver = find_in_path("gnome-shell")
            .and_then(|b| Command::new(b).arg("--version").output().ok())
            .filter(|o| o.status.success())
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .last()
                    .map(|s| s.split('.').next().unwrap_or(s).to_string())
            })
            .unwrap_or_else(|| "49".to_string());

        for uuid in &gnome_ext_uuids {
            let banner = format!("\n=== [GNOME Uzantısı] {uuid} güncelleniyor… ===\n");
            let _ = raw_log.append_raw("gnome-extensions", "info", "ext_start", banner.as_bytes());
            on_line("gnome-extensions", &banner);
            match (curl_bin.as_ref(), ge_bin.as_ref()) {
                (Some(curl), Some(ge)) => {
                    let zip_path = std::env::temp_dir().join(format!("refit-ext-{uuid}-{}.zip", std::process::id()));
                    let dl_url = format!(
                        "https://extensions.gnome.org/download-extension/{uuid}.shell-extension.zip?shell_version={shell_ver}"
                    );
                    let dl_ok = Command::new(curl)
                        .args(["-fSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "20", "-o"])
                        .arg(&zip_path)
                        .arg(&dl_url)
                        .stdin(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    if dl_ok {
                        let inst_ok = Command::new(ge)
                            .args(["install", "--force"])
                            .arg(&zip_path)
                            .stdin(Stdio::null())
                            .status()
                            .is_ok_and(|s| s.success());
                        let _ = fs::remove_file(&zip_path);
                        if inst_ok {
                            succeeded_steps += 1;
                            let ok_msg = format!("[gnome-extensions] {uuid} güncellendi.\n");
                            on_line("gnome-extensions", &ok_msg);
                        } else {
                            had_error = true;
                            on_line("gnome-extensions", &format!("[gnome-extensions] {uuid} kurulumu başarısız.\n"));
                        }
                    } else {
                        let _ = fs::remove_file(&zip_path);
                        had_error = true;
                        on_line("gnome-extensions", &format!("[gnome-extensions] {uuid} indirilemedi.\n"));
                    }
                }
                _ => {
                    had_error = true;
                    on_line("gnome-extensions", "[gnome-extensions] curl veya gnome-extensions bulunamadı.\n");
                }
            }
        }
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

    let final_status = if !had_error {
        "success"
    } else if succeeded_steps > 0 {
        "partial"
    } else {
        "failed"
    };

    let reboot = check_reboot_required();
    let mut manifest = raw_log.finish(mode, final_status, items.len(), reboot, providers_ran)?;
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
}
