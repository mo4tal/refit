// SPDX-License-Identifier: GPL-3.0-or-later
// Refit GNOME Shell Extension — Main Entry Point (GNOME Shell 46-51, 100% EGO Compliant)

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { Extension, gettext as _ } from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as MessageTray from 'resource:///org/gnome/shell/ui/messageTray.js';

import { SmartBootGate } from './lib/bootGate.js';
import { CompanionBridge } from './lib/companion.js';
import { formatBytes } from './lib/compat.js';
import { MetadataResolver } from './lib/metadata.js';
import { resolveDisplayName } from './lib/naming.js';
import { RefitPanelIndicator, RefitQuickIndicator } from './lib/panel.js';
import { scanStandalone } from './lib/providers.js';
import {
    buildNotificationKey,
    classifyUrgency,
    evaluateNotification,
    formatFinishedNotification,
    resolveNotificationUrgency,
} from './lib/urgency.js';
import {
    checkRebootRequired,
    launchGuiUpdate,
    launchTerminalUpdate,
    runSilentUpdate,
} from './lib/updater.js';

export default class RefitExtension extends Extension {
    enable() {
        this._settings = this.getSettings();
        this._cancellable = new Gio.Cancellable();
        this._metadata = new MetadataResolver();
        this._notifSource = null;
        this._updateNotif = null;
        this._suppressUpdateNotify = false;
        this._inRunCheck = false;
        this._handlingFinished = false;
        this._indicator = null;
        this._lastNotifiedKey = '';

        this._state = {
            items: [],
            errors: [],
            busy: false,
            updating: false,
            hasCheckedOnce: false,
            rebootRequired: checkRebootRequired(),
            companionAvailable: false,
            lastCheckedLabel: '',
            nextCheckLabel: null,
            nextCheckReason: 'boot',
        };

        this._companion = new CompanionBridge({
            onSnapshotUpdated: () => {
                if (this._inRunCheck || this._handlingFinished)
                    return;
                const quiet = Boolean(this._state?.updating) || this._suppressUpdateNotify;
                this._syncFromCompanion(false, { notify: !quiet });
            },
            onFinished: info => {
                this._onCompanionFinished(info).catch(err => {
                    console.error(`[Refit] Finished handler error: ${err?.message ?? err}`);
                });
            },
            onDaemonLost: () => {
                if (!this._state?.updating)
                    return;
                this._state.updating = false;
                this._suppressUpdateNotify = false;
                this._refreshUi();
            },
        });

        this._mountIndicator();

        this._settingsIds = [
            this._settings.connect('changed::indicator-placement', () => this._mountIndicator()),
            this._settings.connect('changed::panel-position', () => this._mountIndicator()),
            this._settings.connect('changed::hide-when-up-to-date', () => this._refreshUi()),
            this._settings.connect('changed::show-count-badge', () => this._refreshUi()),
            this._settings.connect('changed::show-critical-dot', () => this._refreshUi()),
            this._settings.connect('changed::popover-max-items', () => this._refreshUi()),
            this._settings.connect('changed::show-filter-pills', () => this._refreshUi()),
            this._settings.connect('changed::show-next-check-time', () => this._refreshUi()),
            this._settings.connect('changed::notification-urgency', () => this._onNotificationUrgencyChanged()),
            this._settings.connect('changed::min-notification-threshold', () => {
                this._lastNotifiedKey = '';
            }),
            this._settings.connect('changed::always-notify-hardware', () => {
                this._lastNotifiedKey = '';
            }),
            this._settings.connect('changed::always-notify-security', () => {
                this._lastNotifiedKey = '';
            }),
            this._settings.connect('changed::boot-delay-seconds', () => this._bootGate?.reschedule()),
            this._settings.connect('changed::check-interval-minutes', () => this._bootGate?.reschedule()),
            this._settings.connect('changed::skip-on-metered', () => this._bootGate?.reschedule()),
            this._settings.connect('changed::skip-on-power-saver', () => this._bootGate?.reschedule()),
            this._settings.connect('changed::skip-on-fullscreen', () => this._bootGate?.reschedule()),
        ];

        this._bootGate = new SmartBootGate(
            this._settings,
            () => Boolean(global.display.get_focus_window()?.is_fullscreen()),
            () => this._runCheck(false),
            (nextLabel, reason) => {
                if (!this._state)
                    return;
                this._state.nextCheckLabel = nextLabel;
                this._state.nextCheckReason = reason;
                this._refreshUi();
            }
        );
        this._bootGate.start();

        // Non-blocking early probe so UI shows "Full Engine" immediately when Companion is installed
        this._companion.probe().then(avail => {
            if (!this._state || this._cancellable?.is_cancelled())
                return;
            this._state.companionAvailable = avail;
            this._refreshUi();
        }).catch(() => {});
    }

    /** Strictly synchronous cleanup — mandatory for GNOME Shell 51+ and EGO review. */
    disable() {
        if (this._cancellable) {
            this._cancellable.cancel();
            this._cancellable = null;
        }

        if (this._bootGate) {
            this._bootGate.destroy();
            this._bootGate = null;
        }

        if (this._companion) {
            this._companion.destroy();
            this._companion = null;
        }

        if (this._metadata) {
            this._metadata.destroy();
            this._metadata = null;
        }

        if (this._settings && this._settingsIds) {
            for (const id of this._settingsIds)
                this._settings.disconnect(id);
            this._settingsIds = null;
        }
        this._settings = null;

        this._unmountIndicator();

        if (this._notifSource) {
            this._notifSource.destroy();
            this._notifSource = null;
        }
        this._updateNotif = null;
        this._suppressUpdateNotify = false;
        this._inRunCheck = false;

        this._state = null;
    }

    _mountIndicator() {
        this._unmountIndicator();
        const onExternalExit = () => {
            if (!this._state || this._cancellable?.is_cancelled())
                return;
            if (this._companion?.available)
                this._syncFromCompanion(false, { notify: false });
            else
                this._runCheck(true, { notify: false });
        };
        const actions = {
            onSilent: () => this._startSilent(),
            onGui: () => launchGuiUpdate(this._companion, () => this.openPreferences(), onExternalExit),
            onTerminal: () => launchTerminalUpdate(this._settings, this._companion, onExternalExit),
            onRefresh: () => this._runCheck(true),
            onPrefs: () => this.openPreferences(),
            onReboot: () => this._requestReboot(),
        };

        const placement = this._settings.get_string('indicator-placement');
        if (placement === 'quick-settings') {
            this._indicator = new RefitQuickIndicator(this.path, this._settings, actions, _);
            Main.panel.statusArea.quickSettings.addExternalIndicator(this._indicator);
        } else {
            const boxPos = this._settings.get_string('panel-position') || 'right';
            this._indicator = new RefitPanelIndicator(this.path, this._settings, actions, _);
            Main.panel.addToStatusArea(this.uuid, this._indicator, 0, boxPos);
        }
        this._refreshUi();
    }

    _unmountIndicator() {
        if (this._indicator) {
            this._indicator.destroy();
            this._indicator = null;
        }
    }

    _refreshUi() {
        if (this._indicator && this._state)
            this._indicator.updateState(this._state);
    }

    async _runCheck(force, opts = {}) {
        const { notify = true, forceNotify = false } = opts;
        if (!this._state || this._state.busy || this._state.updating)
            return;

        this._state.busy = true;
        this._refreshUi();

        try {
            const hasCompanion = await this._companion.probe();
            if (!this._state || this._cancellable.is_cancelled())
                return;

            this._state.companionAvailable = hasCompanion;

            if (hasCompanion) {
                let syncedOk = false;
                const prevSuppress = this._suppressUpdateNotify;
                if (!notify)
                    this._suppressUpdateNotify = true;
                this._inRunCheck = true;
                try {
                    await this._companion.checkUpdates(force);
                    syncedOk = true;
                } catch (err) {
                    console.warn(`[Refit] Companion check failed, falling back to standalone: ${err?.message ?? err}`);
                    if (this._state)
                        this._state.companionAvailable = false;
                } finally {
                    this._inRunCheck = false;
                }
                if (syncedOk) {
                    try {
                        await this._syncFromCompanion(forceNotify, { notify });
                    } finally {
                        this._suppressUpdateNotify = prevSuppress;
                    }
                    return;
                }
                this._suppressUpdateNotify = prevSuppress;
            }
            const res = await scanStandalone(this._settings, this._metadata, this._cancellable);
            if (!this._state || this._cancellable.is_cancelled())
                return;

            this._state.items = res.items;
            this._state.errors = res.errors;
            this._state.hasCheckedOnce = true;
            this._state.rebootRequired = checkRebootRequired();
            this._state.lastCheckedLabel = GLib.DateTime.new_now_local().format('%H:%M');
            if (notify)
                this._maybeNotify(forceNotify);
            else
                this._recordCurrentNotificationKey();
        } catch (err) {
            if (this._cancellable && !this._cancellable.is_cancelled())
                console.error(`[Refit] Check failed: ${err.message ?? err}`);
        } finally {
            if (this._state) {
                this._state.busy = false;
                this._refreshUi();
            }
        }
    }

    async _syncFromCompanion(forceNotify = false, opts = {}) {
        const { notify = true } = opts;
        if (!this._state || !this._companion?.available)
            return;
        try {
            const snap = await this._companion.getSnapshot();
            if (!this._state || !snap)
                return;
            const hwPatterns = this._settings?.get_strv('hardware-package-patterns') ?? [];
            const overridesVar = this._settings?.get_value('name-overrides');
            const userOverrides = overridesVar ? overridesVar.deepUnpack() : {};
            const hasOverrides = Object.keys(userOverrides).length > 0;
            const hasHw = hwPatterns.length > 0;
            this._state.items = (snap.items ?? []).map(it => {
                let item = it;
                if (hasOverrides && userOverrides[item.raw_name ?? item.rawName]) {
                    const named = resolveDisplayName({
                        rawName: item.raw_name ?? item.rawName,
                        userOverrides,
                    });
                    item = { ...item, displayName: named.displayName, display_name: named.displayName };
                }
                if (hasHw) {
                    const urg = classifyUrgency({ ...item, rawName: item.raw_name ?? item.rawName }, hwPatterns);
                    if (urg !== item.urgency)
                        item = { ...item, urgency: urg };
                }
                return item;
            });
            this._state.errors = snap.errors ?? [];
            this._state.hasCheckedOnce = true;
            this._state.rebootRequired = Boolean(snap.reboot_required) || checkRebootRequired();
            this._state.lastCheckedLabel = GLib.DateTime.new_now_local().format('%H:%M');
            this._refreshUi();
            if (notify && !this._state.updating && !this._suppressUpdateNotify)
                this._maybeNotify(forceNotify);
            else
                this._recordCurrentNotificationKey();
        } catch (err) {
            console.error(`[Refit] Companion sync failed: ${err.message ?? err}`);
        }
    }

    _evaluateCurrentNotification() {
        if (!this._state || !this._settings)
            return null;
        return evaluateNotification(this._state.items, {
            minThreshold: this._settings.get_int('min-notification-threshold'),
            alwaysNotifyHardware: this._settings.get_boolean('always-notify-hardware'),
            alwaysNotifySecurity: this._settings.get_boolean('always-notify-security'),
        });
    }

    _recordCurrentNotificationKey() {
        const verdict = this._evaluateCurrentNotification();
        if (!verdict)
            return;
        const urgSetting = this._settings?.get_string('notification-urgency') || 'normal';
        this._lastNotifiedKey = buildNotificationKey(verdict, urgSetting);
    }

    _maybeNotify(force) {
        if (!this._state || !this._settings || this._state.updating || this._suppressUpdateNotify)
            return;

        if (!force && this._settings.get_boolean('skip-on-fullscreen')) {
            if (global.display.get_focus_window()?.is_fullscreen())
                return;
        }

        const verdict = this._evaluateCurrentNotification();
        if (!verdict || !verdict.shouldNotify)
            return;

        const urgSetting = this._settings.get_string('notification-urgency') || 'normal';
        const key = buildNotificationKey(verdict, urgSetting);
        if (!force && key === this._lastNotifiedKey)
            return;
        this._lastNotifiedKey = key;

        const sizeStr = verdict.totalBytes > 0 ? ` · ${formatBytes(verdict.totalBytes)}` : '';
        let title;
        let body;
        if (verdict.reason === 'hardware') {
            title = _('Hardware update available');
            body = `${verdict.total} ${_('updates ready')} (${verdict.hardwareCount} ${_('hardware/kernel')})${sizeStr}`;
        } else if (verdict.reason === 'security') {
            title = _('Security updates available');
            body = `${verdict.total} ${_('updates ready')}${sizeStr}`;
        } else {
            title = `${verdict.total} ${_('updates available')}`;
            body = `${_('System, apps, and tools ready to update')}${sizeStr}`;
        }

        const onExternalExit = () => {
            if (!this._state || this._cancellable?.is_cancelled())
                return;
            if (this._companion?.available)
                this._syncFromCompanion(false, { notify: false });
            else
                this._runCheck(true, { notify: false });
        };
        this._sendNotification(title, body, [
            { label: _('Check & Update'), cb: () => this._startSilent() },
            { label: _('Open Refit'), cb: () => launchGuiUpdate(this._companion, () => this.openPreferences(), onExternalExit) },
            { label: _('Terminal'), cb: () => launchTerminalUpdate(this._settings, this._companion, onExternalExit) },
        ], { replaceUpdate: true });
    }

    async _startSilent() {
        if (!this._state || this._state.updating || this._state.busy)
            return;

        this._state.updating = true;
        this._suppressUpdateNotify = true;
        this._refreshUi();

        if (this._updateNotif) {
            try {
                this._updateNotif.destroy(MessageTray.NotificationDestroyedReason.DISMISSED);
            } catch {
                // Already dismissed
            }
            this._updateNotif = null;
        }

        let handedOffToCompanion = false;
        try {
            // Re-probe companion so we never miss a running daemon
            const hasCompanion = await this._companion.probe();
            if (!this._state || this._cancellable.is_cancelled())
                return;
            this._state.companionAvailable = hasCompanion;

            // Standalone pre-check: always verify current updates before running any update action
            if (!hasCompanion) {
                const pre = await scanStandalone(this._settings, this._metadata, this._cancellable);
                if (!this._state || this._cancellable.is_cancelled())
                    return;
                this._state.items = pre.items;
                this._state.errors = pre.errors;
                this._state.hasCheckedOnce = true;
                this._state.rebootRequired = checkRebootRequired();
                this._state.lastCheckedLabel = GLib.DateTime.new_now_local().format('%H:%M');
                this._recordCurrentNotificationKey();
                this._refreshUi();

                if (pre.items.filter(i => !i.held).length === 0) {
                    this._sendNotification(
                        _('Already up to date'),
                        _('All packages were already up to date.'),
                        []
                    );
                    return;
                }
            }

            const res = await runSilentUpdate(this._state.items, this._companion, this._cancellable);
            if (!this._state || this._cancellable.is_cancelled())
                return;

            if (res.message === 'companion_started') {
                handedOffToCompanion = true;
                return;
            }

            // Standalone post-check: always re-verify after update so top bar & quick menu stay synchronized
            const post = await scanStandalone(this._settings, this._metadata, this._cancellable);
            if (!this._state || this._cancellable.is_cancelled())
                return;
            this._state.items = post.items;
            this._state.errors = post.errors;
            this._state.hasCheckedOnce = true;
            this._state.rebootRequired = Boolean(res.rebootRequired) || checkRebootRequired();
            this._state.lastCheckedLabel = GLib.DateTime.new_now_local().format('%H:%M');
            this._recordCurrentNotificationKey();
            this._refreshUi();

            if (!res.ok) {
                const onTermExit = () => {
                    if (!this._state || this._cancellable?.is_cancelled())
                        return;
                    this._runCheck(true, { notify: false });
                };
                this._sendNotification(
                    _('Update failed'),
                    _('One or more package updates failed. Check Terminal or Refit for details.'),
                    [{ label: _('Terminal'), cb: () => launchTerminalUpdate(this._settings, this._companion, onTermExit) }]
                );
            } else if (res.needsTerminal) {
                const onTermExit = () => {
                    if (!this._state || this._cancellable?.is_cancelled())
                        return;
                    this._runCheck(true, { notify: false });
                };
                this._sendNotification(
                    _('Terminal needed for system packages'),
                    _('Install Refit Companion for full silent updates, or continue in Terminal.'),
                    [{ label: _('Terminal'), cb: () => launchTerminalUpdate(this._settings, this._companion, onTermExit) }]
                );
            } else {
                const actions = this._state.rebootRequired
                    ? [{ label: _('Restart Now'), cb: () => this._requestReboot() }]
                    : [];
                this._sendNotification(
                    _('Updates completed'),
                    this._state.rebootRequired ? _('A restart is required to finish applying updates.') : _('All selected updates finished cleanly.'),
                    actions
                );
            }
        } catch (err) {
            if (!this._cancellable?.is_cancelled()) {
                console.error(`[Refit] Silent update error: ${err.message ?? err}`);
                this._sendNotification(_('Update failed'), err?.message ?? String(err), []);
            }
        } finally {
            if (!handedOffToCompanion || this._cancellable?.is_cancelled()) {
                this._suppressUpdateNotify = false;
                if (this._state) {
                    this._state.updating = false;
                    this._refreshUi();
                }
            }
        }
    }

    async _onCompanionFinished(info) {
        if (!this._state || this._cancellable?.is_cancelled())
            return;
        this._state.updating = false;
        this._suppressUpdateNotify = false;
        this._state.rebootRequired = Boolean(info.rebootRequired) || checkRebootRequired();
        this._refreshUi();

        this._handlingFinished = true;
        try {
            await this._syncFromCompanion(false, { notify: false });
        } finally {
            this._handlingFinished = false;
        }
        if (!this._state || this._cancellable?.is_cancelled())
            return;

        const manifest = this._companion?.available
            ? await this._companion.getLastRunManifest().catch(() => null)
            : null;
        if (!this._state || this._cancellable?.is_cancelled())
            return;

        const summary = formatFinishedNotification(info, manifest, this._state.rebootRequired, _);
        const actions = [];
        if (summary.offerReboot)
            actions.push({ label: _('Restart Now'), cb: () => this._requestReboot() });
        if (summary.offerOpenRefit) {
            actions.push({
                label: _('Open Refit'),
                cb: () => launchGuiUpdate(this._companion, () => this.openPreferences(), null),
            });
        }
        if (summary.askCleanup && this._companion?.available) {
            const rep = await this._companion.getCleanupReport().catch(() => null);
            if (!this._state || this._cancellable?.is_cancelled())
                return;
            const safeBytes = Number(rep?.total_safe_bytes ?? 0);
            if (safeBytes >= 512 * 1024 * 1024) {
                actions.push({
                    label: `${_('Review Cleanup')} (${formatBytes(safeBytes)})`,
                    cb: () => this._companion.openGui('cleanup'),
                });
            }
        }

        if (!this._state || this._cancellable?.is_cancelled())
            return;
        this._sendNotification(summary.title, summary.body, actions);
    }

    _onNotificationUrgencyChanged() {
        this._lastNotifiedKey = '';
        if (!this._settings || !this._notifSource)
            return;
        const nextUrgency = resolveNotificationUrgency(
            this._settings.get_string('notification-urgency'),
            MessageTray.Urgency
        );
        for (const notif of [...(this._notifSource.notifications ?? [])]) {
            try {
                notif.urgency = nextUrgency;
            } catch {
                // Notification may already be destroyed
            }
        }
    }

    _sendNotification(title, body, actions = [], opts = {}) {
        if (!this._notifSource) {
            const primarySymbolicPath = `${this.path}/icons/hicolor/symbolic/apps/dev.mo4tal.Refit.Gui-symbolic.svg`;
            const statusSymbolicPath = `${this.path}/icons/hicolor/scalable/status/refit-updates-symbolic.svg`;
            const notifIconPath = GLib.file_test(primarySymbolicPath, GLib.FileTest.EXISTS)
                ? primarySymbolicPath
                : (GLib.file_test(statusSymbolicPath, GLib.FileTest.EXISTS) ? statusSymbolicPath : null);
            const sourceOpts = { title: 'Refit' };
            if (notifIconPath) {
                try {
                    sourceOpts.icon = Gio.FileIcon.new(Gio.File.new_for_path(notifIconPath));
                } catch {
                    sourceOpts.iconName = 'software-update-available-symbolic';
                }
            } else {
                sourceOpts.iconName = 'software-update-available-symbolic';
            }
            this._notifSource = new MessageTray.Source(sourceOpts);
            Main.messageTray.add(this._notifSource);
            this._notifSource.connect('destroy', () => {
                this._notifSource = null;
                this._updateNotif = null;
            });
        }

        const urgSetting = this._settings?.get_string('notification-urgency') ?? 'normal';
        const urgency = resolveNotificationUrgency(urgSetting, MessageTray.Urgency);

        const notif = new MessageTray.Notification({
            source: this._notifSource,
            title,
            body,
            urgency,
        });
        notif.urgency = urgency;

        for (const act of actions)
            notif.addAction(act.label, act.cb);

        const prevUpdateNotif = opts.replaceUpdate ? this._updateNotif : null;
        if (opts.replaceUpdate) {
            this._updateNotif = notif;
            notif.connect('destroy', () => {
                if (this._updateNotif === notif)
                    this._updateNotif = null;
            });
        }

        this._notifSource.addNotification(notif);

        if (prevUpdateNotif && prevUpdateNotif !== notif) {
            try {
                prevUpdateNotif.destroy(MessageTray.NotificationDestroyedReason.REPLACED);
            } catch {
                // Previous notification was already closed
            }
        }
    }

    _requestReboot() {
        try {
            Gio.DBus.session.call(
                'org.gnome.SessionManager',
                '/org/gnome/SessionManager',
                'org.gnome.SessionManager',
                'Reboot',
                null,
                null,
                Gio.DBusCallFlags.NONE,
                -1,
                null,
                null
            );
        } catch (err) {
            console.error(`[Refit] Reboot request failed: ${err.message ?? err}`);
        }
    }
}
