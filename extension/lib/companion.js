// SPDX-License-Identifier: GPL-3.0-or-later
// Optional Native Companion Session D-Bus Bridge (dev.mo4tal.Refit)
// Gracefully degrades to Standalone Mode when companion is not installed.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const COMPANION_BUS_NAME = 'dev.mo4tal.Refit';
export const COMPANION_OBJECT_PATH = '/dev/mo4tal/Refit';
export const COMPANION_IFACE_NAME = 'dev.mo4tal.Refit.Manager1';

const MANAGER_XML = `
<node>
  <interface name="${COMPANION_IFACE_NAME}">
    <method name="CheckUpdates">
      <arg type="b" name="force" direction="in"/>
    </method>
    <method name="ReloadSnapshot"/>
    <method name="GetSnapshot">
      <arg type="s" name="json" direction="out"/>
    </method>
    <method name="GetLastRunManifest">
      <arg type="s" name="json" direction="out"/>
    </method>
    <method name="GetCheckpoints">
      <arg type="u" name="limit" direction="in"/>
      <arg type="s" name="json" direction="out"/>
    </method>
    <method name="SetProviderEnabled">
      <arg type="s" name="provider_id" direction="in"/>
      <arg type="b" name="enabled" direction="in"/>
    </method>
    <method name="RunHarmonyFix">
      <arg type="s" name="fix_id" direction="in"/>
      <arg type="s" name="message" direction="out"/>
    </method>
    <method name="GetCleanupReport">
      <arg type="s" name="json" direction="out"/>
    </method>
    <method name="RunCleanup">
      <arg type="as" name="category_ids" direction="in"/>
      <arg type="as" name="orphan_pkgs" direction="in"/>
      <arg type="s" name="json" direction="out"/>
    </method>
    <method name="RepairDesktopEntry">
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="message" direction="out"/>
    </method>
    <method name="BindAppSource">
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="url" direction="in"/>
    </method>
    <method name="StartUpdate">
      <arg type="s" name="mode" direction="in"/>
      <arg type="as" name="selected_ids" direction="in"/>
      <arg type="s" name="run_id" direction="out"/>
    </method>
    <method name="RollbackCheckpoint">
      <arg type="s" name="checkpoint_id" direction="in"/>
      <arg type="s" name="run_id" direction="out"/>
    </method>
    <method name="CancelUpdate">
      <arg type="s" name="run_id" direction="in"/>
    </method>
    <method name="OpenGui">
      <arg type="s" name="view" direction="in"/>
    </method>
    <method name="OpenTui">
      <arg type="s" name="view" direction="in"/>
    </method>
    <signal name="SnapshotUpdated">
      <arg type="u" name="total"/>
      <arg type="u" name="critical_hw"/>
      <arg type="t" name="download_bytes"/>
    </signal>
    <signal name="ProgressChanged">
      <arg type="s" name="run_id"/>
      <arg type="s" name="phase"/>
      <arg type="s" name="provider"/>
      <arg type="d" name="fraction"/>
      <arg type="t" name="bytes_per_sec"/>
    </signal>
    <signal name="UpdateFinished">
      <arg type="s" name="run_id"/>
      <arg type="s" name="status"/>
      <arg type="b" name="reboot_required"/>
      <arg type="as" name="restart_apps"/>
    </signal>
    <property name="State" type="s" access="read"/>
    <property name="CompanionVersion" type="s" access="read"/>
  </interface>
</node>`;

const ManagerProxy = Gio.DBusProxy.makeProxyWrapper(MANAGER_XML);

export class CompanionBridge {
    constructor(callbacks = {}) {
        this._callbacks = callbacks;
        this._proxy = null;
        this._signalIds = [];
        this._gobjectSignalIds = [];
        this._available = false;
        this._destroyed = false;
    }

    get available() {
        return this._available && this._proxy !== null;
    }

    /**
     * Checks if `dev.mo4tal.Refit` is running or activatable on the Session D-Bus.
     * Never spawns or downloads external binaries.
     *
     * @returns {Promise<boolean>}
     */
    async probe() {
        if (this._destroyed)
            return false;
        if (this.available)
            return true;

        try {
            const bus = Gio.DBus.session;
            const [activatable] = await new Promise((resolve, reject) => {
                bus.call(
                    'org.freedesktop.DBus',
                    '/org/freedesktop/DBus',
                    'org.freedesktop.DBus',
                    'ListActivatableNames',
                    null,
                    new GLib.VariantType('(as)'),
                    Gio.DBusCallFlags.NONE,
                    1500,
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

            const [hasOwner] = await new Promise((resolve, reject) => {
                bus.call(
                    'org.freedesktop.DBus',
                    '/org/freedesktop/DBus',
                    'org.freedesktop.DBus',
                    'NameHasOwner',
                    new GLib.Variant('(s)', [COMPANION_BUS_NAME]),
                    new GLib.VariantType('(b)'),
                    Gio.DBusCallFlags.NONE,
                    1500,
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

            if (!hasOwner && !activatable.includes(COMPANION_BUS_NAME)) {
                this._available = false;
                return false;
            }

            if (this._destroyed)
                return false;

            this._proxy = await new Promise((resolve, reject) => {
                new ManagerProxy(
                    Gio.DBus.session,
                    COMPANION_BUS_NAME,
                    COMPANION_OBJECT_PATH,
                    (proxy, err) => (err ? reject(err) : resolve(proxy)),
                    null,
                    Gio.DBusProxyFlags.DO_NOT_AUTO_START_AT_CONSTRUCTION
                );
            });

            if (this._destroyed) {
                this._proxy = null;
                return false;
            }

            this._proxy.set_default_timeout(120000);
            this._bindSignals();
            this._available = true;
            return true;
        } catch {
            this._available = false;
            return false;
        }
    }

    _bindSignals() {
        if (!this._proxy)
            return;

        this._signalIds.push(
            this._proxy.connectSignal('SnapshotUpdated', () => {
                this._callbacks.onSnapshotUpdated?.();
            }),
            this._proxy.connectSignal('ProgressChanged', (_p, _s, [runId, phase, provider, fraction, bps]) => {
                this._callbacks.onProgress?.({ runId, phase, provider, fraction, bytesPerSec: bps });
            }),
            this._proxy.connectSignal('UpdateFinished', (_p, _s, [runId, status, rebootRequired, restartApps]) => {
                this._callbacks.onFinished?.({ runId, status, rebootRequired, restartApps });
            })
        );

        this._gobjectSignalIds.push(
            this._proxy.connect('notify::g-name-owner', () => {
                if (!this._proxy?.g_name_owner) {
                    this._available = false;
                    this._callbacks.onDaemonLost?.();
                }
            })
        );
    }

    async checkUpdates(force = false) {
        if (!this.available)
            return false;
        await this._proxy.CheckUpdatesAsync(force);
        return true;
    }

    async getSnapshot() {
        if (!this.available)
            return null;
        const [json] = await this._proxy.GetSnapshotAsync();
        return JSON.parse(json);
    }

    async getLastRunManifest() {
        if (!this.available)
            return null;
        const [json] = await this._proxy.GetLastRunManifestAsync();
        return JSON.parse(json);
    }

    async startUpdate(mode, selectedIds = []) {
        if (!this.available)
            return null;
        const [runId] = await this._proxy.StartUpdateAsync(mode, selectedIds);
        return runId;
    }

    async openGui(view = 'overview') {
        if (!this.available)
            return false;
        await this._proxy.OpenGuiAsync(view);
        return true;
    }

    async openTui(view = 'overview') {
        if (!this.available)
            return false;
        await this._proxy.OpenTuiAsync(view);
        return true;
    }

    async getCleanupReport() {
        if (!this.available)
            return null;
        const [json] = await this._proxy.GetCleanupReportAsync();
        return JSON.parse(json);
    }

    async runCleanup(categoryIds = [], orphanPkgs = []) {
        if (!this.available)
            return null;
        const [json] = await this._proxy.RunCleanupAsync(categoryIds, orphanPkgs);
        return JSON.parse(json);
    }

    async setProviderEnabled(providerId, enabled) {
        if (!this.available)
            return false;
        await this._proxy.SetProviderEnabledAsync(providerId, Boolean(enabled));
        return true;
    }

    /** Synchronous cleanup for GNOME Shell 51+ compliance. */
    destroy() {
        this._destroyed = true;
        this._available = false;
        if (this._proxy) {
            const gobjectIds = this._gobjectSignalIds;
            this._gobjectSignalIds = [];
            for (const id of gobjectIds) {
                try {
                    this._proxy.disconnect(id);
                } catch {
                    // Signal may already be disconnected
                }
            }
            const ids = this._signalIds;
            this._signalIds = [];
            for (const id of ids) {
                try {
                    this._proxy.disconnectSignal(id);
                } catch {
                    // Signal may already be disconnected
                }
            }
            this._proxy = null;
        }
    }
}
