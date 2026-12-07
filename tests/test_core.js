// SPDX-License-Identifier: GPL-3.0-or-later
// GJS Unit Test Suite for Refit Core Logic (`gjs -m tests/test_core.js`)

import { resolveDisplayName, diffVersions } from '../extension/lib/naming.js';
import {
    buildNotificationKey,
    classifyUrgency,
    evaluateNotification,
    resolveNotificationUrgency,
} from '../extension/lib/urgency.js';
import { evaluateBootGate } from '../extension/lib/bootGate.js';
import {
    parsePacmanLike,
    parseAptUpgradable,
    parseDnf5Json,
    parseDnfCheckUpgrade,
    parseZypperXml,
    parseFlatpakInstalled,
    parseFlatpakUpdates,
    parseHumanSizeBytes,
    parseSnapdJson,
    parseNodeOutdatedJson,
    parseBrewOutdatedJson,
    parseRustupCheck,
    parseXbpsUpdates,
    parseApkUpdates,
    parseDnf4CheckUpgrade,
    parseMiseOutdatedJson,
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
assertEq(buildNotificationKey({ shouldNotify: true, reason: 'threshold', total: 12, hardwareCount: 0 }, 'high'), 'threshold:12:0:high', 'notification dedup key includes urgency');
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

// --- 5. Multi-Distro Parsers ---
assertEq(parsePacmanLike('linux-cachyos 6.18.2-1 -> 6.18.4-1\nmesa 26.2.1-1 -> 26.2.2-1\n').length, 2, 'pacman parser');
assertEq(parseAptUpgradable('Listing...\nfirefox/noble-updates 145.0-1 amd64 [upgradable from: 144.0-1]\n')[0].rawName, 'firefox', 'apt parser');
assertEq(parseDnf5Json('[{"name":"kernel-core","installed_version":"6.18.1","evr":"6.18.4"}]')[0].newVersion, '6.18.4', 'dnf5 parser');
assertEq(parseZypperXml('<update edition="26.2" name="Mesa" edition-old="26.1"/>')[0].rawName, 'Mesa', 'zypper xml attr-order independent');
assertEq(
    parseZypperXml('<to-upgrade>\n<solvable type="package" edition="6.18.4" name="kernel-default" edition-old="6.18.2"/>\n</to-upgrade>')[0].rawName,
    'kernel-default',
    'zypper tumbleweed dup solvable parser'
);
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
assertEq(
    parseDnfCheckUpgrade('python3.12.x86_64 3.12.8-1.fc42 updates\nObsoleting Packages\nold.x86_64 1.0 updates\n', 'dnf5').length,
    1,
    'dnf5 dotted pkg & obsoleting cutoff'
);
assertEq(parseSnapdJson('{"result":[{"name":"code","version":"1.99","download-size":90000}]}')[0].downloadBytes, 90000, 'snapd json parser');
assertEq(parseNodeOutdatedJson('{"typescript":{"current":"5.7.0","latest":"5.8.0"}}', 'npm')[0].rawName, 'typescript', 'npm parser');
assertEq(
    parseNodeOutdatedJson('{"@google/gemini-cli":{"current":"0.71.1","latest":"0.72.1","location":"/home/mo4tal/.npm-global/lib/node_modules/@google/gemini-cli"}}', 'npm').length,
    1,
    'npm user-prefix package not hidden when location is user home'
);
assertEq(parseNodeOutdatedJson('{"error":{"code":"ENOTFOUND","summary":"network down"}}', 'npm').length, 0, 'npm error json ignored');
assertEq(parseBrewOutdatedJson('{"formulae":[{"name":"ripgrep","installed_versions":["14.1"],"current_version":"14.2"}]}')[0].rawName, 'ripgrep', 'brew parser');
assertEq(parseRustupCheck('stable-x86_64-unknown-linux-gnu - Update available : 1.90.0 -> 1.91.0\n')[0].newVersion, '1.91.0', 'rustup parser');
assertEq(parseXbpsUpdates('firefox-145.0_1 update x86_64 https://repo\n')[0].rawName, 'firefox', 'xbps parser');
assertEq(parseApkUpdates('busybox-1.37.0-r2 x86_64 {busybox} [upgradable from: busybox-1.37.0-r1]\n')[0].rawName, 'busybox', 'apk parser');
assertEq(parseDnf4CheckUpgrade('kernel-core.x86_64 6.18.4-200.fc41 updates\n')[0].rawName, 'kernel-core', 'dnf4 parser');
assertEq(parseMiseOutdatedJson('{"node":{"current":"22.10.0","latest":"22.11.0"}}')[0].rawName, 'node', 'mise parser');

print(`Refit core tests: ${passed} passed, ${failed} failed`);
if (failed > 0)
    imports.system.exit(1);
