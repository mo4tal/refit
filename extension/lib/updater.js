// SPDX-License-Identifier: GPL-3.0-or-later
// 3-Mode Update Orchestrator (Silent / GUI / Terminal) + Reboot Detection
// EGO-compliant: NEVER invokes `pkexec`, `sudo`, or `sh -c` directly from extension code.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { runCommand } from './subprocess.js';

const TERMINAL_CANDIDATES = [
    { bin: 'xdg-terminal-exec', flag: null },
    { bin: 'ptyxis', flag: '--' },
    { bin: 'kgx', flag: '-e' },
    { bin: 'ghostty', flag: '-e' },
    { bin: 'gnome-terminal', flag: '--' },
    { bin: 'alacritty', flag: '-e' },
    { bin: 'kitty', flag: '--' },
    { bin: 'konsole', flag: '-e' },
];

/**
 * Resolves the execution flag for a terminal emulator binary name or path.
 * @param {string} binName
 * @returns {string|null}
 */
export function resolveTerminalFlag(binName) {
    const base = String(binName ?? '').split('/').pop();
    const match = TERMINAL_CANDIDATES.find(c => c.bin === base);
    return match ? match.flag : '-e';
}

/**
 * Resolves the user's preferred terminal emulator safely.
 * @param {Gio.Settings} settings
 * @returns {{ bin: string, flag: string|null }|null}
 */
export function resolveTerminal(settings) {
    const custom = settings.get_string('terminal-command').trim();
    if (custom) {
        const path = GLib.find_program_in_path(custom);
        if (path)
            return { bin: path, flag: resolveTerminalFlag(path) };
    }

    for (const cand of TERMINAL_CANDIDATES) {
        const path = GLib.find_program_in_path(cand.bin);
        if (path)
            return { bin: path, flag: cand.flag };
    }
    return null;
}

function findCompanionBin(name) {
    const inPath = GLib.find_program_in_path(name);
    if (inPath)
        return inPath;
    const home = GLib.get_home_dir();
    for (const dir of [`${home}/.local/bin`, '/usr/local/bin', '/usr/bin']) {
        const cand = `${dir}/${name}`;
        if (GLib.file_test(cand, GLib.FileTest.IS_EXECUTABLE))
            return cand;
    }
    return null;
}

/**
 * Builds the native distro terminal update argv when `refit-tui` is not installed.
 * Never uses `sh -c`.
 * @returns {string[]|null}
 */
export function resolveNativeTerminalCommand() {
    const tui = findCompanionBin('refit-tui');
    if (tui)
        return [tui];
    const has = cmd => GLib.find_program_in_path(cmd);
    if (has('arch-update'))
        return [has('arch-update')];
    if (has('paru'))
        return [has('paru'), '-Syu', '--removemake'];
    if (has('yay'))
        return [has('yay'), '-Syu', '--removemake'];
    if (has('topgrade'))
        return [has('topgrade')];
    return null;
}

/**
 * Launches the terminal update mode directly from the live desktop session (preserving WAYLAND_DISPLAY).
 * @param {Gio.Settings} settings
 * @param {import('./companion.js').CompanionBridge} companion
 * @returns {Promise<boolean>}
 */
export async function launchTerminalUpdate(settings, companion, onExit = null) {
    const term = resolveTerminal(settings);
    const cmd = resolveNativeTerminalCommand();
    if (term && cmd) {
        const argv = term.flag ? [term.bin, term.flag, ...cmd] : [term.bin, ...cmd];
        try {
            const proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.NONE);
            if (onExit) {
                proc.wait_async(null, (p, res) => {
                    try {
                        p.wait_finish(res);
                    } catch {
                        // Ignore exit error
                    }
                    try {
                        onExit();
                    } catch {
                        // Ignore callback error
                    }
                });
            }
            return true;
        } catch {
            // Fall through to companion D-Bus
        }
    }

    if (companion?.available)
        return companion.openTui('overview');
    return false;
}

/**
 * Launches GUI update mode directly from the desktop session (`~/.local/bin/refit-gui` -> Companion D-Bus -> GNOME Software -> Prefs).
 * @param {import('./companion.js').CompanionBridge} companion
 * @param {() => void} openPrefsFn
 * @param {(() => void)|null} onExit
 * @returns {Promise<boolean>}
 */
export async function launchGuiUpdate(companion, openPrefsFn, onExit = null) {
    const guiBin = findCompanionBin('refit-gui');
    if (guiBin) {
        try {
            const proc = Gio.Subprocess.new([guiBin], Gio.SubprocessFlags.NONE);
            if (onExit) {
                proc.wait_async(null, (p, res) => {
                    try {
                        p.wait_finish(res);
                    } catch {
                        // Ignore exit error
                    }
                    try {
                        onExit();
                    } catch {
                        // Ignore callback error
                    }
                });
            }
            return true;
        } catch {
            // Fall through
        }
    }

    if (companion?.available) {
        try {
            if (await companion.openGui('overview'))
                return true;
        } catch {
            // Fall through
        }
    }

    const gnomeSoftware = GLib.find_program_in_path('gnome-software');
    if (gnomeSoftware) {
        try {
            Gio.Subprocess.new([gnomeSoftware, '--mode=updates'], Gio.SubprocessFlags.NONE);
            return true;
        } catch {
            // Fall through
        }
    }

    openPrefsFn?.();
    return true;
}

/**
 * Executes Silent Background Update:
 * - In Companion Mode: delegates to `refitd` (which uses its own system Polkit policy).
 * - In Standalone Mode: updates Flatpak (built-in Polkit) + fwupd (built-in D-Bus Polkit)
 *   without ever invoking `pkexec` from the extension. If OS packages need a distro
 *   terminal (e.g. Arch without companion), reports `needsTerminal: true`.
 *
 * @param {object[]} items
 * @param {import('./companion.js').CompanionBridge} companion
 * @param {Gio.Cancellable} cancellable
 * @returns {Promise<{ ok: boolean, updated: number, needsTerminal: boolean, rebootRequired: boolean, message: string }>}
 */
export async function runSilentUpdate(items, companion, cancellable) {
    if (companion?.available) {
        const ids = items.filter(i => !i.held).map(i => i.id);
        await companion.startUpdate('silent', ids);
        return {
            ok: true,
            updated: ids.length,
            needsTerminal: false,
            rebootRequired: false,
            message: 'companion_started',
        };
    }

    let updated = 0;
    let hadError = false;
    let needsTerminal = false;
    const flatpakItems = items.filter(i => i.provider === 'flatpak' && !i.held);
    const fwupdItems = items.filter(i => i.provider === 'fwupd' && !i.held);
    const otherInteractiveItems = items.some(
        i => !i.held && i.provider !== 'flatpak' && i.provider !== 'fwupd'
    );

    if (flatpakItems.length > 0 && GLib.find_program_in_path('flatpak')) {
        const anyHeldFlatpak = items.some(i => i.provider === 'flatpak' && i.held);
        const sysItems = flatpakItems.filter(i => i.id?.startsWith('flatpak:system:') || !i.id?.startsWith('flatpak:user:'));
        const usrItems = flatpakItems.filter(i => i.id?.startsWith('flatpak:user:'));
        if (sysItems.length > 0) {
            const argv = ['flatpak', 'update', '--system', '-y', '--noninteractive'];
            if (anyHeldFlatpak)
                argv.push(...sysItems.map(i => i.rawName).filter(Boolean));
            const res = await runCommand(argv, {
                cancellable,
                timeoutMs: 300000,
                lowPriority: false,
            });
            if (res.ok)
                updated += sysItems.length;
            else
                hadError = true;
        }
        if (usrItems.length > 0) {
            const argv = ['flatpak', 'update', '--user', '-y', '--noninteractive'];
            if (anyHeldFlatpak)
                argv.push(...usrItems.map(i => i.rawName).filter(Boolean));
            const res = await runCommand(argv, {
                cancellable,
                timeoutMs: 300000,
                lowPriority: false,
            });
            if (res.ok)
                updated += usrItems.length;
            else
                hadError = true;
        }
    }

    if (fwupdItems.length > 0 && GLib.find_program_in_path('fwupdmgr')) {
        const res = await runCommand(['fwupdmgr', 'update', '-y'], {
            cancellable,
            timeoutMs: 300000,
            lowPriority: false,
        });
        if (res.ok || res.status === 2)
            updated += fwupdItems.length;
        else
            hadError = true;
    }

    if (otherInteractiveItems)
        needsTerminal = true;

    const rebootRequired = checkRebootRequired();
    return {
        ok: !hadError,
        updated,
        needsTerminal,
        rebootRequired,
        message: hadError ? 'failed' : (needsTerminal ? 'os_needs_companion_or_terminal' : 'done'),
    };
}

/**
 * Checks whether a system reboot is pending (Debian/Ubuntu marker or kernel module mismatch).
 * Fast, read-only, zero subprocess.
 * @returns {boolean}
 */
export function checkRebootRequired() {
    if (GLib.file_test('/run/reboot-required', GLib.FileTest.EXISTS)
        || GLib.file_test('/var/run/reboot-required', GLib.FileTest.EXISTS))
        return true;

    try {
        const [ok, bytes] = GLib.file_get_contents('/proc/sys/kernel/osrelease');
        if (ok) {
            const runningKernel = new TextDecoder().decode(bytes).trim();
            if (runningKernel && !GLib.file_test(`/usr/lib/modules/${runningKernel}`, GLib.FileTest.IS_DIR))
                return true;
        }
    } catch {
        // Ignore
    }

    return false;
}
