// SPDX-License-Identifier: GPL-3.0-or-later
// GNOME Shell Minimalist Panel Indicator & Quick Settings Popover (Shell 46-51)
// Designed with GNOME HIG hierarchy: Hero Status -> Callouts -> Interactive Filters -> Scrollable Cards -> 2-Tier Actions

import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import Pango from 'gi://Pango';
import St from 'gi://St';

import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import * as QuickSettings from 'resource:///org/gnome/shell/ui/quickSettings.js';

import { createBox, formatBytes } from './compat.js';

const MAX_RENDERED_ROWS = 24;

/**
 * Creates a clean icon + label button body.
 */
function makeButtonContent(iconName, labelText) {
    const box = createBox({ style_class: 'refit-btn-content', x_align: Clutter.ActorAlign.CENTER });
    box.add_child(new St.Icon({ icon_name: iconName, icon_size: 15, y_align: Clutter.ActorAlign.CENTER }));
    box.add_child(new St.Label({ text: labelText, y_align: Clutter.ActorAlign.CENTER }));
    return box;
}

/**
 * Safely creates a Gio.Icon from a theme icon name or absolute file path.
 */
function safeGIcon(iconName, fallback = 'package-x-generic-symbolic') {
    if (!iconName)
        return new Gio.ThemedIcon({ name: fallback });
    if (iconName.startsWith('/'))
        return Gio.FileIcon.new(Gio.File.new_for_path(iconName));
    if (iconName === fallback)
        return new Gio.ThemedIcon({ name: fallback });
    try {
        return Gio.ThemedIcon.new_from_names([iconName, `${iconName}-symbolic`, fallback]);
    } catch {
        return new Gio.ThemedIcon({ name: fallback });
    }
}

/**
 * Builds the complete interactive Refit Popover inside a PopupMenu.
 */
class RefitPopoverController {
    constructor(extensionDir, menu, settings, actions, gettext, isQuickSettings = false) {
        this._extensionDir = extensionDir;
        this._menu = menu;
        this._settings = settings;
        this._actions = actions;
        this._ = gettext;
        this._isQuickSettings = isQuickSettings;
        this._activeFilter = 'all';
        this._lastState = null;
        this._dirty = true;
        this._brandIcon = null;
        try {
            this._brandIcon = Gio.icon_new_for_string(
                `${extensionDir}/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg`
            );
        } catch {
            this._brandIcon = null;
        }

        // CRITICAL: GNOME Shell PopupMenu.open() refuses to open if menu.isEmpty() is true!
        // Keep one lightweight placeholder item until first open triggers full lazy render.
        this._menu.addMenuItem(new PopupMenu.PopupMenuItem(gettext('Loading…'), { reactive: false }));

        this._openSignalId = this._menu.connect('open-state-changed', (_m, isOpen) => {
            if (isOpen && this._dirty && this._lastState)
                this._renderNow(this._lastState);
        });
    }

    /**
     * Lazy render: when the popover is closed, do ZERO St widget/icon allocations (0ms shell load).
     * Re-renders immediately only if the popover is currently open.
     */
    render(state) {
        this._lastState = state;
        this._dirty = true;
        if (this._menu.isOpen)
            this._renderNow(state);
    }

    destroy() {
        if (this._openSignalId && this._menu) {
            this._menu.disconnect(this._openSignalId);
            this._openSignalId = 0;
        }
    }

    _renderNow(state) {
        this._dirty = false;
        const _ = this._;
        this._menu.removeAll();

        const items = state.items ?? [];
        const total = items.length;
        const hwItems = items.filter(i => i.urgency === 'critical_hardware' || i.urgency === 'critical_kernel');
        const sysItems = items.filter(i => i.category === 'system' && i.urgency !== 'critical_hardware' && i.urgency !== 'critical_kernel');
        const appItems = items.filter(i => i.category === 'application');
        const devItems = items.filter(i => i.category === 'developer');
        const totalBytes = items.reduce((acc, i) => acc + (i.downloadBytes || 0), 0);

        // Reset filter if active tab became empty
        if (this._activeFilter === 'hardware' && hwItems.length === 0)
            this._activeFilter = 'all';
        if (this._activeFilter === 'system' && sysItems.length === 0)
            this._activeFilter = 'all';
        if (this._activeFilter === 'apps' && appItems.length === 0)
            this._activeFilter = 'all';
        if (this._activeFilter === 'dev' && devItems.length === 0)
            this._activeFilter = 'all';

        const containerItem = new PopupMenu.PopupBaseMenuItem({
            reactive: false,
            can_focus: false,
            style_class: 'refit-menu-host',
        });
        const root = createBox({
            vertical: true,
            style_class: this._isQuickSettings ? 'refit-popover-root-qs' : 'refit-popover-root',
            x_expand: true,
        });

        // 1. Hero Header Row
        root.add_child(this._buildHero(state, total, hwItems.length, totalBytes));

        // 2. Reboot Callout (if pending)
        if (state.rebootRequired) {
            const rebootBtn = new St.Button({
                style_class: 'refit-callout refit-callout-reboot',
                can_focus: true,
                x_expand: true,
                accessible_name: _('Restart required to finish updates'),
            });
            const rBox = createBox({ x_expand: true, style_class: 'refit-btn-content' });
            rBox.add_child(new St.Icon({ icon_name: 'system-reboot-symbolic', icon_size: 18, y_align: Clutter.ActorAlign.CENTER }));
            const rText = createBox({ vertical: true, x_expand: true });
            rText.add_child(new St.Label({ text: _('Restart Required'), style_class: 'refit-callout-title' }));
            rText.add_child(new St.Label({ text: _('Click to restart and apply pending system updates'), style_class: 'refit-callout-sub' }));
            rBox.add_child(rText);
            rebootBtn.set_child(rBox);
            rebootBtn.connect('clicked', () => {
                this._menu.close();
                this._actions.onReboot?.();
            });
            root.add_child(rebootBtn);
        }

        // 3. Hardware / Kernel Priority Callout (when present)
        if (hwItems.length > 0) {
            const hwCard = createBox({ style_class: 'refit-callout', x_expand: true });
            hwCard.add_child(new St.Icon({ icon_name: 'system-run-symbolic', icon_size: 18, y_align: Clutter.ActorAlign.CENTER }));
            const hwCol = createBox({ vertical: true, x_expand: true });
            const primaryHw = hwItems[0];
            const hwTitle = new St.Label({
                text: hwItems.length === 1
                    ? `${primaryHw.displayName} (${_('Hardware / Kernel')})`
                    : `${hwItems.length} ${_('Hardware & Kernel Updates')}`,
                style_class: 'refit-callout-title',
            });
            hwTitle.clutter_text.ellipsize = Pango.EllipsizeMode.END;
            hwCol.add_child(hwTitle);
            const hwSub = new St.Label({
                text: `${primaryHw.currentVersion || ''} → ${primaryHw.newVersion || ''}`.trim(),
                style_class: 'refit-callout-sub',
            });
            hwSub.clutter_text.ellipsize = Pango.EllipsizeMode.END;
            hwCol.add_child(hwSub);
            hwCard.add_child(hwCol);
            root.add_child(hwCard);
        }

        // 4. Interactive Filter Bar + Scrollable Package Card List OR Empty Card
        if (total > 0) {
            const filters = [
                { id: 'all', label: `${_('All')} ${total}`, count: total },
                { id: 'hardware', label: `${_('Hardware')} ${hwItems.length}`, count: hwItems.length },
                { id: 'system', label: `${_('System')} ${sysItems.length}`, count: sysItems.length },
                { id: 'apps', label: `${_('Apps')} ${appItems.length}`, count: appItems.length },
                { id: 'dev', label: `${_('Dev')} ${devItems.length}`, count: devItems.length },
            ].filter(f => f.id === 'all' || f.count > 0);

            if (filters.length > 2 && this._settings.get_boolean('show-filter-pills')) {
                const filterBar = createBox({ style_class: 'refit-filter-bar', x_expand: true });
                for (const f of filters) {
                    const isActive = this._activeFilter === f.id;
                    const pill = new St.Button({
                        label: f.label,
                        style_class: isActive ? 'refit-filter-pill refit-filter-pill-active' : 'refit-filter-pill',
                        can_focus: true,
                        accessible_name: f.label,
                    });
                    pill.connect('clicked', () => {
                        this._activeFilter = f.id;
                        this._renderNow(this._lastState);
                    });
                    filterBar.add_child(pill);
                }
                root.add_child(filterBar);
            }

            const visibleItems = this._filterItems(items, hwItems, sysItems, appItems, devItems);
            root.add_child(this._buildScrollList(visibleItems));

            // 5. 2-Tier GNOME HIG Action Buttons
            root.add_child(this._buildActions(state));
        } else {
            const waitingInitial = !state.hasCheckedOnce && !state.busy;
            const empty = createBox({ vertical: true, style_class: 'refit-empty-card', x_expand: true });
            let emptyTitle;
            let emptySub;
            if (state.busy) {
                emptyTitle = _('Checking update sources…');
                emptySub = _('Running at idle priority in the background');
            } else if (waitingInitial) {
                emptyTitle = state.nextCheckLabel
                    ? `${_('First check scheduled for')} ${state.nextCheckLabel}`
                    : _('Waiting for idle system…');
                emptySub = _('Delayed after startup to keep your desktop fast');
            } else {
                emptyTitle = _('Everything is up to date');
                emptySub = state.nextCheckLabel
                    ? `${_('Next automatic check')}: ${state.nextCheckLabel}`
                    : _('Refit will notify you quietly when updates arrive');
            }

            empty.add_child(new St.Label({
                text: emptyTitle,
                style_class: 'refit-empty-title',
                x_align: Clutter.ActorAlign.CENTER,
            }));
            empty.add_child(new St.Label({
                text: emptySub,
                style_class: 'refit-empty-sub',
                x_align: Clutter.ActorAlign.CENTER,
            }));

            const emptyBtns = createBox({ style_class: 'refit-actions-secondary', x_expand: true });
            const openAppBtn = new St.Button({
                style_class: 'refit-btn-secondary',
                can_focus: true,
                x_expand: true,
                accessible_name: _('Open Refit'),
                child: makeButtonContent('application-x-executable-symbolic', _('Open Refit')),
            });
            openAppBtn.connect('clicked', () => {
                this._menu.close();
                this._actions.onGui?.();
            });
            emptyBtns.add_child(openAppBtn);

            if (waitingInitial || !state.busy) {
                const checkNowBtn = new St.Button({
                    style_class: 'refit-btn-secondary',
                    can_focus: true,
                    x_expand: true,
                    accessible_name: _('Check Now'),
                    child: makeButtonContent('view-refresh-symbolic', _('Check Now')),
                });
                checkNowBtn.connect('clicked', () => this._actions.onRefresh?.());
                emptyBtns.add_child(checkNowBtn);
            }
            empty.add_child(emptyBtns);

            root.add_child(empty);
        }

        // 6. Subtle Footer
        root.add_child(this._buildFooter(state));

        containerItem.add_child(root);
        this._menu.addMenuItem(containerItem);
    }

    _filterItems(all, hw, sys, apps, dev) {
        switch (this._activeFilter) {
        case 'hardware':
            return hw;
        case 'system':
            return sys;
        case 'apps':
            return apps;
        case 'dev':
            return dev;
        default:
            return all;
        }
    }

    _buildHero(state, total, hwCount, totalBytes) {
        const _ = this._;
        const row = createBox({ style_class: 'refit-hero-row', x_expand: true });

        let badgeClass = 'refit-hero-badge';
        let badgeIcon = 'object-select-symbolic';
        if (state.busy || state.updating) {
            badgeClass += ' refit-hero-badge-updates';
            badgeIcon = 'emblem-synchronizing-symbolic';
        } else if (hwCount > 0) {
            badgeClass += ' refit-hero-badge-critical';
            badgeIcon = 'software-update-urgent-symbolic';
        } else if (total > 0) {
            badgeClass += ' refit-hero-badge-updates';
            badgeIcon = 'software-update-available-symbolic';
        } else {
            badgeClass += ' refit-hero-badge-clean';
            badgeIcon = 'emblem-ok-symbolic';
        }

        const badge = this._brandIcon
            ? new St.Bin({
                style_class: 'refit-hero-brand',
                x_align: Clutter.ActorAlign.CENTER,
                y_align: Clutter.ActorAlign.CENTER,
                child: new St.Icon({ gicon: this._brandIcon, icon_size: 36 }),
            })
            : new St.Bin({
                style_class: badgeClass,
                x_align: Clutter.ActorAlign.CENTER,
                y_align: Clutter.ActorAlign.CENTER,
                child: new St.Icon({ icon_name: badgeIcon, icon_size: 18 }),
            });
        row.add_child(badge);

        const titleCol = createBox({ vertical: true, x_expand: true, y_align: Clutter.ActorAlign.CENTER });
        const waitingInitial = !state.hasCheckedOnce && !state.busy && total === 0;
        let titleText;
        if (state.updating)
            titleText = _('Updating in Background…');
        else if (state.busy)
            titleText = _('Checking for Updates…');
        else if (waitingInitial)
            titleText = _('Check Scheduled');
        else if (total === 0)
            titleText = _('System Up to Date');
        else
            titleText = `${total} ${_('Updates Available')}`;

        titleCol.add_child(new St.Label({ text: titleText, style_class: 'refit-hero-title' }));

        const subParts = [];
        if (waitingInitial && state.nextCheckLabel)
            subParts.push(`${_('Scheduled')}: ${state.nextCheckLabel}`);
        if (hwCount > 0)
            subParts.push(`${hwCount} ${_('hardware/kernel')}`);
        if (totalBytes > 0)
            subParts.push(formatBytes(totalBytes));
        if (subParts.length === 0)
            subParts.push(state.companionAvailable ? _('Full Engine (Companion)') : _('Built-in Extension Mode'));

        const subLabel = new St.Label({ text: subParts.join(' · '), style_class: 'refit-hero-subtitle' });
        subLabel.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        titleCol.add_child(subLabel);
        row.add_child(titleCol);

        const refreshBtn = new St.Button({
            style_class: 'refit-icon-circle-btn',
            can_focus: true,
            y_align: Clutter.ActorAlign.CENTER,
            accessible_name: _('Check Now'),
            child: new St.Icon({ icon_name: 'view-refresh-symbolic', icon_size: 15 }),
        });
        refreshBtn.connect('clicked', () => this._actions.onRefresh?.());
        row.add_child(refreshBtn);

        return row;
    }

    _buildScrollList(items) {
        const _ = this._;
        const scroll = new St.ScrollView({
            style_class: 'refit-list-scroll',
            hscrollbar_policy: St.PolicyType.NEVER,
            vscrollbar_policy: St.PolicyType.AUTOMATIC,
            overlay_scrollbars: true,
            x_expand: true,
        });

        const listCard = createBox({ vertical: true, style_class: 'refit-list-card', x_expand: true });
        const maxRows = this._settings.get_int('popover-max-items') || MAX_RENDERED_ROWS;
        const shown = items.slice(0, maxRows);

        for (const item of shown) {
            const row = createBox({ style_class: 'refit-pkg-row', x_expand: true });

            const icon = new St.Icon({
                gicon: safeGIcon(item.iconName),
                icon_size: 22,
                y_align: Clutter.ActorAlign.CENTER,
            });
            row.add_child(icon);

            const infoCol = createBox({ vertical: true, x_expand: true, y_align: Clutter.ActorAlign.CENTER });
            const nameLabel = new St.Label({
                text: item.displayName || item.rawName,
                style_class: 'refit-pkg-name',
            });
            nameLabel.clutter_text.ellipsize = Pango.EllipsizeMode.END;
            infoCol.add_child(nameLabel);

            const subText = item.summary || `${item.rawName} · ${item.provider}`;
            const subLabel = new St.Label({ text: subText, style_class: 'refit-pkg-sub' });
            subLabel.clutter_text.ellipsize = Pango.EllipsizeMode.END;
            infoCol.add_child(subLabel);
            row.add_child(infoCol);

            // Compact version diff column on the right
            const verCol = createBox({
                vertical: true,
                style_class: 'refit-pkg-ver-box',
                y_align: Clutter.ActorAlign.CENTER,
                x_align: Clutter.ActorAlign.END,
            });

            if (item.urgency === 'critical_hardware' || item.urgency === 'critical_kernel') {
                verCol.add_child(new St.Label({
                    text: _('Hardware'),
                    style_class: 'refit-pkg-tag-hw',
                    x_align: Clutter.ActorAlign.END,
                }));
            }

            if (item.newVersion) {
                const newVer = new St.Label({
                    text: item.newVersion,
                    style_class: 'refit-pkg-ver-new',
                    x_align: Clutter.ActorAlign.END,
                });
                newVer.clutter_text.ellipsize = Pango.EllipsizeMode.END;
                verCol.add_child(newVer);
            }
            if (item.currentVersion) {
                const oldVer = new St.Label({
                    text: item.currentVersion,
                    style_class: 'refit-pkg-ver-old',
                    x_align: Clutter.ActorAlign.END,
                });
                oldVer.clutter_text.ellipsize = Pango.EllipsizeMode.END;
                verCol.add_child(oldVer);
            }

            row.add_child(verCol);
            listCard.add_child(row);
        }

        if (items.length > maxRows) {
            const more = new St.Label({
                text: `+ ${items.length - maxRows} ${_('more updates…')}`,
                style_class: 'refit-pkg-sub',
                x_align: Clutter.ActorAlign.CENTER,
            });
            listCard.add_child(more);
        }

        scroll.set_child(listCard);
        return scroll;
    }

    _buildActions(state) {
        const _ = this._;
        const stack = createBox({ vertical: true, style_class: 'refit-actions-stack', x_expand: true });

        const silentBtn = new St.Button({
            style_class: 'refit-btn-primary',
            can_focus: true,
            reactive: !state.updating,
            x_expand: true,
            accessible_name: _('Check & Update'),
            child: makeButtonContent(
                'software-update-available-symbolic',
                state.updating ? _('Checking & Updating…') : _('Check & Update')
            ),
        });
        silentBtn.connect('clicked', () => {
            this._menu.close();
            this._actions.onSilent?.();
        });
        stack.add_child(silentBtn);

        const secRow = createBox({ style_class: 'refit-actions-secondary', x_expand: true });

        const guiBtn = new St.Button({
            style_class: 'refit-btn-secondary',
            can_focus: true,
            x_expand: true,
            accessible_name: _('Open Refit'),
            child: makeButtonContent('application-x-executable-symbolic', _('Open Refit')),
        });
        guiBtn.connect('clicked', () => {
            this._menu.close();
            this._actions.onGui?.();
        });

        const termBtn = new St.Button({
            style_class: 'refit-btn-secondary',
            can_focus: true,
            x_expand: true,
            accessible_name: _('Terminal'),
            child: makeButtonContent('utilities-terminal-symbolic', _('Terminal')),
        });
        termBtn.connect('clicked', () => {
            this._menu.close();
            this._actions.onTerminal?.();
        });

        secRow.add_child(guiBtn);
        secRow.add_child(termBtn);
        stack.add_child(secRow);
        return stack;
    }

    _buildFooter(state) {
        const _ = this._;
        const row = createBox({ style_class: 'refit-footer-row', x_expand: true });

        const mode = state.companionAvailable ? _('Full Engine') : _('Built-in Mode');
        const parts = [];
        if (state.lastCheckedLabel)
            parts.push(`${_('Last')}: ${state.lastCheckedLabel}`);
        if (state.nextCheckLabel && this._settings.get_boolean('show-next-check-time'))
            parts.push(`${_('Next')}: ${state.nextCheckLabel}`);
        parts.push(mode);

        const metaLabel = new St.Label({
            text: parts.join(' · '),
            style_class: 'refit-footer-meta',
            x_expand: true,
            y_align: Clutter.ActorAlign.CENTER,
        });
        metaLabel.clutter_text.ellipsize = Pango.EllipsizeMode.END;
        row.add_child(metaLabel);

        const prefsBtn = new St.Button({
            style_class: 'refit-footer-link',
            can_focus: true,
            accessible_name: _('Settings'),
            child: makeButtonContent('emblem-system-symbolic', _('Settings')),
        });
        prefsBtn.connect('clicked', () => {
            this._menu.close();
            this._actions.onPrefs?.();
        });
        row.add_child(prefsBtn);
        return row;
    }
}

export const RefitPanelIndicator = GObject.registerClass(
class RefitPanelIndicator extends PanelMenu.Button {
    _init(extensionDir, settings, actions, gettext) {
        super._init(0.5, 'Refit Updates');
        this._settings = settings;
        this._popover = new RefitPopoverController(extensionDir, this.menu, settings, actions, gettext);

        const iconPath = `${extensionDir}/icons/hicolor/scalable/status/refit-updates-symbolic.svg`;
        const critPath = `${extensionDir}/icons/hicolor/scalable/status/refit-critical-symbolic.svg`;
        this._defaultIcon = Gio.icon_new_for_string(iconPath);
        this._criticalIcon = Gio.icon_new_for_string(critPath);

        this._box = createBox({ style_class: 'refit-panel-box' });
        this._icon = new St.Icon({
            gicon: this._defaultIcon,
            style_class: 'system-status-icon',
        });
        this._countLabel = new St.Label({
            text: '',
            style_class: 'refit-panel-count',
            y_align: Clutter.ActorAlign.CENTER,
            visible: false,
        });
        this._criticalDot = new St.Widget({
            style_class: 'refit-panel-dot-critical',
            y_align: Clutter.ActorAlign.CENTER,
            visible: false,
        });

        this._box.add_child(this._icon);
        this._box.add_child(this._countLabel);
        this._box.add_child(this._criticalDot);
        this.add_child(this._box);

        this.visible = !this._settings.get_boolean('hide-when-up-to-date');
    }

    updateState(state) {
        const total = (state.items ?? []).length;
        const hasCritical = (state.items ?? []).some(
            i => i.urgency === 'critical_hardware' || i.urgency === 'critical_kernel'
        );
        const hideWhenEmpty = this._settings.get_boolean('hide-when-up-to-date');
        const showBadge = this._settings.get_boolean('show-count-badge');
        const waitingInitial = !state.hasCheckedOnce && !state.busy && total === 0;

        this.visible = !hideWhenEmpty || total > 0 || state.busy || state.updating || state.rebootRequired;
        this._countLabel.visible = showBadge && total > 0;
        this._countLabel.text = total > 0 ? String(total) : '';
        const isUrgent = hasCritical || Boolean(state.rebootRequired);
        this._icon.gicon = isUrgent ? this._criticalIcon : this._defaultIcon;
        this._criticalDot.visible = this._settings.get_boolean('show-critical-dot') && isUrgent;

        if (state.busy || state.updating || waitingInitial)
            this._icon.add_style_class_name('refit-panel-busy');
        else
            this._icon.remove_style_class_name('refit-panel-busy');

        this._popover.render(state);
    }

    destroy() {
        this._popover?.destroy();
        super.destroy();
    }
});

export const RefitQuickIndicator = GObject.registerClass(
class RefitQuickIndicator extends QuickSettings.SystemIndicator {
    _init(extensionDir, settings, actions, gettext) {
        super._init();
        this._settings = settings;
        this._gettext = gettext;

        const iconPath = `${extensionDir}/icons/hicolor/scalable/status/refit-updates-symbolic.svg`;
        this._indicator = this._addIndicator();
        this._indicator.gicon = Gio.icon_new_for_string(iconPath);
        this._indicator.visible = false;

        this._toggle = new QuickSettings.QuickMenuToggle({
            title: gettext('Updates'),
            gicon: Gio.icon_new_for_string(iconPath),
            toggleMode: false,
        });
        this._toggle.visible = true;
        this._popover = new RefitPopoverController(extensionDir, this._toggle.menu, settings, actions, gettext, true);
        this._toggle.connect('clicked', () => this._toggle.menu.toggle());
        this.quickSettingsItems.push(this._toggle);
    }

    updateState(state) {
        const _ = this._gettext;
        const total = (state.items ?? []).length;
        // Top bar status icon stays zero-noise; Quick Settings toggle is always reachable immediately
        this._indicator.visible = total > 0 || Boolean(state.rebootRequired);
        this._toggle.visible = true;

        if (state.updating) {
            this._toggle.subtitle = _('Updating…');
        } else if (state.busy) {
            this._toggle.subtitle = _('Checking…');
        } else if (total > 0) {
            this._toggle.subtitle = `${total} ${_('available')}`;
        } else if (!state.hasCheckedOnce && state.nextCheckLabel) {
            this._toggle.subtitle = `${_('Check')}: ${state.nextCheckLabel}`;
        } else if (state.rebootRequired) {
            this._toggle.subtitle = _('Restart required');
        } else {
            this._toggle.subtitle = _('Up to date');
        }

        this._popover.render(state);
    }

    destroy() {
        this._popover?.destroy();
        for (const item of this.quickSettingsItems)
            item.destroy();
        super.destroy();
    }
});
