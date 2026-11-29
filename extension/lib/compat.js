// SPDX-License-Identifier: GPL-3.0-or-later
// GNOME Shell 46-51 compatibility & utility helpers (zero Shell-private hacks)

import Clutter from 'gi://Clutter';
import St from 'gi://St';

/**
 * Creates a vertical or horizontal St.BoxLayout compatible with GNOME Shell 46-51.
 * GNOME Shell 51 removed the deprecated `.vertical` property in favor of `orientation`.
 *
 * @param {object} params
 * @param {boolean} [params.vertical=false]
 * @param {string} [params.style_class]
 * @param {boolean} [params.x_expand]
 * @param {boolean} [params.y_expand]
 * @returns {St.BoxLayout}
 */
export function createBox(params = {}) {
    const { vertical = false, ...rest } = params;
    const box = new St.BoxLayout(rest);
    if ('orientation' in box) {
        box.orientation = vertical
            ? Clutter.Orientation.VERTICAL
            : Clutter.Orientation.HORIZONTAL;
    } else if (vertical) {
        box.vertical = true;
    }
    return box;
}

/**
 * Checks whether the user prefers reduced motion (GNOME 46-51).
 * @returns {boolean}
 */
export function prefersReducedMotion() {
    try {
        const settings = St.Settings.get();
        if ('reduced_motion' in settings && settings.reduced_motion)
            return true;
        if ('enable_animations' in settings && !settings.enable_animations)
            return true;
    } catch {
        // Fallback safely if St.Settings is unavailable in headless tests
    }
    return false;
}

/**
 * Formats a byte count into compact human-readable binary units.
 * @param {number} bytes
 * @returns {string}
 */
export function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0)
        return '';
    const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
    let value = bytes;
    let idx = 0;
    while (value >= 1024 && idx < units.length - 1) {
        value /= 1024;
        idx++;
    }
    const digits = value >= 100 || idx === 0 ? 0 : 1;
    return `${value.toFixed(digits)} ${units[idx]}`;
}
