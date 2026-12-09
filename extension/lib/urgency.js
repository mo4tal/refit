// SPDX-License-Identifier: GPL-3.0-or-later
// Hardware/Kernel Urgency Classifier & Single Clean Notification Policy Engine

const BUILTIN_HARDWARE_PATTERNS = [
    'linux',
    'linux-cachyos*',
    'linux-zen*',
    'linux-lts*',
    'linux-hardened*',
    'linux-image-*',
    'kernel-core',
    'kernel-default',
    'kernel-longterm',
    'amd-ucode',
    'intel-ucode',
    'linux-firmware*',
    'sof-firmware',
    'nvidia*',
    'mesa*',
    'vulkan-*',
];

/**
 * Matches a package name against a simple glob pattern (* wildcard).
 * @param {string} name
 * @param {string} pattern
 * @returns {boolean}
 */
export function globMatch(name, pattern) {
    const escaped = pattern.replace(/[.+?^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*');
    return new RegExp(`^${escaped}$`, 'i').test(name);
}

/**
 * Classifies an update item's urgency level.
 *
 * @param {object} item
 * @param {string[]} [hardwarePatterns]
 * @returns {'critical_hardware'|'critical_kernel'|'security_high'|'standard'}
 */
export function classifyUrgency(item, hardwarePatterns = BUILTIN_HARDWARE_PATTERNS) {
    if (item.provider === 'fwupd' || item.category === 'firmware')
        return 'critical_hardware';

    const raw = (item.rawName ?? '').toLowerCase();
    const patterns = hardwarePatterns && hardwarePatterns.length > 0
        ? hardwarePatterns
        : BUILTIN_HARDWARE_PATTERNS;

    for (const pat of patterns) {
        if (globMatch(raw, pat)) {
            if (/^(linux($|-cachyos|-zen|-lts|-hardened|-image)|kernel-)/i.test(raw))
                return 'critical_kernel';
            return 'critical_hardware';
        }
    }

    if (Array.isArray(item.advisories) && item.advisories.length > 0)
        return 'security_high';

    return 'standard';
}

/**
 * Evaluates whether a single consolidated notification should be shown.
 * All providers (OS, Flatpak, Snap, developer tools, assets) are evaluated in ONE unified pool.
 *
 * @param {object[]} items
 * @param {object} policy
 * @param {number} [policy.minThreshold=5]
 * @param {boolean} [policy.alwaysNotifyHardware=true]
 * @param {boolean} [policy.alwaysNotifySecurity=true]
 * @returns {{ shouldNotify: boolean, reason: 'hardware'|'security'|'threshold'|'below_threshold'|'empty', total: number, hardwareCount: number, securityCount: number, totalBytes: number }}
 */
export function evaluateNotification(items, policy = {}) {
    const {
        minThreshold = 5,
        alwaysNotifyHardware = true,
        alwaysNotifySecurity = true,
    } = policy;

    const actionable = (items ?? []).filter(i => !i.held);
    const total = actionable.length;
    let hardwareCount = 0;
    let securityCount = 0;
    let totalBytes = 0;

    for (const item of actionable) {
        if (item.urgency === 'critical_hardware' || item.urgency === 'critical_kernel')
            hardwareCount++;
        else if (item.urgency === 'security_high')
            securityCount++;
        if (Number.isFinite(item.downloadBytes) && item.downloadBytes > 0)
            totalBytes += item.downloadBytes;
    }

    if (total === 0) {
        return { shouldNotify: false, reason: 'empty', total: 0, hardwareCount: 0, securityCount: 0, totalBytes: 0 };
    }

    if (alwaysNotifyHardware && hardwareCount > 0) {
        return { shouldNotify: true, reason: 'hardware', total, hardwareCount, securityCount, totalBytes };
    }

    if (alwaysNotifySecurity && securityCount > 0) {
        return { shouldNotify: true, reason: 'security', total, hardwareCount, securityCount, totalBytes };
    }

    if (total >= minThreshold) {
        return { shouldNotify: true, reason: 'threshold', total, hardwareCount, securityCount, totalBytes };
    }

    return { shouldNotify: false, reason: 'below_threshold', total, hardwareCount, securityCount, totalBytes };
}

/**
 * Maps Refit's `notification-urgency` setting (`low` | `normal` | `high`) to
 * GNOME Shell's `MessageTray.Urgency` enum.
 *
 * In GNOME Shell 46–51 (`ui/messageTray.js`), `Urgency.HIGH` is an unused
 * legacy enum member that behaves identically to `Urgency.NORMAL` (it auto-hides
 * after the standard timeout and never auto-expands). Only `Urgency.CRITICAL`
 * produces a persistent, auto-expanded banner.
 *
 * @param {string} setting
 * @param {{ LOW: number, NORMAL: number, HIGH?: number, CRITICAL?: number }} urgencyEnum
 * @returns {number}
 */
export function resolveNotificationUrgency(setting, urgencyEnum) {
    const normalized = String(setting ?? 'normal').trim().toLowerCase();
    if (normalized === 'low')
        return urgencyEnum.LOW;
    if (normalized === 'high' || normalized === 'critical')
        return urgencyEnum.CRITICAL ?? urgencyEnum.HIGH ?? urgencyEnum.NORMAL;
    return urgencyEnum.NORMAL;
}

/**
 * Builds the deduplication key for an update-available notification.
 *
 * @param {object} verdict
 * @param {string} [urgencySetting='normal']
 * @returns {string}
 */
export function buildNotificationKey(verdict, urgencySetting = 'normal') {
    if (!verdict?.shouldNotify)
        return '';
    const urg = String(urgencySetting || 'normal').trim().toLowerCase() || 'normal';
    return `${verdict.reason}:${verdict.total}:${verdict.hardwareCount}:${verdict.securityCount ?? 0}:${urg}`;
}

/**
 * Formats an honest post-update notification from `UpdateFinished` + `GetLastRunManifest`.
 *
 * @param {object} info
 * @param {object|null} manifest
 * @param {boolean} rebootRequired
 * @param {(s: string) => string} [_]
 * @returns {{ title: string, body: string, askCleanup: boolean, offerOpenRefit: boolean, offerReboot: boolean }}
 */
export function formatFinishedNotification(info, manifest, rebootRequired, _ = s => s) {
    const status = info?.status ?? 'failed';
    const diagTitle = manifest?.diagnostics?.[0]?.title || '';
    const updatedCount = Number(manifest?.updated_count ?? 0);
    const failedCount = Number(manifest?.failed_count ?? 0);

    switch (status) {
    case 'already_up_to_date':
        return {
            title: _('Already up to date'),
            body: _('All packages were already up to date.'),
            askCleanup: false,
            offerOpenRefit: false,
            offerReboot: false,
        };
    case 'success':
        return {
            title: _('Updates completed'),
            body: rebootRequired
                ? _('A restart is required to finish applying updates.')
                : _('All selected updates finished cleanly.'),
            askCleanup: true,
            offerOpenRefit: false,
            offerReboot: Boolean(rebootRequired),
        };
    case 'partial': {
        const counts = `${updatedCount} ${_('updated')}, ${failedCount} ${_('failed')}`;
        return {
            title: _('Updates partially completed'),
            body: diagTitle
                ? `${counts} · ${diagTitle}`
                : `${counts} · ${_('Open Refit to inspect the diagnostic report.')}`,
            askCleanup: false,
            offerOpenRefit: true,
            offerReboot: Boolean(rebootRequired),
        };
    }
    case 'blocked_lock':
        return {
            title: _('Another package manager is running'),
            body: diagTitle || _('Open Refit to inspect the diagnostic report.'),
            askCleanup: false,
            offerOpenRefit: true,
            offerReboot: false,
        };
    case 'cancelled':
        return {
            title: _('Update cancelled'),
            body: diagTitle || _('Open Refit to inspect the diagnostic report.'),
            askCleanup: false,
            offerOpenRefit: true,
            offerReboot: false,
        };
    default:
        return {
            title: _('Update failed'),
            body: diagTitle || _('Open Refit to inspect the diagnostic report.'),
            askCleanup: false,
            offerOpenRefit: true,
            offerReboot: false,
        };
    }
}
