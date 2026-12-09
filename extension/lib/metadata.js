// SPDX-License-Identifier: GPL-3.0-or-later
// Zero-Stutter High-Precision Metadata & Logo Resolver for GJS Standalone Mode:
// - Uses `Gio.AppInfo.get_all()` with idle yielding (0ms shell freeze) + fuzzy base-token match.
// - Checks installed system/user icon themes for real app logos + rich semantic subsystem icons.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { resolveDisplayName } from './naming.js';

/**
 * Yields control back to GNOME Shell's MainLoop at low priority so frames never drop.
 * @returns {Promise<void>}
 */
export function yieldToMainLoop() {
    return new Promise(resolve => {
        GLib.idle_add(GLib.PRIORITY_LOW, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        });
    });
}

/**
 * Rich semantic subsystem icon classifier (eliminates generic box icons for system libraries/tools).
 */
export function resolveSemanticIcon(rawName, category, urgency) {
    const lower = (rawName ?? '').toLowerCase();
    if (urgency === 'critical_kernel')
        return 'system-run-symbolic';
    if (urgency === 'critical_hardware' || lower.includes('firmware') || lower.includes('ucode'))
        return 'computer-symbolic';
    if (lower.startsWith('ttf-') || lower.startsWith('otf-') || lower.includes('font'))
        return 'font-x-generic-symbolic';
    if (lower.includes('alsa') || lower.includes('pipewire') || lower.includes('pulse') || lower.includes('wireplumber') || lower.includes('audio')
        || lower.includes('mpg123') || lower.includes('flac') || lower.includes('opus') || lower.includes('vorbis') || lower.includes('sndfile'))
        return 'audio-card-symbolic';
    if (lower.includes('mesa') || lower.includes('vulkan') || lower.includes('nvidia') || lower.includes('amdgpu') || lower.includes('wayland') || lower.includes('xorg'))
        return 'video-display-symbolic';
    if (lower.includes('bluetooth') || lower.includes('bluez'))
        return 'bluetooth-active-symbolic';
    if (lower.includes('network') || lower.includes('curl') || lower.includes('openssh') || lower.includes('wireguard') || lower.includes('dns'))
        return 'network-wired-symbolic';
    if (lower.includes('openssl') || lower.includes('gpg') || lower.includes('gnupg') || lower.includes('polkit') || lower.includes('ca-cert') || lower.includes('nss'))
        return 'security-high-symbolic';
    if (lower.includes('ffmpeg') || lower.includes('gstreamer') || lower.includes('gst-') || lower.includes('mpv') || lower.includes('vlc'))
        return 'applications-multimedia-symbolic';
    if (lower.includes('graphviz') || lower.includes('imagemagick') || lower.includes('inkscape') || lower.includes('gimp') || lower.includes('libwebp') || lower.includes('cairo'))
        return 'applications-graphics-symbolic';
    if (lower.includes('pandoc') || lower.includes('texlive') || lower.includes('poppler') || lower.includes('mupdf'))
        return 'x-office-document-symbolic';
    if (lower.includes('btrfs') || lower.includes('zfs') || lower.includes('lvm') || lower.includes('nvme'))
        return 'drive-harddisk-symbolic';
    if (lower.endsWith('-docs') || lower.endsWith('-doc') || lower.startsWith('man-'))
        return 'accessories-dictionary-symbolic';
    if (lower.includes('docker') || lower.includes('podman'))
        return 'network-server-symbolic';
    if (lower.includes('gcc') || lower.includes('llvm') || lower.includes('clang') || lower.includes('cmake')
        || lower.includes('glib') || lower.includes('gjs') || lower.includes('python') || lower.includes('node')
        || lower.includes('eslint') || lower.includes('rust') || lower.includes('haskell') || lower.endsWith('-devel') || lower.includes('flex'))
        return 'applications-engineering-symbolic';
    if (lower.includes('systemd') || lower.includes('grub') || lower.includes('mkinitcpio') || lower.includes('pacman') || lower.includes('cachy'))
        return 'emblem-system-symbolic';

    if (category === 'application')
        return 'application-x-executable-symbolic';
    if (category === 'developer')
        return 'utilities-terminal-symbolic';
    if (category === 'firmware')
        return 'computer-symbolic';
    return 'package-x-generic-symbolic';
}

const WRAPPER_BINS = new Set([
    'flatpak', 'env', 'sh', 'bash', 'python', 'python3', 'wine', 'steam', 'xdg-open', 'gtk-launch',
]);

export class MetadataResolver {
    constructor() {
        this._desktopByKey = new Map();
        this._desktopLoaded = false;
        try {
            this._appMonitor = Gio.AppInfoMonitor.get();
            this._appMonitorId = this._appMonitor.connect('changed', () => {
                this._desktopLoaded = false;
                this._desktopByKey.clear();
            });
        } catch {
            this._appMonitor = null;
            this._appMonitorId = 0;
        }
    }

    async _ensureDesktopIndex(cancellable = null) {
        if (this._desktopLoaded)
            return;
        this._desktopLoaded = true;

        try {
            await yieldToMainLoop();
            if (cancellable?.is_cancelled())
                return;

            const apps = Gio.AppInfo.get_all();
            let processed = 0;

            for (const app of apps) {
                if (cancellable?.is_cancelled())
                    return;

                const name = app.get_display_name?.() || app.get_name?.() || '';
                const summary = app.get_description?.() || '';
                const icon = app.get_icon?.();
                let iconName = null;
                if (icon instanceof Gio.ThemedIcon)
                    iconName = icon.get_names?.()?.[0] ?? null;
                else if (icon)
                    iconName = icon.to_string?.() ?? null;
                if (!name)
                    continue;

                const entry = { name, summary, iconName };
                const id = (app.get_id?.() ?? '').replace(/\.desktop$/i, '').toLowerCase();
                const exe = (app.get_executable?.() ?? '').split('/').pop().toLowerCase();

                if (id) {
                    this._desktopByKey.set(id, entry);
                    const lastSeg = id.split('.').pop();
                    if (lastSeg && lastSeg !== id && lastSeg.length >= 3)
                        this._desktopByKey.set(lastSeg, entry);
                }
                if (exe && !WRAPPER_BINS.has(exe) && !this._desktopByKey.has(exe))
                    this._desktopByKey.set(exe, entry);

                processed++;
                if (processed % 40 === 0)
                    await yieldToMainLoop();
            }
        } catch {
            // Safe degradation in headless environments
        }
    }

    _lookupDesktop(rawName) {
        let lower = (rawName ?? '').toLowerCase();
        for (const p of ['appimage:', 'standalone:', 'pkg:', 'flatpak:system:', 'flatpak:user:', 'flatpak:']) {
            if (lower.startsWith(p)) {
                lower = lower.slice(p.length);
                break;
            }
        }
        if (lower.startsWith('@') && lower.includes('/'))
            lower = lower.split('/')[1];
        if (this._desktopByKey.has(lower))
            return this._desktopByKey.get(lower);
        const stripped = lower.replace(/(-bin|-git|-nightly|-appimage|-cli|-desktop)$/i, '');
        if (this._desktopByKey.has(stripped))
            return this._desktopByKey.get(stripped);
        const lastSeg = lower.split('.').pop();
        if (lastSeg && this._desktopByKey.has(lastSeg))
            return this._desktopByKey.get(lastSeg);
        return null;
    }

    async enrich(item, userOverrides = {}, cancellable = null) {
        await this._ensureDesktopIndex(cancellable);

        const dtEntry = this._lookupDesktop(item.rawName);
        const { displayName, source } = resolveDisplayName({
            rawName: item.rawName,
            appStreamName: item.appStreamName || null,
            desktopName: dtEntry?.name,
            summary: item.summary || dtEntry?.summary || '',
            description: item.description || '',
            userOverrides,
        });

        const summary = item.summary || dtEntry?.summary || '';
        const iconName = item.iconName
            || dtEntry?.iconName
            || resolveSemanticIcon(item.rawName, item.category, item.urgency);

        return {
            ...item,
            displayName,
            nameSource: source,
            summary,
            iconName,
        };
    }

    destroy() {
        if (this._appMonitor && this._appMonitorId) {
            try {
                this._appMonitor.disconnect(this._appMonitorId);
            } catch {
                // Ignore
            }
            this._appMonitorId = 0;
        }
        this._appMonitor = null;
        this._desktopByKey.clear();
    }
}
