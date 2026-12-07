// SPDX-License-Identifier: GPL-3.0-or-later
// Multi-Distro & Multi-Ecosystem Standalone Providers (Pure GJS, zero `sh -c`)

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { runCommand } from './subprocess.js';
import { classifyUrgency } from './urgency.js';
import { diffVersions } from './naming.js';
import { yieldToMainLoop } from './metadata.js';

// ---------------------------------------------------------------------------
// Pure, unit-testable parsers for all major package managers
// ---------------------------------------------------------------------------

/** Parses `checkupdates` or `paru -Qua` / `yay -Qua` output: `pkg old -> new`. */
export function parsePacmanLike(stdout, provider = 'pacman') {
    const items = [];
    for (const rawLine of (stdout ?? '').split('\n')) {
        const line = rawLine.trim();
        if (!line)
            continue;
        const match = line.match(/^(\S+)\s+(\S+)\s+->\s+(\S+)/);
        if (!match)
            continue;
        items.push({
            id: `${provider}:${match[1]}`,
            provider,
            category: 'system',
            rawName: match[1],
            currentVersion: match[2],
            newVersion: match[3],
            selectable: provider !== 'pacman',
        });
    }
    return items;
}

/** Parses `apt list --upgradable` output, skipping listing header and phased holds. */
export function parseAptUpgradable(stdout) {
    const items = [];
    for (const rawLine of (stdout ?? '').split('\n')) {
        const line = rawLine.trim();
        if (!line || line.startsWith('Listing'))
            continue;
        // e.g. firefox/noble-updates 145.0-0ubuntu1 amd64 [upgradable from: 144.0-0ubuntu1]
        const match = line.match(/^([^/\s]+)\/\S+\s+(\S+)\s+\S+\s+\[upgradable from:\s+([^\]]+)\]/);
        if (!match)
            continue;
        items.push({
            id: `apt:${match[1]}`,
            provider: 'apt',
            category: 'system',
            rawName: match[1],
            currentVersion: match[3].trim(),
            newVersion: match[2].trim(),
            selectable: true,
        });
    }
    return items;
}

/** Parses `dnf5 check-upgrade --json` output (array or object). */
export function parseDnf5Json(stdout) {
    try {
        const data = JSON.parse(stdout);
        const list = Array.isArray(data) ? data : (data.upgrades ?? data.packages ?? []);
        return list.filter(p => p && p.name).map(p => ({
            id: `dnf5:${p.name}`,
            provider: 'dnf5',
            category: 'system',
            rawName: p.name,
            currentVersion: p.installed_version ?? p.current_version ?? '',
            newVersion: p.evr ?? p.version ?? p.new_version ?? '',
            selectable: true,
        }));
    } catch {
        return [];
    }
}

function extractXmlAttr(tag, key) {
    const m = tag.match(new RegExp(`\\b${key}="([^"]*)"`));
    return m ? m[1] : null;
}

/** Parses `zypper --xmlout list-updates` (`<update ...>`) AND `zypper --xmlout dup --dry-run` (`<solvable ...>`) regardless of attribute order. */
export function parseZypperXml(stdout) {
    const items = [];
    const seen = new Set();
    let inToUpgrade = false;

    for (const rawLine of (stdout ?? '').split('\n')) {
        const line = rawLine.trim();
        if (line.includes('<to-upgrade>'))
            inToUpgrade = true;
        if (line.includes('</to-upgrade>'))
            inToUpgrade = false;

        const isUpdate = line.startsWith('<update ');
        const isSolvable = line.startsWith('<solvable ')
            && (inToUpgrade
                || extractXmlAttr(line, 'edition-old') !== null
                || extractXmlAttr(line, 'status') === 'upgraded')
            && (extractXmlAttr(line, 'type') ?? 'package') === 'package';

        if (!isUpdate && !isSolvable)
            continue;

        const name = extractXmlAttr(line, 'name');
        const newVer = extractXmlAttr(line, 'edition');
        if (!name || !newVer || seen.has(name))
            continue;
        seen.add(name);

        items.push({
            id: `zypper:${name}`,
            provider: 'zypper',
            category: 'system',
            rawName: name,
            summary: extractXmlAttr(line, 'summary') ?? '',
            currentVersion: extractXmlAttr(line, 'edition-old') ?? '',
            newVersion: newVer,
            selectable: false,
        });
    }
    return items;
}

/** Parses human-readable Flatpak sizes (`131.3\u00a0MB`, `15,7 MB`, `282.8 kB`, `1.2 GiB`) to bytes. */
export function parseHumanSizeBytes(raw) {
    const clean = String(raw ?? '').replace(/\u00a0/g, ' ').replace(',', '.').trim();
    if (!clean)
        return 0;
    const m = clean.match(/^(\d+(?:\.\d+)?)\s*([a-zA-Z]+)?/);
    if (!m)
        return 0;
    const val = Number(m[1]);
    if (!Number.isFinite(val) || val < 0)
        return 0;
    const unit = (m[2] ?? 'b').toLowerCase();
    const mult = {
        b: 1,
        byte: 1,
        bytes: 1,
        kb: 1000,
        kib: 1024,
        mb: 1000 * 1000,
        mib: 1024 * 1024,
        gb: 1000 * 1000 * 1000,
        gib: 1024 * 1024 * 1024,
        tb: 1000 * 1000 * 1000 * 1000,
        tib: 1024 * 1024 * 1024 * 1024,
    }[unit] ?? 1;
    return Math.round(val * mult);
}

function stripFlatpakRefKind(refStr) {
    if (refStr.startsWith('app/'))
        return refStr.slice(4);
    if (refStr.startsWith('runtime/'))
        return refStr.slice(8);
    return refStr;
}

function normalizeFlatpakScope(raw) {
    return String(raw ?? '').trim().toLowerCase().startsWith('user') ? 'user' : 'system';
}

/** Parses `flatpak list --columns=application:f,version:f,branch:f,active:f,installation:f,ref:f`. */
export function parseFlatpakInstalled(stdout) {
    const map = new Map();
    for (const rawLine of (stdout ?? '').split('\n')) {
        if (!rawLine.trim())
            continue;
        const cols = rawLine.split('\t');
        if (cols.length < 5)
            continue;
        const appId = cols[0].trim();
        const low = appId.toLowerCase();
        if (!appId || low === 'application id' || low === 'application')
            continue;
        const version = cols[1].trim();
        const branch = cols[2].trim();
        const active = cols[3].trim();
        const scope = normalizeFlatpakScope(cols[4]);
        const shortRef = cols[5]?.trim() ? stripFlatpakRefKind(cols[5].trim()) : `${appId}/${branch}`;
        map.set(`${scope}\0${shortRef}`, { version, active });
        if (!map.has(`${scope}\0${appId}/${branch}`))
            map.set(`${scope}\0${appId}/${branch}`, { version, active });
    }
    return map;
}

/**
 * Parses `flatpak remote-ls --<scope> --updates --columns=application:f,name:f,version:f,branch:f,commit:f,ref:f,download-size:f,origin:f`
 * (and also stays compatible with legacy 4-column TSV test fixtures).
 */
export function parseFlatpakUpdates(stdout, scope = 'system', installedMap = null) {
    const normScope = normalizeFlatpakScope(scope);
    const items = [];
    for (const rawLine of (stdout ?? '').split('\n')) {
        if (!rawLine.trim())
            continue;
        const cols = rawLine.split('\t');
        const appId = (cols[0] ?? '').trim();
        const low = appId.toLowerCase();
        if (!appId || low === 'application id' || low === 'application')
            continue;

        let displayName = '';
        let remoteVer = '';
        let branch = '';
        let remoteCommit = '';
        let fullRef = '';
        let downloadBytes = 0;
        let origin = '';
        let rowScope = normScope;

        if (cols.length >= 6) {
            displayName = (cols[1] ?? '').trim();
            remoteVer = (cols[2] ?? '').trim();
            branch = (cols[3] ?? '').trim();
            remoteCommit = (cols[4] ?? '').trim();
            fullRef = (cols[5] ?? '').trim();
            downloadBytes = parseHumanSizeBytes(cols[6] ?? '');
            origin = (cols[7] ?? '').trim();
        } else {
            remoteVer = (cols[1] ?? '').trim();
            branch = (cols[2] ?? '').trim();
            rowScope = cols[3] ? normalizeFlatpakScope(cols[3]) : normScope;
        }

        const isRuntime = fullRef.startsWith('runtime/');
        const shortRef = fullRef
            ? stripFlatpakRefKind(fullRef)
            : (branch ? `${appId}/${branch}` : appId);

        const inst = installedMap?.get(`${rowScope}\0${shortRef}`)
            ?? installedMap?.get(`${rowScope}\0${appId}/${branch}`)
            ?? { version: '', active: '' };

        const oldHash = inst.active.slice(0, 8);
        const newHash = remoteCommit.slice(0, 8);

        let currentVersion;
        let newVersion;
        if (remoteVer) {
            if (inst.version && inst.version !== remoteVer) {
                currentVersion = inst.version;
                newVersion = remoteVer;
            } else if (inst.version && inst.version === remoteVer && newHash && oldHash !== newHash) {
                currentVersion = oldHash ? `${inst.version} (${oldHash})` : inst.version;
                newVersion = `${remoteVer} (${newHash})`;
            } else {
                currentVersion = inst.version || branch || 'installed';
                newVersion = remoteVer;
            }
        } else {
            const base = branch || 'installed';
            currentVersion = oldHash ? `${base} (${oldHash})` : base;
            newVersion = newHash ? `${base} (${newHash})` : 'latest';
        }

        const summary = isRuntime
            ? (origin ? `Flatpak runtime · ${origin} (${rowScope} · ${branch})` : `Flatpak runtime (${rowScope} · ${branch})`)
            : (origin ? `Flatpak app · ${origin} (${rowScope})` : `Flatpak app (${rowScope})`);

        items.push({
            id: `flatpak:${rowScope}:${shortRef}`,
            provider: 'flatpak',
            category: 'application',
            subGroup: isRuntime ? 'flatpak-runtime' : rowScope,
            rawName: appId,
            appStreamName: displayName || null,
            summary,
            currentVersion,
            newVersion,
            downloadBytes,
            selectable: true,
        });
    }
    return items;
}

/** Parses snapd `/v2/find?select=refresh` HTTP JSON response body. */
export function parseSnapdJson(bodyText) {
    try {
        const payload = JSON.parse(bodyText);
        const results = Array.isArray(payload.result) ? payload.result : [];
        return results.map(s => ({
            id: `snap:${s.name}`,
            provider: 'snap',
            category: 'application',
            rawName: s.name,
            summary: s.summary || '',
            description: s.title || s.description || '',
            currentVersion: s.installed_version || '',
            newVersion: s.version || '',
            downloadBytes: Number(s['download-size']) || 0,
            selectable: true,
        }));
    } catch {
        return [];
    }
}

/** Parses `npm -g outdated --json` or `pnpm -g outdated --json`. */
export function parseNodeOutdatedJson(stdout, provider = 'npm') {
    try {
        const obj = JSON.parse(stdout || '{}');
        if (!obj || typeof obj !== 'object')
            return [];
        // npm prints {"error": {"code": "ENOTFOUND", ...}} on network failures
        if (!Array.isArray(obj) && obj.error && typeof obj.error === 'object' && ('code' in obj.error || 'summary' in obj.error))
            return [];
        if (Array.isArray(obj)) {
            return obj.filter(p => p && p.name && (p.latest || p.wanted)).map(p => ({
                id: `${provider}:${p.name}`,
                provider,
                category: 'developer',
                subGroup: 'node',
                rawName: p.name,
                currentVersion: p.current ?? '',
                newVersion: p.latest ?? p.wanted ?? '',
                selectable: true,
            }));
        }
        return Object.entries(obj)
            .filter(([name, info]) => {
                if (!info || typeof info !== 'object' || !(info.latest || info.wanted))
                    return false;
                if (provider === 'npm') {
                    const loc = String(info.location ?? '').trim();
                    if (loc) {
                        if (loc.startsWith('/usr/lib/') || loc.startsWith('/lib/'))
                            return false;
                    } else if (GLib.file_test(`/usr/lib/node_modules/${name}/package.json`, GLib.FileTest.IS_REGULAR)) {
                        return false;
                    }
                }
                return true;
            })
            .map(([name, info]) => ({
                id: `${provider}:${name}`,
                provider,
                category: 'developer',
                subGroup: 'node',
                rawName: name,
                currentVersion: info.current ?? '',
                newVersion: info.latest ?? info.wanted ?? '',
                selectable: true,
            }));
    } catch {
        return [];
    }
}

/** Parses `brew outdated --json=v2`. */
export function parseBrewOutdatedJson(stdout) {
    try {
        const obj = JSON.parse(stdout || '{}');
        const items = [];
        for (const f of obj.formulae ?? []) {
            items.push({
                id: `brew:${f.name}`,
                provider: 'brew',
                category: 'developer',
                subGroup: 'cross_pm',
                rawName: f.name,
                currentVersion: (f.installed_versions ?? [])[0] ?? '',
                newVersion: f.current_version ?? '',
                selectable: true,
            });
        }
        for (const c of obj.casks ?? []) {
            items.push({
                id: `brew-cask:${c.name}`,
                provider: 'brew',
                category: 'application',
                rawName: c.name,
                currentVersion: c.installed_versions ?? '',
                newVersion: c.current_version ?? '',
                selectable: true,
            });
        }
        return items;
    } catch {
        return [];
    }
}

/** Parses `rustup check` output for toolchains with available updates. */
export function parseRustupCheck(stdout) {
    const items = [];
    for (const line of (stdout ?? '').split('\n')) {
        const m = line.match(/^(\S+)\s+-\s+Update available\s+:\s+(\S+)\s+->\s+(\S+)/);
        if (!m)
            continue;
        items.push({
            id: `rustup:${m[1]}`,
            provider: 'rustup',
            category: 'developer',
            subGroup: 'rust',
            rawName: `rustup-${m[1]}`,
            summary: `Rust toolchain (${m[1]})`,
            currentVersion: m[2],
            newVersion: m[3],
            selectable: true,
        });
    }
    return items;
}

/** Parses `xbps-install -Mun` (Void) or `apk list -u` (Alpine). */
export function parseXbpsUpdates(stdout) {
    const items = [];
    for (const line of (stdout ?? '').split('\n')) {
        const m = line.trim().match(/^(\S+)-([^-\s]+)\s+update\s+/);
        if (!m)
            continue;
        items.push({
            id: `xbps:${m[1]}`,
            provider: 'xbps',
            category: 'system',
            rawName: m[1],
            currentVersion: '',
            newVersion: m[2],
            selectable: false,
        });
    }
    return items;
}

// ---------------------------------------------------------------------------
// Native D-Bus & Unix Socket Queries (Zero Subprocess)
// ---------------------------------------------------------------------------

/**
 * Queries org.freedesktop.fwupd over System D-Bus for hardware/firmware updates.
 * @returns {Promise<object[]>}
 */
async function queryFwupd() {
    try {
        const bus = Gio.DBus.system;
        const [devices] = await new Promise((resolve, reject) => {
            bus.call(
                'org.freedesktop.fwupd',
                '/',
                'org.freedesktop.fwupd',
                'GetDevices',
                null,
                new GLib.VariantType('(aa{sv})'),
                Gio.DBusCallFlags.NO_AUTO_START,
                3000,
                null,
                (conn, res) => {
                    try {
                        resolve(conn.call_finish(res).deepUnpack());
                    } catch (e) {
                        reject(e);
                    }
                }
            );
        });

        const updates = [];
        for (const dev of devices) {
            const devId = dev.DeviceId?.deepUnpack?.();
            const devName = dev.Name?.deepUnpack?.() ?? 'Firmware Device';
            const curVer = dev.Version?.deepUnpack?.() ?? '';
            if (!devId)
                continue;

            try {
                const [releases] = await new Promise((resolve, reject) => {
                    bus.call(
                        'org.freedesktop.fwupd',
                        '/',
                        'org.freedesktop.fwupd',
                        'GetUpgrades',
                        new GLib.Variant('(s)', [devId]),
                        new GLib.VariantType('(aa{sv})'),
                        Gio.DBusCallFlags.NO_AUTO_START,
                        3000,
                        null,
                        (conn, res) => {
                            try {
                                resolve(conn.call_finish(res).deepUnpack());
                            } catch (e) {
                                reject(e);
                            }
                        }
                    );
                });

                if (releases.length > 0) {
                    const rel = releases[0];
                    updates.push({
                        id: `fwupd:${devId}`,
                        provider: 'fwupd',
                        category: 'firmware',
                        rawName: devName,
                        displayName: devName,
                        summary: rel.Summary?.deepUnpack?.() ?? 'Hardware firmware update',
                        currentVersion: curVer,
                        newVersion: rel.Version?.deepUnpack?.() ?? '',
                        downloadBytes: Number(rel.Size?.deepUnpack?.() ?? 0),
                        iconName: 'computer-symbolic',
                        requiresReboot: true,
                        selectable: true,
                    });
                }
            } catch {
                // Device has no upgrades (fwupd returns NothingToDo error)
            }
        }
        return updates;
    } catch {
        return [];
    }
}

/** Parses `apk list -u` (Alpine / postmarketOS): `pkg-2.0-r0 x86_64 {origin} [upgradable from: pkg-1.9-r0]`. */
export function parseApkUpdates(stdout) {
    const items = [];
    for (const rawLine of (stdout ?? '').split('\n')) {
        const m = rawLine.trim().match(/^(\S+?)-(\d\S*)\s+\S+\s+.*\[upgradable from:\s+\S+?-(\d[^\]]*)\]/);
        if (!m)
            continue;
        items.push({
            id: `apk:${m[1]}`,
            provider: 'apk',
            category: 'system',
            rawName: m[1],
            currentVersion: m[3],
            newVersion: m[2],
            selectable: false,
        });
    }
    return items;
}

/** Parses `dnf5 -q check-upgrade` and `dnf -q check-upgrade` tabular output across all architectures. */
export function parseDnfCheckUpgrade(stdout, provider = 'dnf') {
    const items = [];
    for (const rawLine of (stdout ?? '').split('\n')) {
        const line = rawLine.trim();
        if (!line || line.startsWith('Last metadata') || line.startsWith('Updating and loading') || line.startsWith('Repositories loaded'))
            continue;
        if (line.startsWith('Obsoleting Packages') || line.startsWith('Security:'))
            break;
        const m = line.match(/^(\S+)\.(?:x86_64|aarch64|noarch|i686|armv7hl|ppc64le|s390x|riscv64|x86_64_v[234])\s+(\S+)\s+\S+/);
        if (!m)
            continue;
        items.push({
            id: `${provider}:${m[1]}`,
            provider,
            category: 'system',
            rawName: m[1],
            currentVersion: '',
            newVersion: m[2],
            selectable: true,
        });
    }
    return items;
}

/** Parses `dnf4 check-upgrade` plain tabular output. */
export function parseDnf4CheckUpgrade(stdout) {
    return parseDnfCheckUpgrade(stdout, 'dnf');
}

/** Parses `mise outdated --json`. */
export function parseMiseOutdatedJson(stdout) {
    try {
        const obj = JSON.parse(stdout || '{}');
        return Object.entries(obj)
            .filter(([, v]) => v && typeof v === 'object' && v.latest)
            .map(([name, info]) => ({
                id: `mise:${name}`,
                provider: 'mise',
                category: 'developer',
                subGroup: 'cross_pm',
                rawName: name,
                currentVersion: info.current ?? '',
                newVersion: info.latest ?? '',
                selectable: true,
            }));
    } catch {
        return [];
    }
}

function isOpenSuseRolling() {
    try {
        const [ok, bytes] = GLib.file_get_contents('/etc/os-release');
        if (!ok)
            return false;
        const text = new TextDecoder().decode(bytes).toLowerCase();
        return text.includes('tumbleweed') || text.includes('slowroll');
    } catch {
        return false;
    }
}

/**
 * Queries snapd directly over `/run/snapd.socket` asynchronously (ZERO main-thread blocking).
 * @param {Gio.Cancellable} cancellable
 * @returns {Promise<object[]>}
 */
async function querySnapdSocket(cancellable) {
    if (!GLib.file_test('/run/snapd.socket', GLib.FileTest.EXISTS))
        return [];

    try {
        const client = new Gio.SocketClient();
        client.set_timeout(5);
        const addr = Gio.UnixSocketAddress.new('/run/snapd.socket');
        const conn = await new Promise((resolve, reject) => {
            client.connect_async(addr, cancellable, (c, res) => {
                try {
                    resolve(c.connect_finish(res));
                } catch (e) {
                    reject(e);
                }
            });
        });

        try {
            const reqBytes = new TextEncoder().encode(
                'GET /v2/find?select=refresh HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n'
            );
            const out = conn.get_output_stream();
            await new Promise((resolve, reject) => {
                out.write_bytes_async(new GLib.Bytes(reqBytes), GLib.PRIORITY_LOW, cancellable, (s, res) => {
                    try {
                        s.write_bytes_finish(res);
                        resolve();
                    } catch (e) {
                        reject(e);
                    }
                });
            });

            const input = conn.get_input_stream();
            const chunks = [];
            while (!cancellable?.is_cancelled()) {
                const bytes = await new Promise((resolve, reject) => {
                    input.read_bytes_async(8192, GLib.PRIORITY_LOW, cancellable, (s, res) => {
                        try {
                            resolve(s.read_bytes_finish(res));
                        } catch (e) {
                            reject(e);
                        }
                    });
                });
                if (!bytes || bytes.get_size() === 0)
                    break;
                chunks.push(new TextDecoder().decode(bytes.get_data()));
            }
            const raw = chunks.join('');
            const bodyStart = raw.indexOf('\r\n\r\n');
            if (bodyStart === -1)
                return [];
            return parseSnapdJson(raw.slice(bodyStart + 4));
        } finally {
            conn.close_async(GLib.PRIORITY_LOW, null, () => {});
        }
    } catch {
        return [];
    }
}

// ---------------------------------------------------------------------------
// Unified Standalone Scanner (Bounded Concurrency + Deduplication)
// ---------------------------------------------------------------------------

/**
 * Detects installed providers and runs a low-priority parallel read-only scan.
 *
 * @param {Gio.Settings} settings
 * @param {import('./metadata.js').MetadataResolver} metadataResolver
 * @param {Gio.Cancellable} cancellable
 * @returns {Promise<{ items: object[], errors: string[], detectedProviders: string[] }>}
 */
export async function scanStandalone(settings, metadataResolver, cancellable) {
    const tasks = [];
    const detectedProviders = [];
    const errors = [];

    const has = cmd => Boolean(GLib.find_program_in_path(cmd));

    // 1. Primary OS Provider (with strict deduplication — only ONE OS provider active)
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
        } else if (has('rpm-ostree')) {
            detectedProviders.push('rpm-ostree');
            tasks.push(async () => {
                const res = await runCommand(['rpm-ostree', 'upgrade', '--check'], { cancellable, timeoutMs: 45000 });
                if (res.status !== 0 && res.status !== 77)
                    throw new Error(`rpm-ostree: ${res.stderr.trim() || `exit ${res.status}`}`);
                return res.stdout.includes('AvailableUpdate') ? [{
                    id: 'rpm-ostree:system-image',
                    provider: 'rpm-ostree',
                    category: 'system',
                    rawName: 'ostree-system-image',
                    summary: 'Immutable OS image update ready',
                    currentVersion: 'current',
                    newVersion: 'available',
                    requiresReboot: true,
                    selectable: false,
                }] : [];
            });
        } else if (has('dnf5')) {
            detectedProviders.push('dnf5');
            tasks.push(async () => {
                const res = await runCommand(['dnf5', '-q', 'check-upgrade'], { cancellable, timeoutMs: 45000 });
                if (res.status !== 0 && res.status !== 100)
                    throw new Error(`dnf5: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseDnfCheckUpgrade(res.stdout, 'dnf5');
            });
        } else if (has('dnf')) {
            detectedProviders.push('dnf');
            tasks.push(async () => {
                const res = await runCommand(['dnf', '-q', 'check-upgrade'], { cancellable, timeoutMs: 45000 });
                if (res.status !== 0 && res.status !== 100)
                    throw new Error(`dnf: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseDnfCheckUpgrade(res.stdout, 'dnf');
            });
        } else if (has('apt')) {
            detectedProviders.push('apt');
            tasks.push(async () => {
                const res = await runCommand(['apt', 'list', '--upgradable'], { cancellable, timeoutMs: 30000 });
                if (res.status !== 0)
                    throw new Error(`apt: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseAptUpgradable(res.stdout);
            });
        } else if (has('zypper')) {
            detectedProviders.push('zypper');
            tasks.push(async () => {
                const args = isOpenSuseRolling()
                    ? ['zypper', '--non-interactive', '--xmlout', 'dup', '--dry-run']
                    : ['zypper', '--non-interactive', '--xmlout', 'list-updates'];
                const res = await runCommand(args, { cancellable, timeoutMs: 45000 });
                if (res.status !== 0 && res.status !== 100)
                    throw new Error(`zypper: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseZypperXml(res.stdout);
            });
        } else if (has('xbps-install')) {
            detectedProviders.push('xbps');
            tasks.push(async () => {
                const res = await runCommand(['xbps-install', '-Mun'], { cancellable, timeoutMs: 30000 });
                if (res.status !== 0)
                    throw new Error(`xbps: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseXbpsUpdates(res.stdout);
            });
        } else if (has('apk')) {
            detectedProviders.push('apk');
            tasks.push(async () => {
                const res = await runCommand(['apk', 'list', '-u'], { cancellable, timeoutMs: 25000 });
                if (res.status !== 0)
                    throw new Error(`apk: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseApkUpdates(res.stdout);
            });
        }
    }

    // 2. AUR (Arch family)
    if (settings.get_boolean('enable-aur')) {
        const aurHelper = has('paru') ? 'paru' : (has('yay') ? 'yay' : (has('pikaur') ? 'pikaur' : null));
        if (aurHelper) {
            detectedProviders.push(aurHelper);
            tasks.push(async () => {
                const res = await runCommand([aurHelper, '-Qua'], { cancellable, timeoutMs: 30000 });
                if (res.status !== 0 && !(res.status === 1 && !res.stderr.trim()))
                    throw new Error(`${aurHelper}: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parsePacmanLike(res.stdout, aurHelper);
            });
        }
    }

    // 3. Hardware Firmware (fwupd D-Bus)
    if (settings.get_boolean('enable-firmware')) {
        detectedProviders.push('fwupd');
        tasks.push(() => queryFwupd());
    }

    // 4. Flatpak (both `--system` and `--user` scopes + `flatpak list` cross-reference)
    if (settings.get_boolean('enable-flatpak') && has('flatpak')) {
        detectedProviders.push('flatpak');
        tasks.push(async () => {
            let installedMap = new Map();
            try {
                const listRes = await runCommand(
                    ['flatpak', 'list', '--columns=application:f,version:f,branch:f,active:f,installation:f,ref:f'],
                    { cancellable, timeoutMs: 15000 }
                );
                if (listRes.ok)
                    installedMap = parseFlatpakInstalled(listRes.stdout);
            } catch {
                // Best-effort installed version map
            }

            const combined = [];
            const seenIds = new Set();
            const hardErrors = [];
            const isBenign = err => /no remote refs|no remotes|no remote configured|not configured/i.test(err);

            for (const [scope, scopeFlag] of [['system', '--system'], ['user', '--user']]) {
                const res = await runCommand(
                    [
                        'flatpak',
                        'remote-ls',
                        scopeFlag,
                        '--updates',
                        '--columns=application:f,name:f,version:f,branch:f,commit:f,ref:f,download-size:f,origin:f',
                    ],
                    { cancellable, timeoutMs: 30000 }
                );
                if (res.ok) {
                    for (const item of parseFlatpakUpdates(res.stdout, scope, installedMap)) {
                        if (!seenIds.has(item.id)) {
                            seenIds.add(item.id);
                            combined.push(item);
                        }
                    }
                } else if (!isBenign(res.stderr)) {
                    hardErrors.push(`flatpak(${scope}): ${res.stderr.trim() || `exit ${res.status}`}`);
                }
            }

            if (combined.length === 0 && hardErrors.length > 0)
                throw new Error(hardErrors.join('; '));
            return combined;
        });
    }

    // 5. Snap (Async Unix Socket)
    if (settings.get_boolean('enable-snap') && GLib.file_test('/run/snapd.socket', GLib.FileTest.EXISTS)) {
        detectedProviders.push('snap');
        tasks.push(() => querySnapdSocket(cancellable));
    }

    // 6. Developer Tools (Node/pnpm/Brew/Rust/Mise)
    if (settings.get_boolean('enable-dev-tools')) {
        if (has('rustup')) {
            detectedProviders.push('rustup');
            tasks.push(async () => {
                const res = await runCommand(['rustup', 'check'], { cancellable, timeoutMs: 25000 });
                if (!res.ok)
                    throw new Error(`rustup: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseRustupCheck(res.stdout);
            });
        }
        if (has('brew')) {
            detectedProviders.push('brew');
            tasks.push(async () => {
                const res = await runCommand(['brew', 'outdated', '--json=v2'], { cancellable, timeoutMs: 30000 });
                if (!res.ok)
                    throw new Error(`brew: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseBrewOutdatedJson(res.stdout);
            });
        }
        if (has('npm')) {
            detectedProviders.push('npm');
            tasks.push(async () => {
                const res = await runCommand(['npm', '-g', 'outdated', '--json', '--long'], { cancellable, timeoutMs: 25000 });
                if (res.status !== 0 && res.status !== 1)
                    throw new Error(`npm: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseNodeOutdatedJson(res.stdout, 'npm');
            });
        }
        if (has('pnpm')) {
            detectedProviders.push('pnpm');
            tasks.push(async () => {
                const res = await runCommand(['pnpm', '-g', 'outdated', '--json'], { cancellable, timeoutMs: 25000 });
                if (res.status !== 0 && res.status !== 1)
                    throw new Error(`pnpm: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseNodeOutdatedJson(res.stdout, 'pnpm');
            });
        }
        if (has('mise')) {
            detectedProviders.push('mise');
            tasks.push(async () => {
                const res = await runCommand(['mise', 'outdated', '--json'], { cancellable, timeoutMs: 25000 });
                if (!res.ok)
                    throw new Error(`mise: ${res.stderr.trim() || `exit ${res.status}`}`);
                return parseMiseOutdatedJson(res.stdout);
            });
        }
    }

    // Gentle bounded concurrency (configurable via GSettings) to keep CPU/IO spikes near zero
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

    // Sort: hardware/kernel first, then security, then alphabetically by displayName
    const rank = u => (u === 'critical_hardware' ? 0 : u === 'critical_kernel' ? 1 : u === 'security_high' ? 2 : 3);
    enriched.sort((a, b) => rank(a.urgency) - rank(b.urgency) || a.displayName.localeCompare(b.displayName));

    return { items: enriched, errors, detectedProviders };
}
