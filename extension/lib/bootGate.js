// SPDX-License-Identifier: GPL-3.0-or-later
// Smart Boot & Idle Gate — Zero-load startup, network/metered/battery/load/fullscreen aware

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const BACKOFF_SECONDS = [60, 180, 420, 900];

/**
 * Pure preflight predicate (unit-testable without GNOME Shell).
 *
 * @param {object} env
 * @param {boolean} env.online
 * @param {boolean} env.metered
 * @param {boolean} env.powerSaver
 * @param {number} env.load1m
 * @param {number} env.cpuCores
 * @param {boolean} env.fullscreenActive
 * @param {object} policy
 * @returns {{ ready: boolean, reason: string }}
 */
export function evaluateBootGate(env, policy) {
    if (!env.online)
        return { ready: false, reason: 'offline' };
    if (policy.skipOnMetered && env.metered)
        return { ready: false, reason: 'metered' };
    if (policy.skipOnPowerSaver && env.powerSaver)
        return { ready: false, reason: 'power_saver' };
    if (policy.skipOnFullscreen && env.fullscreenActive)
        return { ready: false, reason: 'fullscreen' };

    const factor = (policy.loadThresholdPercent ?? 65) / 100;
    const maxLoad = Math.max(1, (env.cpuCores || 2) * factor);
    if (Number.isFinite(env.load1m) && env.load1m > maxLoad)
        return { ready: false, reason: 'high_load' };

    return { ready: true, reason: 'ok' };
}

/**
 * Reads 1-minute load average from /proc/loadavg safely (non-blocking tiny virtual file).
 * @returns {number}
 */
function readLoad1m() {
    try {
        const [ok, bytes] = GLib.file_get_contents('/proc/loadavg');
        if (!ok)
            return 0;
        const text = new TextDecoder().decode(bytes);
        return Number.parseFloat(text.split(/\s+/)[0]) || 0;
    } catch {
        return 0;
    }
}

export class SmartBootGate {
    /**
     * @param {Gio.Settings} settings
     * @param {() => boolean} isFullscreenFn
     * @param {() => void} onTrigger
     * @param {(nextLabel: string|null, reason: string) => void} [onScheduleChanged]
     */
    constructor(settings, isFullscreenFn, onTrigger, onScheduleChanged = null) {
        this._settings = settings;
        this._isFullscreenFn = isFullscreenFn;
        this._onTrigger = onTrigger;
        this._onScheduleChanged = onScheduleChanged;
        this._timerId = 0;
        this._periodicId = 0;
        this._retryIndex = 0;
        this._destroyed = false;
        this._netMonitor = Gio.NetworkMonitor.get_default();
        this._netSignalId = 0;
    }

    start() {
        const baseDelay = this._settings.get_int('boot-delay-seconds');
        const jitter = Math.floor(Math.random() * 15);
        this._scheduleAttempt(baseDelay + jitter, 'boot');
    }

    reschedule() {
        if (this._destroyed)
            return;
        this._clearTimer();
        this._clearPeriodic();
        this._disconnectNetWait();
        this._retryIndex = 0;
        if (this._settings.get_int('check-interval-minutes') > 0)
            this._schedulePeriodic();
        else
            this._notifyNext(0, 'manual');
    }

    _notifyNext(delaySeconds, reason) {
        if (!this._onScheduleChanged || this._destroyed)
            return;
        if (!delaySeconds || delaySeconds <= 0) {
            this._onScheduleChanged(null, reason);
            return;
        }
        const target = GLib.DateTime.new_now_local().add_seconds(delaySeconds);
        this._onScheduleChanged(target ? target.format('%H:%M') : null, reason);
    }

    _scheduleAttempt(delaySeconds, reason = 'boot') {
        if (this._destroyed)
            return;
        this._clearTimer();
        const clamped = Math.max(5, delaySeconds);
        this._notifyNext(clamped, reason);
        this._timerId = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, clamped, () => {
            this._timerId = 0;
            this._tryTrigger();
            return GLib.SOURCE_REMOVE;
        });
    }

    async _tryTrigger() {
        if (this._destroyed)
            return;

        const powerSaver = await this._isPowerSaverAsync();
        if (this._destroyed)
            return;

        const connectivity = this._netMonitor.get_connectivity();
        const env = {
            online: this._netMonitor.get_network_available() && connectivity !== Gio.NetworkConnectivity.LOCAL,
            metered: this._netMonitor.get_network_metered(),
            powerSaver,
            load1m: readLoad1m(),
            cpuCores: GLib.get_num_processors(),
            fullscreenActive: Boolean(this._isFullscreenFn?.()),
        };

        const policy = {
            skipOnMetered: this._settings.get_boolean('skip-on-metered'),
            skipOnPowerSaver: this._settings.get_boolean('skip-on-power-saver'),
            skipOnFullscreen: this._settings.get_boolean('skip-on-fullscreen'),
            loadThresholdPercent: this._settings.get_int('load-threshold-percent'),
        };

        const verdict = evaluateBootGate(env, policy);
        if (verdict.ready) {
            this._retryIndex = 0;
            this._disconnectNetWait();
            this._onTrigger();
            this._schedulePeriodic();
            return;
        }

        if (verdict.reason === 'offline') {
            this._notifyNext(0, 'offline');
            this._waitForNetwork();
            return;
        }

        const waitSec = BACKOFF_SECONDS[Math.min(this._retryIndex, BACKOFF_SECONDS.length - 1)];
        this._retryIndex++;
        this._scheduleAttempt(waitSec, verdict.reason);
    }

    _waitForNetwork() {
        if (this._netSignalId !== 0 || this._destroyed)
            return;
        this._netSignalId = this._netMonitor.connect('network-changed', (_mon, available) => {
            if (available && !this._destroyed) {
                this._disconnectNetWait();
                this._scheduleAttempt(15, 'reconnect');
            }
        });
    }

    _disconnectNetWait() {
        if (this._netSignalId !== 0) {
            this._netMonitor.disconnect(this._netSignalId);
            this._netSignalId = 0;
        }
    }

    _schedulePeriodic() {
        this._clearPeriodic();
        const intervalMin = this._settings.get_int('check-interval-minutes');
        if (intervalMin <= 0 || this._destroyed) {
            this._notifyNext(0, 'manual');
            return;
        }

        const waitSec = intervalMin * 60;
        this._notifyNext(waitSec, 'periodic');
        this._periodicId = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, waitSec, () => {
            this._periodicId = 0;
            this._tryTrigger();
            return GLib.SOURCE_REMOVE;
        });
    }

    _isPowerSaverAsync() {
        return new Promise(resolve => {
            try {
                Gio.DBus.system.call(
                    'org.freedesktop.UPower.PowerProfiles',
                    '/org/freedesktop/UPower/PowerProfiles',
                    'org.freedesktop.DBus.Properties',
                    'Get',
                    new GLib.Variant('(ss)', ['org.freedesktop.UPower.PowerProfiles', 'ActiveProfile']),
                    null,
                    Gio.DBusCallFlags.NO_AUTO_START,
                    250,
                    null,
                    (conn, res) => {
                        try {
                            const [variant] = conn.call_finish(res).deepUnpack();
                            resolve(variant.deepUnpack() === 'power-saver');
                        } catch {
                            resolve(false);
                        }
                    }
                );
            } catch {
                resolve(false);
            }
        });
    }

    _clearTimer() {
        if (this._timerId !== 0) {
            GLib.Source.remove(this._timerId);
            this._timerId = 0;
        }
    }

    _clearPeriodic() {
        if (this._periodicId !== 0) {
            GLib.Source.remove(this._periodicId);
            this._periodicId = 0;
        }
    }

    /** Synchronous cleanup for GNOME Shell 51+ compliance. */
    destroy() {
        this._destroyed = true;
        this._clearTimer();
        this._clearPeriodic();
        this._disconnectNetWait();
    }
}
