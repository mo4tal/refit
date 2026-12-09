// SPDX-License-Identifier: GPL-3.0-or-later
// GJS Unit Test Suite for Refit Core Logic (`gjs -m tests/test_core.js`)

import GLib from 'gi://GLib';

import { resolveDisplayName, diffVersions } from '../extension/lib/naming.js';
import {
    buildNotificationKey,
    classifyUrgency,
    evaluateNotification,
    formatFinishedNotification,
    resolveNotificationUrgency,
} from '../extension/lib/urgency.js';
import { resolveTerminalFlag } from '../extension/lib/updater.js';
import { evaluateBootGate } from '../extension/lib/bootGate.js';
import {
    parsePacmanLike,
    parseFlatpakInstalled,
    parseFlatpakUpdates,
    parseHumanSizeBytes,
} from '../extension/lib/providers.js';

let passed = 0;
let failed = 0;

function assertEq(actual, expected, label) {
    const a = JSON.stringify(actual);
    const e = JSON.stringify(expected);
    if (a === e) {
        passed++;
    } else {
        failed++;
        print(`FAIL [${label}]: expected ${e}, got ${a}`);
    }
}

// --- 1. Authoritative Naming Engine ---
assertEq(resolveDisplayName({ rawName: 'arch-update' }).displayName, 'Arch Update', 'fallback hyphen titlecase');
assertEq(resolveDisplayName({ rawName: 'yt-dlp' }).displayName, 'yt-dlp', 'exact brand override');
assertEq(resolveDisplayName({ rawName: 'lib32-mesa' }).displayName, 'Mesa (32-bit)', 'lib32 + dictionary');
assertEq(resolveDisplayName({ rawName: 'linux-cachyos-headers' }).displayName, 'Linux CachyOS (Headers)', 'headers + brand');
assertEq(resolveDisplayName({ rawName: 'ttf-jetbrains-mono-nerd' }).displayName, 'JetBrains Mono Nerd (Font)', 'font prefix');
assertEq(resolveDisplayName({ rawName: 'org.gnome.Loupe', appStreamName: 'Görsel Görüntüleyici' }).displayName, 'Görsel Görüntüleyici', 'appstream tier 1');
assertEq(resolveDisplayName({ rawName: 'obs-studio', desktopName: 'OBS Studio' }).displayName, 'OBS Studio', 'desktop tier 2');

// Apostrophe fidelity: preserves authentic apostrophe from description, NEVER invents one when absent
assertEq(
    resolveDisplayName({ rawName: 'johns-toolbox', summary: "John's Toolbox — fast utilities" }),
    { displayName: "John's Toolbox", source: 'description_match' },
    'authentic apostrophe preserved'
);
assertEq(
    resolveDisplayName({ rawName: 'johns-toolbox', summary: 'Johns Toolbox manager for Linux' }),
    { displayName: 'Johns Toolbox', source: 'description_match' },
    'non-apostrophe name NOT corrupted'
);
assertEq(
    resolveDisplayName({ rawName: 'johns-toolbox' }),
    { displayName: 'Johns Toolbox', source: 'fallback' },
    'fallback never invents apostrophe'
);
assertEq(
    resolveDisplayName({ rawName: 'arch-update', userOverrides: { 'arch-update': 'Cachy Updater' } }),
    { displayName: 'Cachy Updater', source: 'user_override' },
    'user override wins'
);

// --- 2. Semantic Version Diff ---
assertEq(diffVersions('1.24.3-1', '2.0.0-1').bump, 'major', 'major bump');
assertEq(diffVersions('1.24.3-1', '1.25.0-1').bump, 'minor', 'minor bump');
assertEq(diffVersions('6.18.2-1', '6.18.4-1').bump, 'patch', 'patch bump');
assertEq(diffVersions('6.18.2-1', '6.18.2-2').bump, 'rebuild', 'pkgrel rebuild');
assertEq(diffVersions('6.18.2-1', '6.18.4-1').commonPrefix, '6.18.', 'visual diff prefix');

// --- 3. Urgency & Single Clean Notification Policy ---
assertEq(classifyUrgency({ provider: 'fwupd', rawName: 'UEFI Firmware' }), 'critical_hardware', 'fwupd critical');
assertEq(classifyUrgency({ provider: 'pacman', rawName: 'linux-cachyos' }), 'critical_kernel', 'kernel critical');
assertEq(classifyUrgency({ provider: 'pacman', rawName: 'nvidia-open-dkms' }), 'critical_hardware', 'nvidia hardware');
assertEq(classifyUrgency({ provider: 'pacman', rawName: 'firefox' }), 'standard', 'normal app');

const fourNormal = [1, 2, 3, 4].map(n => ({ id: `p:${n}`, urgency: 'standard', held: false, downloadBytes: 1024 }));
assertEq(evaluateNotification(fourNormal, { minThreshold: 5 }).shouldNotify, false, '4 normal updates stay silent');

const fiveNormal = [...fourNormal, { id: 'p:5', urgency: 'standard', held: false, downloadBytes: 2048 }];
assertEq(evaluateNotification(fiveNormal, { minThreshold: 5 }).shouldNotify, true, '5 normal updates notify');

const oneHardware = [{ id: 'fwupd:1', urgency: 'critical_hardware', held: false, downloadBytes: 4096 }];
assertEq(evaluateNotification(oneHardware, { minThreshold: 5, alwaysNotifyHardware: true }).reason, 'hardware', '1 hardware update bypasses threshold');

const heldOnly = [1, 2, 3, 4, 5, 6].map(n => ({ id: `h:${n}`, urgency: 'standard', held: true }));
assertEq(evaluateNotification(heldOnly, { minThreshold: 5 }).shouldNotify, false, 'held items ignored');

const gnomeUrgency = { LOW: 0, NORMAL: 1, HIGH: 2, CRITICAL: 3 };
assertEq(resolveNotificationUrgency('low', gnomeUrgency), gnomeUrgency.LOW, 'low maps to silent tray urgency');
assertEq(resolveNotificationUrgency('normal', gnomeUrgency), gnomeUrgency.NORMAL, 'normal maps to standard banner urgency');
assertEq(resolveNotificationUrgency('high', gnomeUrgency), gnomeUrgency.CRITICAL, 'high maps to GNOME CRITICAL for persistent expanded banner');
assertEq(resolveNotificationUrgency('critical', gnomeUrgency), gnomeUrgency.CRITICAL, 'critical maps to CRITICAL');
assertEq(resolveNotificationUrgency('', gnomeUrgency), gnomeUrgency.NORMAL, 'empty urgency falls back to NORMAL');
assertEq(resolveNotificationUrgency('unknown', gnomeUrgency), gnomeUrgency.NORMAL, 'unknown urgency falls back to NORMAL');
assertEq(resolveNotificationUrgency('high', { LOW: 0, NORMAL: 1, HIGH: 2 }), 2, 'high falls back to HIGH if CRITICAL absent');
assertEq(buildNotificationKey({ shouldNotify: true, reason: 'threshold', total: 12, hardwareCount: 0, securityCount: 2 }, 'high'), 'threshold:12:0:2:high', 'notification dedup key includes urgency and securityCount');
assertEq(buildNotificationKey({ shouldNotify: false, reason: 'empty', total: 0, hardwareCount: 0 }, 'high'), '', 'non-notifying verdict produces empty key');

// --- 4. Smart Boot Gate ---
const calmEnv = { online: true, metered: false, powerSaver: false, load1m: 0.4, cpuCores: 8, fullscreenActive: false };
const strictPolicy = { skipOnMetered: true, skipOnPowerSaver: true, skipOnFullscreen: true };
assertEq(evaluateBootGate(calmEnv, strictPolicy).ready, true, 'calm desktop passes gate');
assertEq(evaluateBootGate({ ...calmEnv, online: false }, strictPolicy).reason, 'offline', 'offline blocked');
assertEq(evaluateBootGate({ ...calmEnv, metered: true }, strictPolicy).reason, 'metered', 'metered blocked');
assertEq(evaluateBootGate({ ...calmEnv, powerSaver: true }, strictPolicy).reason, 'power_saver', 'power saver blocked');
assertEq(evaluateBootGate({ ...calmEnv, fullscreenActive: true }, strictPolicy).reason, 'fullscreen', 'fullscreen game blocked');
assertEq(evaluateBootGate({ ...calmEnv, load1m: 7.5 }, strictPolicy).reason, 'high_load', 'high CPU load blocked');

// --- 5. Lean Arch/CachyOS Standalone Parsers ---
assertEq(parsePacmanLike('linux-cachyos 6.18.2-1 -> 6.18.4-1\nmesa 26.2.1-1 -> 26.2.2-1\n').length, 2, 'pacman parser');
assertEq(parseHumanSizeBytes('131.3\u00a0MB'), 131300000, 'flatpak nbsp size parser');
assertEq(parseHumanSizeBytes('15,7 MB'), 15700000, 'flatpak comma size parser');
const fpInstalled = parseFlatpakInstalled(
    'dev.vencord.Vesktop\t1.7.0\tstable\t0affde7d8f2b\tsystem\tdev.vencord.Vesktop/x86_64/stable\n'
    + 'moe.kopuz.kopuz\t1.0.1\tstable\t83ade9071e80\tsystem\tmoe.kopuz.kopuz/x86_64/stable\n'
);
const fpParsed = parseFlatpakUpdates(
    'dev.vencord.Vesktop\tVesktop\t1.7.2\tstable\t4deb8aaa0873\tapp/dev.vencord.Vesktop/x86_64/stable\t131.3\u00a0MB\tflathub\n'
    + 'moe.kopuz.kopuz\tKopuz\t1.0.1\tstable\t01f356be17ab\tapp/moe.kopuz.kopuz/x86_64/stable\t74.9\u00a0MB\tflathub\n'
    + 'org.freedesktop.Platform.GL.default\tMesa\t26.2.8\t26.08\t90422795ed84\truntime/org.freedesktop.Platform.GL.default/x86_64/26.08\t150.5\u00a0MB\tflathub\n'
    + 'org.freedesktop.Platform.GL.default\tMesa (Extra)\t26.2.8\t26.08-extra\tb813cff50f1c\truntime/org.freedesktop.Platform.GL.default/x86_64/26.08-extra\t150.6\u00a0MB\tflathub\n',
    'system',
    fpInstalled
);
assertEq(fpParsed.length, 4, 'flatpak 8-column multi-branch parser');
assertEq(fpParsed[0].currentVersion, '1.7.0', 'flatpak installed version cross-ref');
assertEq(fpParsed[0].appStreamName, 'Vesktop', 'flatpak appstream name');
assertEq(fpParsed[0].downloadBytes, 131300000, 'flatpak download bytes');
assertEq(fpParsed[1].newVersion, '1.0.1 (01f356be)', 'flatpak commit-only rebuild diff');
assertEq(fpParsed[2].id !== fpParsed[3].id, true, 'flatpak multi-branch unique ids');
assertEq(parseFlatpakUpdates('org.mozilla.firefox\t145.0\tstable\tsystem\n')[0].rawName, 'org.mozilla.firefox', 'flatpak legacy 4-col parser');

// --- 5b. Shared Rust <-> JS Parity Fixture ---
const [fixtureOk, fixtureBytes] = GLib.file_get_contents('tests/fixtures/parity_cases.json');
assertEq(fixtureOk, true, 'parity fixture loaded');
const parity = JSON.parse(new TextDecoder().decode(fixtureBytes));
for (const c of parity.naming) {
    assertEq(
        resolveDisplayName({
            rawName: c.rawName,
            appStreamName: c.appStreamName,
            desktopName: c.desktopName,
            summary: c.summary,
        }),
        { displayName: c.expectedDisplayName, source: c.expectedSource },
        `parity naming: ${c.rawName}`
    );
}
for (const c of parity.version_diff) {
    assertEq(diffVersions(c.current, c.next).bump, c.expectedBump, `parity diff: ${c.current} -> ${c.next}`);
}
for (const c of parity.urgency) {
    assertEq(classifyUrgency({ provider: c.provider, rawName: c.rawName }), c.expected, `parity urgency: ${c.rawName}`);
}

// --- 6. Honest Post-Update Notifications & Terminal Flag Resolution ---
const failNotif = formatFinishedNotification(
    { status: 'failed' },
    { diagnostics: [{ title: 'Paket dosya çakışması' }] },
    false
);
assertEq(failNotif.title, 'Update failed', 'failed notification title');
assertEq(failNotif.body.includes('Paket dosya çakışması'), true, 'failed notification includes diagnostic title');
assertEq(failNotif.body.includes('up to date'), false, 'failed notification never claims up to date');
assertEq(failNotif.askCleanup, false, 'failed notification skips cleanup prompt');
assertEq(failNotif.offerOpenRefit, true, 'failed notification offers Open Refit');

const partialNotif = formatFinishedNotification(
    { status: 'partial' },
    { updated_count: 3, failed_count: 1, diagnostics: [{ title: 'Pacman failed' }] },
    false
);
assertEq(partialNotif.title, 'Updates partially completed', 'partial notification title');
assertEq(partialNotif.body.includes('3 updated, 1 failed'), true, 'partial notification shows real counts');
assertEq(partialNotif.askCleanup, false, 'partial notification skips cleanup prompt');
assertEq(partialNotif.offerOpenRefit, true, 'partial notification offers Open Refit');

const lockNotif = formatFinishedNotification({ status: 'blocked_lock' }, null, false);
assertEq(lockNotif.title, 'Another package manager is running', 'blocked_lock title');
assertEq(lockNotif.askCleanup, false, 'blocked_lock skips cleanup');
assertEq(lockNotif.offerOpenRefit, true, 'blocked_lock offers Open Refit');

const okNotif = formatFinishedNotification({ status: 'success' }, { updated_count: 5, failed_count: 0 }, false);
assertEq(okNotif.title, 'Updates completed', 'success title');
assertEq(okNotif.askCleanup, true, 'success allows cleanup check');
assertEq(okNotif.offerOpenRefit, false, 'success does not offer Open Refit');

const upToDateNotif = formatFinishedNotification({ status: 'already_up_to_date' }, null, false);
assertEq(upToDateNotif.title, 'Already up to date', 'already_up_to_date title');
assertEq(upToDateNotif.askCleanup, false, 'already_up_to_date skips cleanup');

assertEq(resolveTerminalFlag('/usr/bin/ptyxis'), '--', 'ptyxis flag');
assertEq(resolveTerminalFlag('gnome-terminal'), '--', 'gnome-terminal flag');
assertEq(resolveTerminalFlag('xdg-terminal-exec'), null, 'xdg-terminal-exec flag');
assertEq(resolveTerminalFlag('/usr/bin/alacritty'), '-e', 'alacritty flag');
assertEq(resolveTerminalFlag('foot'), '-e', 'unknown custom terminal defaults to -e');

print(`Refit core tests: ${passed} passed, ${failed} failed`);
if (failed > 0)
    imports.system.exit(1);
