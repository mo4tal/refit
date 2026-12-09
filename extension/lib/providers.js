// SPDX-License-Identifier: GPL-3.0-or-later
// Lean Arch / CachyOS Standalone Multi-Provider Scanner (when `refitd` companion is not running)
// EGO-compliant: strictly read-only, argv-only, bounded concurrency, zero `pkexec`/`sh -c`.

import GLib from 'gi://GLib';

import { yieldToMainLoop } from './metadata.js';
import { diffVersions } from './naming.js';
import { runCommand } from './subprocess.js';
import { classifyUrgency } from './urgency.js';

/**
 * Parses `checkupdates`, `pacman -Qu`, `paru -Qua`, `yay -Qua` output.
 * Format: `pkgName oldVer -> newVer`
 */
export function parsePacmanLike(stdout, provider = 'pacman') {
    const items = [];
    for (const line of (stdout ?? '').split('\n')) {
        const trimmed = line.trim();
        if (!trimmed || trimmed.startsWith('::'))
            continue;
        const m = trimmed.match(/^([^\s]+)\s+([^\s]+)\s+->\s+([^\s]+)$/);
        if (!m)
            continue;
        const [, rawName, currentVersion, newVersion] = m;
        items.push({
            id: `${provider}:${rawName}`,
            provider,
            category: 'system',
            rawName,
            summary: '',
            currentVersion,
            newVersion,
            requiresReboot: false,
            selectable: provider !== 'pacman',
        });
    }
    return items;
}

/**
 * Parses human-readable sizes like `131.3\u00a0MB`, `74,9 MB`, `8.1 kB`, `1.2 GiB` into bytes.
 */
export function parseHumanSizeBytes(raw) {
    if (!raw)
        return 0;
    const normalized = String(raw).replace(/\u00a0/g, ' ').trim();
    const m = normalized.match(/^([\d.,]+)\s*([KMGTP]?i?B)$/i);
    if (!m)
        return 0;
    const num = Number.parseFloat(m[1].replace(',', '.'));
    if (!Number.isFinite(num) || num <= 0)
        return 0;
    const unit = m[2].toUpperCase();
    const mult = unit.startsWith('KI') ? 1024
        : unit.startsWith('K') ? 1000
            : unit.startsWith('MI') ? 1024 ** 2
                : unit.startsWith('M') ? 1000 ** 2
                    : unit.startsWith('GI') ? 1024 ** 3
                        : unit.startsWith('G') ? 1000 ** 3
                            : unit.startsWith('TI') ? 1024 ** 4
                                : unit.startsWith('T') ? 1000 ** 4
                                    : 1;
    return Math.round(num * mult);
}

/**
 * Parses `flatpak list --columns=application,version,branch,commit,installation,ref`.
 * Returns a Map keyed by `scope:appId:branch` -> `{ version, commit }`.
 */
export function parseFlatpakInstalled(stdout) {
    const map = new Map();
    for (const line of (stdout ?? '').split('\n')) {
        const trimmed = line.trim();
        if (!trimmed)
            continue;
        const cols = trimmed.split('\t').map(s => s.trim());
        if (cols.length < 4)
            continue;
        const [appId, version, branch, commit, installation] = cols;
        if (!appId)
            continue;
        const scope = (installation ?? '').toLowerCase().includes('user') ? 'user' : 'system';
        map.set(`${scope}:${appId}:${branch || 'stable'}`, {
            version: version || '',
            commit: commit || '',
        });
    }
    return map;
}

/**
 * Parses `flatpak remote-ls --updates` output:
 * Supports rich 8-column (`application,name,version,branch,commit,ref,download-size,origin`)
 * and legacy 4-column (`application,version,branch,installation`) formats.
 */
export function parseFlatpakUpdates(stdout, scope = 'system', installedMap = null) {
    const items = [];
    const seen = new Set();
    for (const line of (stdout ?? '').split('\n')) {
        const trimmed = line.trim();
        if (!trimmed)
            continue;
        const cols = trimmed.split('\t').map(s => s.trim());
        const appId = cols[0];
        if (!appId || appId.toLowerCase() === 'application id')
            continue;

        if (cols.length >= 6) {
            const [, appStreamName, rawNewVer, branch, newCommit, refStr, dlStr, origin] = cols;
            const br = branch || 'stable';
            const uid = `flatpak:${scope}:${appId}:${br}`;
            if (seen.has(uid))
                continue;
            seen.add(uid);

            const isRuntime = (refStr ?? '').startsWith('runtime/') || appId.includes('.Platform') || appId.includes('.Sdk');
            const inst = installedMap?.get(`${scope}:${appId}:${br}`);
            const curVer = inst?.version || 'installed';
            let newVer = rawNewVer || 'update';
            if (curVer === newVer && newCommit)
                newVer = `${newVer} (${newCommit.slice(0, 8)})`;

            items.push({
                id: uid,
                provider: 'flatpak',
                category: isRuntime ? 'system' : 'application',
                rawName: refStr || appId,
                appStreamName: appStreamName || undefined,
                summary: origin ? `Flathub (${origin}) · ${br}` : `Flatpak (${scope}) · ${br}`,
                currentVersion: curVer,
                newVersion: newVer,
                downloadBytes: parseHumanSizeBytes(dlStr),
                requiresReboot: false,
                selectable: true,
            });
        } else {
            const newVer = cols[1] || 'update';
            const branch = cols[2] || 'stable';
            const effScope = (cols[3] || scope).toLowerCase().includes('user') ? 'user' : 'system';
            const uid = `flatpak:${effScope}:${appId}:${branch}`;
            if (seen.has(uid))
                continue;
            seen.add(uid);

            const inst = installedMap?.get(`${effScope}:${appId}:${branch}`);
            items.push({
                id: uid,
                provider: 'flatpak',
                category: appId.includes('.Platform') || appId.includes('.Sdk') ? 'system' : 'application',
                rawName: appId,
                summary: `Flatpak (${effScope}) · ${branch}`,
                currentVersion: inst?.version || 'installed',
                newVersion: newVer,
                requiresReboot: false,
                selectable: true,
            });
        }
    }
    return items;
}

/**
 * Scans all enabled Arch/CachyOS standalone providers with bounded concurrency.
 */
export async function scanStandalone(settings, metadataResolver, cancellable) {
    const tasks = [];
    const detectedProviders = [];
    const errors = [];

    const has = cmd => Boolean(GLib.find_program_in_path(cmd));

    // 1. Pacman (checkupdates preferred so sync DB is never touched without root)
    if (settings.get_boolean('enable-os-packages')) {
        if (has('checkupdates')) {
            detectedProviders.push('pacman');
            tasks.push(async () => {
                const res = await runCommand(['checkupdates'], { cancellable, timeoutMs: 45000 });
                if (res.status !== 0 && res.status !== 2)
                    throw new Error(`pacman: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parsePacmanLike(res.stdout, 'pacman');
            });
        } else if (has('pacman')) {
            detectedProviders.push('pacman');
            tasks.push(async () => {
                const res = await runCommand(['pacman', '-Qu'], { cancellable, timeoutMs: 25000 });
                if (res.status !== 0 && !(res.status === 1 && !res.stderr.trim()))
                    throw new Error(`pacman: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parsePacmanLike(res.stdout, 'pacman');
            });
        }
    }

    // 2. AUR Helper (paru / yay)
    if (settings.get_boolean('enable-aur')) {
        const aurHelper = has('paru') ? 'paru' : (has('yay') ? 'yay' : null);
        if (aurHelper) {
            detectedProviders.push(aurHelper);
            tasks.push(async () => {
                const res = await runCommand([aurHelper, '-Qua'], { cancellable, timeoutMs: 35000 });
                if (res.status !== 0 && !(res.status === 1 && !res.stderr.trim()))
                    throw new Error(`${aurHelper}: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parsePacmanLike(res.stdout, aurHelper);
            });
        }
    }

    // 3. Flatpak (system + user)
    if (settings.get_boolean('enable-flatpak') && has('flatpak')) {
        detectedProviders.push('flatpak');
        tasks.push(async () => {
            const instRes = await runCommand(
                ['flatpak', 'list', '--columns=application,version,branch,commit,installation,ref'],
                { cancellable, timeoutMs: 15000 }
            );
            const installedMap = instRes.ok ? parseFlatpakInstalled(instRes.stdout) : new Map();
            const cols = '--columns=application,name,version,branch,commit,ref,download-size,origin';
            const [sysRes, usrRes] = await Promise.all([
                runCommand(['flatpak', 'remote-ls', '--updates', '--system', cols], { cancellable, timeoutMs: 30000 }),
                runCommand(['flatpak', 'remote-ls', '--updates', '--user', cols], { cancellable, timeoutMs: 30000 }),
            ]);
            const out = [];
            if (sysRes.ok)
                out.push(...parseFlatpakUpdates(sysRes.stdout, 'system', installedMap));
            if (usrRes.ok)
                out.push(...parseFlatpakUpdates(usrRes.stdout, 'user', installedMap));
            return out;
        });
    }

    // 4. fwupd / LVFS Hardware Firmware
    if (settings.get_boolean('enable-fwupd') && has('fwupdmgr')) {
        detectedProviders.push('fwupd');
        tasks.push(async () => {
            const res = await runCommand(['fwupdmgr', 'get-updates', '--json'], { cancellable, timeoutMs: 30000 });
            if (!res.ok && res.status !== 2)
                throw new Error(`fwupd: ${res.stderr.trim() || `exit ${res.status}`}`);
            if (!res.stdout.trim())
                return [];
            let data;
            try {
                data = JSON.parse(res.stdout);
            } catch {
                return [];
            }
            const out = [];
            for (const dev of data?.Devices ?? []) {
                const rels = dev?.Releases ?? [];
                if (rels.length === 0)
                    continue;
                out.push({
                    id: `fwupd:${dev.DeviceId ?? dev.Name}`,
                    provider: 'fwupd',
                    category: 'firmware',
                    rawName: dev.Name ?? dev.DeviceId ?? 'Firmware',
                    appStreamName: dev.Name ?? 'Firmware',
                    summary: dev.Summary || 'Hardware / UEFI Firmware Update',
                    currentVersion: dev.Version || 'current',
                    newVersion: rels[0]?.Version || 'update',
                    requiresReboot: true,
                    selectable: true,
                });
            }
            return out;
        });
    }

    const rawItems = [];
    const maxConcurrent = Math.max(1, Math.min(4, settings.get_int('max-concurrent-checks') || 2));
    let cursor = 0;

    async function worker() {
        while (cursor < tasks.length && !cancellable.is_cancelled()) {
            const idx = cursor++;
            try {
                const list = await tasks[idx]();
                if (Array.isArray(list))
                    rawItems.push(...list);
            } catch (err) {
                if (!cancellable.is_cancelled())
                    errors.push(String(err.message ?? err));
            }
            await yieldToMainLoop();
        }
    }

    await Promise.all(Array.from({ length: Math.min(maxConcurrent, tasks.length) }, () => worker()));

    const hwPatterns = settings.get_strv('hardware-package-patterns');
    const overridesVariant = settings.get_value('name-overrides');
    const userOverrides = overridesVariant ? overridesVariant.deepUnpack() : {};

    const enriched = [];
    for (let i = 0; i < rawItems.length; i++) {
        if (cancellable.is_cancelled())
            break;
        const item = rawItems[i];
        const urgency = classifyUrgency(item, hwPatterns);
        const vdiff = diffVersions(item.currentVersion, item.newVersion);
        const full = await metadataResolver.enrich({
            ...item,
            urgency,
            versionBump: vdiff.bump,
            versionDiff: vdiff,
        }, userOverrides, cancellable);
        enriched.push(full);
        if (i % 10 === 9)
            await yieldToMainLoop();
    }

    const rank = u => (u === 'critical_hardware' ? 0 : u === 'critical_kernel' ? 1 : u === 'security_high' ? 2 : 3);
    enriched.sort((a, b) => rank(a.urgency) - rank(b.urgency) || a.displayName.localeCompare(b.displayName));

    return { items: enriched, errors, detectedProviders };
}
