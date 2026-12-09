// SPDX-License-Identifier: GPL-3.0-or-later
// Pre-flight system guards: disk space (/ & /boot), battery, package locks, snapshots, reboot, .pacnew

use crate::model::PreflightReport;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const MIN_ROOT_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB
const MIN_BOOT_FREE_BYTES: u64 = 120 * 1024 * 1024; // 120 MiB

const KNOWN_LOCKS: &[(&str, &str)] = &[
    ("/var/lib/pacman/db.lck", "pacman/libalpm"),
];

pub fn disk_space_on(path: &Path) -> Option<(u64, u64)> {
    let cpath = CString::new(path.to_str()?).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let frsize = stat.f_frsize as u64;
    let free = (stat.f_bavail as u64).saturating_mul(frsize);
    let total = (stat.f_blocks as u64).saturating_mul(frsize);
    Some((free, total))
}

pub fn free_bytes_on(path: &Path) -> Option<u64> {
    disk_space_on(path).map(|(free, _)| free)
}

pub fn check_low_battery() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut ac_online = false;
    let mut lowest_bat: Option<u32> = None;

    for entry in entries.flatten() {
        let p = entry.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        match kind.trim() {
            "Mains" | "USB" => {
                if fs::read_to_string(p.join("online")).unwrap_or_default().trim() == "1" {
                    ac_online = true;
                }
            }
            "Battery" => {
                if let Ok(cap) = fs::read_to_string(p.join("capacity"))
                    && let Ok(pct) = cap.trim().parse::<u32>() {
                        lowest_bat = Some(lowest_bat.map_or(pct, |cur| cur.min(pct)));
                    }
            }
            _ => {}
        }
    }

    !ac_online && lowest_bat.is_some_and(|pct| pct < 25)
}

pub fn detect_active_locks() -> Vec<String> {
    KNOWN_LOCKS
        .iter()
        .filter(|(p, _)| Path::new(p).exists())
        .map(|(p, name)| format!("{name} ({p})"))
        .collect()
}

pub fn detect_snapshot_tool() -> Option<String> {
    for tool in ["snapper", "timeshift", "btrfs-assistant"] {
        if find_in_path(tool).is_some() {
            return Some(tool.to_string());
        }
    }
    None
}

pub fn check_reboot_required() -> bool {
    if Path::new("/run/reboot-required").exists() || Path::new("/var/run/reboot-required").exists() {
        return true;
    }
    if let Ok(running) = fs::read_to_string("/proc/sys/kernel/osrelease") {
        let ver = running.trim();
        if !ver.is_empty() && !Path::new("/usr/lib/modules").join(ver).is_dir() {
            return true;
        }
    }
    false
}

pub fn scan_pending_config_files() -> Vec<String> {
    let mut found = Vec::new();
    let mut stack: Vec<(std::path::PathBuf, u8)> = vec![(std::path::PathBuf::from("/etc"), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let p = entry.path();
            if ft.is_dir() && depth < 2 {
                stack.push((p, depth + 1));
                continue;
            }
            let s = entry.file_name();
            let name = s.to_string_lossy();
            if name.ends_with(".pacnew") || name.ends_with(".pacsave") {
                found.push(p.display().to_string());
            }
        }
    }
    found.sort();
    found
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

pub fn find_in_path(bin: &str) -> Option<std::path::PathBuf> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Option<std::path::PathBuf>>>> = OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = map.lock()
        && let Some(hit) = guard.get(bin) {
            return hit.clone();
        }
    let res = std::env::var_os("PATH").and_then(|path_var| {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(bin);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
        None
    });
    if let Ok(mut guard) = map.lock() {
        guard.insert(bin.to_string(), res.clone());
    }
    res
}

/// Resolves `pkexec` across FHS (`/usr/bin/pkexec`, `/bin/pkexec`) and NixOS (`/run/wrappers/bin/pkexec`).
pub fn resolve_pkexec_path() -> String {
    for cand in ["/run/wrappers/bin/pkexec", "/usr/bin/pkexec", "/bin/pkexec"] {
        if Path::new(cand).is_file() {
            return cand.to_string();
        }
    }
    find_in_path("pkexec")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "/usr/bin/pkexec".to_string())
}

/// Resolves a privileged/system binary across NixOS, Alpine (`/sbin`), and standard FHS paths with a safe fallback.
pub fn resolve_sys_bin(bin: &str, fallback: &str) -> String {
    for dir in ["/run/current-system/sw/bin", "/usr/bin", "/usr/sbin", "/sbin", "/bin", "/usr/local/bin"] {
        let cand = Path::new(dir).join(bin);
        if cand.is_file() {
            return cand.display().to_string();
        }
    }
    find_in_path(bin)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| fallback.to_string())
}

/// Resolves user-installed developer/CLI tools across standard `$HOME` toolchain locations + `PATH`.
/// Essential because D-Bus-activated daemons (`refitd`) and desktop sessions often do not inherit
/// shell-rc additions like `~/.bun/bin`, `~/.cargo/bin`, `~/.local/bin`, `~/go/bin`, `~/.deno/bin`, or Homebrew.
pub fn find_user_tool(bin: &str) -> Option<std::path::PathBuf> {
    static USER_TOOL_CACHE: OnceLock<Mutex<HashMap<String, Option<std::path::PathBuf>>>> = OnceLock::new();
    let map = USER_TOOL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = map.lock()
        && let Some(cached) = guard.get(bin) {
            return cached.clone();
        }
    let res = find_user_tool_uncached(bin);
    if let Ok(mut guard) = map.lock() {
        guard.insert(bin.to_string(), res.clone());
    }
    res
}

fn find_user_tool_uncached(bin: &str) -> Option<std::path::PathBuf> {
    if let Some(found) = find_in_path(bin) {
        return Some(found);
    }
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        for rel in [
            ".bun/bin",
            ".cargo/bin",
            ".local/bin",
            ".local/share/pnpm",
            ".local/share/mise/shims",
            ".volta/bin",
            ".asdf/bin",
            ".asdf/shims",
            ".deno/bin",
            ".dotnet/tools",
            ".config/composer/vendor/bin",
            ".guix-profile/bin",
            "miniforge3/bin",
            "miniconda3/bin",
            "go/bin",
        ] {
            let cand = home.join(rel).join(bin);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    for sys_extra in [
        "/home/linuxbrew/.linuxbrew/bin",
        "/nix/var/nix/profiles/default/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/sbin",
        "/run/current-system/sw/bin",
    ] {
        let cand = Path::new(sys_extra).join(bin);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

/// Builds an enriched `PATH` string containing user toolchain directories + existing `PATH`.
pub fn enriched_user_path() -> String {
    static CACHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            let mut dirs: Vec<std::path::PathBuf> = Vec::new();
            if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
                for rel in [
                    ".bun/bin",
                    ".cargo/bin",
                    ".local/bin",
                    ".local/share/pnpm",
                    ".local/share/mise/shims",
                    ".volta/bin",
                    ".asdf/bin",
                    ".asdf/shims",
                    ".deno/bin",
                    ".dotnet/tools",
                    ".config/composer/vendor/bin",
                    ".guix-profile/bin",
                    "miniforge3/bin",
                    "miniconda3/bin",
                    "go/bin",
                ] {
                    let p = home.join(rel);
                    if p.is_dir() {
                        dirs.push(p);
                    }
                }
            }
            for sys_p in ["/home/linuxbrew/.linuxbrew/bin", "/nix/var/nix/profiles/default/bin"] {
                if Path::new(sys_p).is_dir() {
                    dirs.push(std::path::PathBuf::from(sys_p));
                }
            }
            if let Some(existing) = std::env::var_os("PATH") {
                for p in std::env::split_paths(&existing) {
                    if !dirs.contains(&p) {
                        dirs.push(p);
                    }
                }
            }
            std::env::join_paths(dirs)
                .ok()
                .and_then(|s| s.into_string().ok())
                .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_string())
        })
        .clone()
}

/// Runs a read-only external command with a hard wall-clock timeout (`Stdio::null()` stdin, concurrent pipe drain)
/// so hung network/D-Bus/hardware commands can NEVER freeze the scan!
pub fn run_cmd_timeout(
    program: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("PATH", enriched_user_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    let mut child = cmd.spawn()?;
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();

    let out_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(mut r) = out_pipe {
            let _ = r.read_to_end(&mut v);
        }
        v
    });
    let err_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(mut r) = err_pipe {
            let _ = r.read_to_end(&mut v);
        }
        v
    });

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let child_arc = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
    let child_wait_ref = std::sync::Arc::clone(&child_arc);
    std::thread::spawn(move || {
        loop {
            let poll = {
                let mut g = child_wait_ref.lock().unwrap();
                match g.as_mut() {
                    Some(c) => c.try_wait(),
                    None => return,
                }
            };
            match poll {
                Ok(Some(st)) => {
                    let _ = done_tx.send(Ok(st));
                    return;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(5)),
                Err(e) => {
                    let _ = done_tx.send(Err(e));
                    return;
                }
            }
        }
    });

    let status = match done_rx.recv_timeout(timeout) {
        Ok(res) => res?,
        Err(_) => {
            if let Some(mut c) = child_arc.lock().unwrap().take() {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = out_t.join();
            let _ = err_t.join();
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "command timed out"));
        }
    };
    let _ = Instant::now();

    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    Ok(std::process::Output { status, stdout, stderr })
}

pub fn run_preflight() -> PreflightReport {
    let (root_free, root_total) = disk_space_on(Path::new("/")).unwrap_or((u64::MAX, 0));
    let boot_space = if Path::new("/boot").is_dir() {
        disk_space_on(Path::new("/boot"))
    } else {
        None
    };
    let boot_free = boot_space.map(|(f, _)| f);
    let boot_total = boot_space.map(|(_, t)| t);
    let low_battery_warning = check_low_battery();
    let active_locks = detect_active_locks();
    let snapshot_tool = detect_snapshot_tool();
    let reboot_required = check_reboot_required();
    let pending_config_files = scan_pending_config_files();

    let mut warnings = Vec::new();
    let mut ok = true;

    if root_free < MIN_ROOT_FREE_BYTES {
        ok = false;
        warnings.push(format!("Kök diskte (/) boş alan az: {} MiB kaldı", root_free / (1024 * 1024)));
    }
    if let Some(bf) = boot_free
        && bf < MIN_BOOT_FREE_BYTES {
            ok = false;
            warnings.push(format!("Önyükleme (/boot) alanında yer az: {} MiB kaldı", bf / (1024 * 1024)));
        }
    if !active_locks.is_empty() {
        ok = false;
        warnings.push(format!("Başka bir paket yöneticisi çalışıyor: {}", active_locks.join(", ")));
    }
    if low_battery_warning {
        warnings.push("Pil %25 altında ve şarjda değil — donanım/çekirdek güncellemesi öncesi şarja takın".to_string());
    }

    PreflightReport {
        ok,
        root_free_bytes: root_free,
        root_total_bytes: root_total,
        boot_free_bytes: boot_free,
        boot_total_bytes: boot_total,
        low_battery_warning,
        active_locks,
        snapshot_tool,
        reboot_required,
        pending_config_files,
        warnings,
    }
}
