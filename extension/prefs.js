// SPDX-License-Identifier: GPL-3.0-or-later
// Refit Extension Preferences — Comprehensive 4-Page Libadwaita Settings & Engine Diagnostics Center
// Strictly zero GNOME Shell imports (100% EGO compliant).

import Adw from 'gi://Adw';
import Gdk from 'gi://Gdk';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk';

import { ExtensionPreferences, gettext as _ } from 'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';

const PREFS_CSS = `
.refit-prefs-hero {
    border-radius: 16px;
    padding: 18px 20px;
    background-color: alpha(var(--accent-bg-color), 0.12);
    border: 1px solid alpha(var(--accent-bg-color), 0.28);
}
.refit-prefs-hero-icon {
    border-radius: 99px;
    padding: 10px;
    background-color: alpha(var(--accent-bg-color), 0.22);
    color: var(--accent-color);
}
.refit-prefs-pill-ok {
    border-radius: 99px;
    padding: 3px 10px;
    font-size: 0.80em;
    font-weight: 700;
    background-color: alpha(var(--accent-bg-color), 0.20);
    color: var(--accent-color);
}
.refit-prefs-pill-warn {
    border-radius: 99px;
    padding: 3px 10px;
    font-size: 0.80em;
    font-weight: 700;
    background-color: alpha(@warning_bg_color, 0.20);
    color: @warning_color;
}
.refit-prefs-pill-muted {
    border-radius: 99px;
    padding: 3px 10px;
    font-size: 0.80em;
    font-weight: 600;
    background-color: alpha(currentColor, 0.08);
    opacity: 0.65;
}
`;

const esc = s => GLib.markup_escape_text(String(s ?? ''), -1);

function ensurePrefsCss() {
    const display = Gdk.Display.get_default();
    if (!display)
        return;
    const provider = new Gtk.CssProvider();
    provider.load_from_string(PREFS_CSS);
    Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}

function makePill(kind, text) {
    const cls = kind === 'ok'
        ? 'refit-prefs-pill-ok'
        : (kind === 'warn' ? 'refit-prefs-pill-warn' : 'refit-prefs-pill-muted');
    return new Gtk.Label({
        label: text,
        valign: Gtk.Align.CENTER,
        css_classes: [cls],
    });
}

function findBin(name) {
    const inPath = GLib.find_program_in_path(name);
    if (inPath)
        return inPath;
    const home = GLib.get_home_dir();
    for (const dir of [
        `${home}/.local/bin`,
        `${home}/.bun/bin`,
        `${home}/.cargo/bin`,
        `${home}/.local/share/pnpm`,
        `${home}/.local/share/mise/shims`,
        `${home}/.volta/bin`,
        `${home}/.asdf/bin`,
        `${home}/.deno/bin`,
        `${home}/.dotnet/tools`,
        `${home}/.config/composer/vendor/bin`,
        '/home/linuxbrew/.linuxbrew/bin',
        '/nix/var/nix/profiles/default/bin',
        '/usr/local/bin',
        '/usr/local/libexec',
        '/usr/bin',
        '/sbin',
        '/run/current-system/sw/bin',
    ]) {
        const cand = `${dir}/${name}`;
        if (GLib.file_test(cand, GLib.FileTest.IS_EXECUTABLE))
            return cand;
    }
    return null;
}

const ALL_42_PROVIDERS = [
    ['pacman', 'Pacman (Arch / CachyOS / Manjaro)', ['checkupdates', 'pacman']],
    ['paru', 'Paru (AUR)', ['paru']],
    ['yay', 'Yay (AUR)', ['yay']],
    ['pikaur', 'Pikaur (AUR)', ['pikaur']],
    ['apt', 'APT (Debian / Ubuntu / Mint)', ['apt', 'apt-get']],
    ['dnf5', 'DNF5 (Fedora / Nobara)', ['dnf5']],
    ['dnf', 'DNF4 / YUM (RHEL / Alma / Rocky)', ['dnf']],
    ['rpm-ostree', 'rpm-ostree (Silverblue / Bazzite)', ['rpm-ostree']],
    ['bootc', 'bootc (Bootable Containers)', ['bootc']],
    ['zypper', 'Zypper (openSUSE)', ['zypper']],
    ['xbps', 'XBPS (Void Linux)', ['xbps-install']],
    ['apk', 'APK (Alpine / Chimera)', ['apk']],
    ['emerge', 'Portage / Emerge (Gentoo)', ['emerge']],
    ['eopkg', 'eopkg (Solus)', ['eopkg']],
    ['nixos', 'NixOS (nixos-rebuild)', ['nixos-rebuild']],
    ['flatpak', 'Flatpak', ['flatpak']],
    ['flatpak-unused', 'Flatpak Unused Runtimes Hygiene', ['flatpak']],
    ['snap', 'Snap (snapd Socket)', ['snap']],
    ['brew', 'Homebrew / Linuxbrew', ['brew']],
    ['nix', 'Nix User Profile', ['nix', 'nix-env']],
    ['guix', 'GNU Guix', ['guix']],
    ['appimage', 'AppImage', ['appimageupdatetool']],
    ['widevine', 'Browser Widevine CDM Updater', ['helium-widevine-update']],
    ['mise', 'mise (Polyglot Runtime Manager)', ['mise']],
    ['asdf', 'asdf-vm', ['asdf']],
    ['rustup', 'Rustup (Rust Toolchain)', ['rustup']],
    ['volta', 'Volta (JS Toolchain)', ['volta']],
    ['bun', 'Bun (Global Packages)', ['bun']],
    ['npm', 'npm (Global Node Packages)', ['npm']],
    ['pnpm', 'pnpm (Global Node Packages)', ['pnpm']],
    ['yarn', 'Yarn Global', ['yarn']],
    ['deno', 'Deno Runtime', ['deno']],
    ['cargo', 'Cargo (Crates.io Binaries)', ['cargo']],
    ['uv', 'uv (Python Isolated Tools)', ['uv']],
    ['pipx', 'pipx (Python CLI Apps)', ['pipx']],
    ['conda', 'Conda / Mamba / Micromamba', ['micromamba', 'mamba', 'conda']],
    ['gem', 'RubyGems', ['gem']],
    ['composer', 'Composer Global (PHP)', ['composer']],
    ['dotnet', '.NET Global Tools', ['dotnet']],
    ['fwupd', 'fwupd / LVFS (Hardware Firmware)', ['fwupdmgr']],
    ['hatter', 'Hatter Atomic Icon Engine (hatter-update)', ['hatter-update']],
    ['desktop-themes', 'Universal Icon, Xcursor, Theme & Font Engine', ['gsettings', 'fc-match']],
];

function loadCompanionSettings() {
    const path = `${GLib.get_user_config_dir()}/refit/settings.json`;
    const defaults = {
        disabled_providers: [],
        check_active_icon_theme: true,
        check_active_cursor_theme: true,
        check_active_gtk_shell_theme: true,
        check_active_fonts: true,
        check_hardware_peripherals: true,
        check_missing_drivers: true,
        check_system_harmony: true,
        disabled_harmony_rules: [],
        max_parallel_workers: 4,
        custom_theme_urls: {},
        pinned_package_ids: [],
    };
    try {
        if (GLib.file_test(path, GLib.FileTest.IS_REGULAR)) {
            const [ok, bytes] = GLib.file_get_contents(path);
            if (ok)
                return { ...defaults, ...JSON.parse(new TextDecoder().decode(bytes)) };
        }
    } catch {
        // Ignore malformed JSON
    }
    return defaults;
}

function saveCompanionSettings(cfg) {
    try {
        const dir = `${GLib.get_user_config_dir()}/refit`;
        GLib.mkdir_with_parents(dir, 0o700);
        GLib.file_set_contents(`${dir}/settings.json`, JSON.stringify(cfg, null, 2));
    } catch {
        // Ignore
    }
}

function findDbusServiceFile() {
    const home = GLib.get_home_dir();
    const candidates = [
        `${home}/.local/share/dbus-1/services/dev.mo4tal.Refit.service`,
        '/usr/local/share/dbus-1/services/dev.mo4tal.Refit.service',
        '/usr/share/dbus-1/services/dev.mo4tal.Refit.service',
    ];
    for (const path of candidates) {
        if (GLib.file_test(path, GLib.FileTest.IS_REGULAR)) {
            let execLine = '';
            try {
                const [ok, bytes] = GLib.file_get_contents(path);
                if (ok) {
                    const txt = new TextDecoder().decode(bytes);
                    const m = txt.match(/^Exec=(.+)$/m);
                    if (m)
                        execLine = m[1].trim();
                }
            } catch {
                // Ignore
            }
            return { path, execLine };
        }
    }
    return null;
}

function openPathInFileManager(path) {
    try {
        GLib.mkdir_with_parents(path, 0o700);
        Gio.AppInfo.launch_default_for_uri(GLib.filename_to_uri(path, null), null);
    } catch {
        // Ignore
    }
}

export default class RefitPreferences extends ExtensionPreferences {
    fillPreferencesWindow(window) {
        ensurePrefsCss();

        const settings = this.getSettings();
        window.set_default_size(760, 720);
        window.set_search_enabled(true);

        const home = GLib.get_home_dir();
        const detectedOs = ['checkupdates', 'pacman', 'dnf5', 'dnf', 'rpm-ostree', 'apt', 'zypper', 'xbps-install', 'apk']
            .map(c => ({ cmd: c, path: findBin(c) }))
            .filter(x => x.path);
        const detectedAur = ['paru', 'yay', 'pikaur'].map(c => ({ cmd: c, path: findBin(c) })).filter(x => x.path);
        const detectedDev = ['bun', 'npm', 'pnpm', 'cargo', 'rustup', 'uv', 'pipx', 'brew', 'mise']
            .map(c => ({ cmd: c, path: findBin(c) }))
            .filter(x => x.path);
        const flatpakPath = findBin('flatpak');
        const hasSnap = GLib.file_test('/run/snapd.socket', GLib.FileTest.EXISTS);
        const fwupdPath = findBin('fwupdmgr');
        const activeCount = [
            detectedOs.length > 0,
            detectedAur.length > 0,
            Boolean(fwupdPath),
            Boolean(flatpakPath),
            hasSnap,
            detectedDev.length > 0,
        ].filter(Boolean).length;

        // ===================================================================
        // PAGE 1: GENERAL, NOTIFICATIONS & PERFORMANCE TUNING
        // ===================================================================
        const generalPage = new Adw.PreferencesPage({
            title: _('General'),
            icon_name: 'preferences-system-symbolic',
        });

        // Hero Card with Official Refit Brand Logo
        const heroGroup = new Adw.PreferencesGroup();
        const heroBox = new Gtk.Box({
            orientation: Gtk.Orientation.HORIZONTAL,
            spacing: 14,
            css_classes: ['refit-prefs-hero'],
        });
        const logoPath = `${this.path}/icons/hicolor/scalable/apps/dev.mo4tal.Refit.Gui.svg`;
        const heroLogo = GLib.file_test(logoPath, GLib.FileTest.IS_REGULAR)
            ? new Gtk.Image({
                gicon: Gio.FileIcon.new(Gio.File.new_for_path(logoPath)),
                pixel_size: 46,
                valign: Gtk.Align.CENTER,
            })
            : new Gtk.Image({
                icon_name: 'dev.mo4tal.Refit.Gui',
                pixel_size: 44,
                valign: Gtk.Align.CENTER,
                css_classes: ['refit-prefs-hero-icon'],
            });
        heroBox.append(heroLogo);
        const heroText = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 3,
            hexpand: true,
            valign: Gtk.Align.CENTER,
        });
        heroText.append(new Gtk.Label({ label: 'Refit', halign: Gtk.Align.START, css_classes: ['title-2'] }));
        heroText.append(new Gtk.Label({
            label: `${activeCount} ${_('active update sources detected on this system')}`,
            halign: Gtk.Align.START,
            wrap: true,
            css_classes: ['dim-label', 'caption'],
        }));
        const heroModePill = makePill('muted', _('Built-in Mode'));
        heroBox.append(heroText);
        heroBox.append(heroModePill);
        heroGroup.add(heroBox);
        generalPage.add(heroGroup);

        // Notification Policy
        const notifGroup = new Adw.PreferencesGroup({
            title: _('Notification Policy'),
            description: _('All package managers share a single consolidated notification with Silent, GUI, and Terminal actions.'),
        });

        const thresholdRow = new Adw.SpinRow({
            title: _('Minimum Update Threshold'),
            subtitle: _('Stay silent when fewer than this many standard updates are waiting'),
            adjustment: new Gtk.Adjustment({ lower: 1, upper: 100, step_increment: 1 }),
        });
        settings.bind('min-notification-threshold', thresholdRow, 'value', Gio.SettingsBindFlags.DEFAULT);
        notifGroup.add(thresholdRow);

        const hwRow = new Adw.SwitchRow({
            use_markup: false,
            title: _('Always Notify Hardware & Kernel Updates'),
            subtitle: _('Notify immediately for firmware (fwupd), kernel, and critical driver updates regardless of count'),
        });
        settings.bind('always-notify-hardware', hwRow, 'active', Gio.SettingsBindFlags.DEFAULT);
        notifGroup.add(hwRow);

        const secRow = new Adw.SwitchRow({
            title: _('Always Notify Security Advisories'),
            subtitle: _('Bypass threshold whenever security advisories (CVE) are detected'),
        });
        settings.bind('always-notify-security', secRow, 'active', Gio.SettingsBindFlags.DEFAULT);
        notifGroup.add(secRow);

        const urgChoices = ['low', 'normal', 'high'];
        const urgRow = new Adw.ComboRow({
            title: _('Notification Priority'),
            subtitle: _('Controls how prominently GNOME Shell presents the update banner'),
            model: Gtk.StringList.new([_('Low (Silent Tray)'), _('Normal (Standard Banner)'), _('High (Persistent)')]),
        });
        const syncUrgRow = () => {
            const idx = Math.max(0, urgChoices.indexOf(settings.get_string('notification-urgency')));
            if (urgRow.selected !== idx)
                urgRow.selected = idx;
        };
        syncUrgRow();
        urgRow.connect('notify::selected', () => {
            const next = urgChoices[urgRow.selected] ?? 'normal';
            if (settings.get_string('notification-urgency') !== next)
                settings.set_string('notification-urgency', next);
        });
        const urgSettingsId = settings.connect('changed::notification-urgency', syncUrgRow);
        window.connect('close-request', () => {
            settings.disconnect(urgSettingsId);
            return false;
        });
        notifGroup.add(urgRow);
        generalPage.add(notifGroup);

        // Smart Boot Gate & Performance
        const gateGroup = new Adw.PreferencesGroup({
            title: esc(_('Smart Boot Gate & Performance Tuning')),
            description: esc(_('Fine-tune startup delay, CPU load ceiling, and background concurrency to guarantee zero desktop stutter.')),
        });

        const bootDelayRow = new Adw.SpinRow({
            title: _('Startup Delay (seconds)'),
            subtitle: _('Wait after login before performing the first automatic check'),
            adjustment: new Gtk.Adjustment({ lower: 5, upper: 600, step_increment: 5 }),
        });
        settings.bind('boot-delay-seconds', bootDelayRow, 'value', Gio.SettingsBindFlags.DEFAULT);
        gateGroup.add(bootDelayRow);

        const intervalRow = new Adw.SpinRow({
            title: _('Periodic Re-check Interval (minutes)'),
            subtitle: _('Set to 0 to check only once after startup'),
            adjustment: new Gtk.Adjustment({ lower: 0, upper: 10080, step_increment: 30 }),
        });
        settings.bind('check-interval-minutes', intervalRow, 'value', Gio.SettingsBindFlags.DEFAULT);
        gateGroup.add(intervalRow);

        const loadRow = new Adw.SpinRow({
            title: _('CPU Load Ceiling (%)'),
            subtitle: _('Defer automatic checks when 1-minute system load exceeds this percentage of CPU cores'),
            adjustment: new Gtk.Adjustment({ lower: 20, upper: 100, step_increment: 5 }),
        });
        settings.bind('load-threshold-percent', loadRow, 'value', Gio.SettingsBindFlags.DEFAULT);
        gateGroup.add(loadRow);

        const concRow = new Adw.SpinRow({
            title: _('Max Concurrent Provider Checks'),
            subtitle: _('Lower values (1–2) minimize disk I/O spikes; higher values (3–4) finish slightly faster'),
            adjustment: new Gtk.Adjustment({ lower: 1, upper: 4, step_increment: 1 }),
        });
        settings.bind('max-concurrent-checks', concRow, 'value', Gio.SettingsBindFlags.DEFAULT);
        gateGroup.add(concRow);

        for (const [key, title, subtitle] of [
            ['skip-on-metered', _('Pause on Metered Connections'), _('Skip automatic checks over mobile hotspots')],
            ['skip-on-power-saver', _('Pause on Power Saver'), _('Respect battery and Power Saver profile')],
            ['skip-on-fullscreen', _('Defer While Fullscreen'), _('Avoid checks and notifications during games or fullscreen videos')],
        ]) {
            const row = new Adw.SwitchRow({ title, subtitle });
            settings.bind(key, row, 'active', Gio.SettingsBindFlags.DEFAULT);
            gateGroup.add(row);
        }

        generalPage.add(gateGroup);
        window.add(generalPage);

        // ===================================================================
        // PAGE 2: APPEARANCE, POPOVER & TERMINAL
        // ===================================================================
        const appearancePage = new Adw.PreferencesPage({
            title: _('Appearance'),
            icon_name: 'preferences-desktop-appearance-symbolic',
        });

        const indicatorGroup = new Adw.PreferencesGroup({
            title: esc(_('Indicator & Shell Placement')),
            description: esc(_('Automatically follows Light/Dark shell themes and your GNOME Accent Color.')),
        });

        const placementRow = new Adw.ComboRow({
            title: _('Indicator Placement'),
            subtitle: _('Place in the top bar or keep inside the Quick Settings drawer'),
            model: Gtk.StringList.new([_('Top Bar'), _('Quick Settings')]),
        });
        placementRow.selected = settings.get_string('indicator-placement') === 'quick-settings' ? 1 : 0;
        placementRow.connect('notify::selected', () => {
            settings.set_string('indicator-placement', placementRow.selected === 1 ? 'quick-settings' : 'panel');
        });
        indicatorGroup.add(placementRow);

        const posChoices = ['right', 'center', 'left'];
        const posRow = new Adw.ComboRow({
            title: _('Top Bar Alignment'),
            subtitle: _('Where Refit appears when placed in the top bar'),
            model: Gtk.StringList.new([_('Right (System Area)'), _('Center (Clock Area)'), _('Left (Activities Area)')]),
        });
        posRow.selected = Math.max(0, posChoices.indexOf(settings.get_string('panel-position')));
        posRow.connect('notify::selected', () => {
            settings.set_string('panel-position', posChoices[posRow.selected] ?? 'right');
        });
        indicatorGroup.add(posRow);

        for (const [key, title, subtitle] of [
            ['hide-when-up-to-date', _('Hide Top Bar Icon When Up to Date'), _('Keep the top bar completely clean when no updates are waiting')],
            ['show-count-badge', _('Show Compact Update Count'), _('Display tabular numeric badge next to the status icon')],
            ['show-critical-dot', _('Highlight Hardware / Kernel Updates'), _('Display a subtle amber dot when firmware or kernel updates are ready')],
        ]) {
            const row = new Adw.SwitchRow({ title, subtitle });
            settings.bind(key, row, 'active', Gio.SettingsBindFlags.DEFAULT);
            indicatorGroup.add(row);
        }
        appearancePage.add(indicatorGroup);

        const popoverGroup = new Adw.PreferencesGroup({
            title: esc(_('Popover Layout & Density')),
            description: esc(_('Customize what appears inside the quick dropdown menu.')),
        });

        const maxRowsSpin = new Adw.SpinRow({
            title: _('Maximum Preview Rows'),
            subtitle: _('Maximum number of packages rendered inside the scrollable popover list'),
            adjustment: new Gtk.Adjustment({ lower: 6, upper: 60, step_increment: 2 }),
        });
        settings.bind('popover-max-items', maxRowsSpin, 'value', Gio.SettingsBindFlags.DEFAULT);
        popoverGroup.add(maxRowsSpin);

        for (const [key, title, subtitle] of [
            ['show-filter-pills', _('Show Category Filter Pills'), _('Allow filtering All / Hardware / System / Apps / Dev inside the popover')],
            ['show-next-check-time', _('Show Next Check Schedule in Footer'), _('Display both last checked time and next scheduled check time')],
        ]) {
            const row = new Adw.SwitchRow({ title, subtitle });
            settings.bind(key, row, 'active', Gio.SettingsBindFlags.DEFAULT);
            popoverGroup.add(row);
        }
        appearancePage.add(popoverGroup);

        const termCandidates = ['xdg-terminal-exec', 'ptyxis', 'kgx', 'ghostty', 'gnome-terminal', 'alacritty', 'kitty', 'konsole'];
        const detectedTermPath = termCandidates.map(findBin).find(Boolean) ?? null;
        const termGroup = new Adw.PreferencesGroup({
            title: _('Terminal Integration'),
            description: detectedTermPath
                ? `${_('Auto-detected terminal')}: ${detectedTermPath}`
                : _('No supported terminal detected in PATH; specify a custom executable below.'),
        });

        const termRow = new Adw.EntryRow({
            title: _('Custom Terminal Executable (optional)'),
            show_apply_button: true,
        });
        termRow.set_text(settings.get_string('terminal-command'));
        termRow.connect('apply', () => settings.set_string('terminal-command', termRow.get_text().trim()));
        termGroup.add(termRow);
        appearancePage.add(termGroup);

        window.add(appearancePage);

        // ===================================================================
        // PAGE 3: PROVIDERS, HARDWARE PATTERNS & NAME OVERRIDES
        // ===================================================================
        const providersPage = new Adw.PreferencesPage({
            title: _('Providers'),
            icon_name: 'system-software-install-symbolic',
        });

        const srcGroup = new Adw.PreferencesGroup({
            title: _('Detected Package Managers'),
            description: _('Each detected source shows its exact binary/socket path. Duplicate OS providers are automatically deduplicated.'),
        });

        const rows = [
            ['enable-os-packages', 'package-x-generic-symbolic', _('Operating System Packages'), detectedOs.length ? detectedOs.map(x => `${x.cmd} (${x.path})`).slice(0, 2).join(', ') : 'PackageKit D-Bus fallback', detectedOs.length > 0],
            ['enable-aur', 'system-software-install-symbolic', _('AUR Helpers'), detectedAur.length ? detectedAur.map(x => `${x.cmd} (${x.path})`).join(', ') : _('Not installed'), detectedAur.length > 0],
            ['enable-firmware', 'computer-symbolic', _('Hardware Firmware (fwupd)'), fwupdPath || _('fwupd D-Bus'), Boolean(fwupdPath)],
            ['enable-flatpak', 'application-x-executable-symbolic', _('Flatpak'), flatpakPath || _('Not installed'), Boolean(flatpakPath)],
            ['enable-snap', 'drive-harddisk-symbolic', _('Snap'), hasSnap ? '/run/snapd.socket' : _('Not installed'), hasSnap],
            ['enable-dev-tools', 'utilities-terminal-symbolic', _('Developer Ecosystems'), detectedDev.length ? detectedDev.map(x => x.cmd).join(', ') : _('Not installed'), detectedDev.length > 0],
        ];

        for (const [key, iconName, title, subtitle, detected] of rows) {
            const row = new Adw.SwitchRow({ use_markup: false, title, subtitle });
            row.add_prefix(new Gtk.Image({ icon_name: iconName, valign: Gtk.Align.CENTER }));
            row.add_suffix(makePill(detected ? 'ok' : 'muted', detected ? _('Detected') : _('Inactive')));
            settings.bind(key, row, 'active', Gio.SettingsBindFlags.DEFAULT);
            srcGroup.add(row);
        }
        providersPage.add(srcGroup);

        // Deep Subsystem Toggles + Individual 42-Provider Matrix (Synced with ~/.config/refit/settings.json)
        const compCfg = loadCompanionSettings();
        const deepGroup = new Adw.PreferencesGroup({
            title: esc(_('Active Themes, Wired/Wireless Hardware & System Harmony')),
            description: esc(_('Choose which inspection layers and installed package managers Refit checks automatically.')),
        });

        for (const [field, title, subtitle] of [
            ['check_active_icon_theme', _('Watch Active Icon Theme'), _('Check package or Git updates for your currently selected icon pack')],
            ['check_active_cursor_theme', _('Watch Active Cursor Theme'), _('Check updates for your active pointer/cursor pack')],
            ['check_active_gtk_shell_theme', _('Watch Active GTK & Shell Themes'), _('Check updates for your active application and shell themes')],
            ['check_active_fonts', _('Watch Active System Fonts'), _('Verify and check updates for your active UI and monospace fonts')],
            ['check_hardware_peripherals', _('Analyze Wired, 2.4GHz Wireless & Bluetooth Devices'), _('Inspect PCIe, wired USB, 2.4GHz dongles, and Bluetooth peripherals')],
            ['check_missing_drivers', _('Detect Missing Kernel, Vulkan & VA-API Drivers'), _('Identify unbound hardware and missing graphics/microcode packages')],
            ['check_system_harmony', _('System Harmony & High-Hz (165Hz+) Continuity'), _('Verify GDM login refresh rate sync, GTK4/Wayland frame clock, Flatpak themes, and boot integrity')],
        ]) {
            const sw = new Adw.SwitchRow({
                use_markup: false,
                title,
                subtitle,
                active: Boolean(compCfg[field]),
            });
            sw.connect('notify::active', () => {
                compCfg[field] = sw.active;
                saveCompanionSettings(compCfg);
            });
            deepGroup.add(sw);
        }

        const catalogExpander = new Adw.ExpanderRow({
            use_markup: false,
            title: _('Individual Package Manager Controls (42 Supported)'),
            subtitle: _('Installed sources appear first and can be toggled individually'),
        });
        const disabledSet = new Set(compCfg.disabled_providers ?? []);
        const resolvedList = ALL_42_PROVIDERS.map(([pid, pname, pbins]) => {
            const resolvedPath = pid === 'snap'
                ? (GLib.file_test('/run/snapd.socket', GLib.FileTest.EXISTS) ? '/run/snapd.socket' : null)
                : pbins.map(findBin).find(Boolean) ?? null;
            return { pid, pname, resolvedPath };
        });
        resolvedList.sort((a, b) => Number(Boolean(b.resolvedPath)) - Number(Boolean(a.resolvedPath)));
        for (const { pid, pname, resolvedPath } of resolvedList) {
            if (resolvedPath) {
                const sw = new Adw.SwitchRow({
                    use_markup: false,
                    title: pname,
                    subtitle: resolvedPath,
                    active: !disabledSet.has(pid),
                });
                sw.add_suffix(makePill('ok', _('Detected')));
                sw.connect('notify::active', () => {
                    if (sw.active)
                        disabledSet.delete(pid);
                    else
                        disabledSet.add(pid);
                    compCfg.disabled_providers = [...disabledSet];
                    saveCompanionSettings(compCfg);
                });
                catalogExpander.add_row(sw);
            } else {
                const row = new Adw.ActionRow({
                    use_markup: false,
                    title: pname,
                    subtitle: _('Not installed on this machine — automatically detected if installed later'),
                });
                row.add_suffix(makePill('muted', _('Not installed')));
                catalogExpander.add_row(row);
            }
        }
        deepGroup.add(catalogExpander);
        providersPage.add(deepGroup);

        // Custom Theme / Cursor Upstream URL Mappings (custom_theme_urls in settings.json)
        const themeUrlGroup = new Adw.PreferencesGroup({
            title: esc(_('Custom Icon & Cursor Upstream Repositories')),
            description: esc(_('Link any local icon or cursor folder (ThemeName=https://github.com/owner/repo) for automatic release and Git updates.')),
        });
        const themeUrlExpander = new Adw.ExpanderRow({ use_markup: false, title: _('Bound Theme Repositories') });
        const themeUrlRows = [];
        const rebuildThemeUrls = () => {
            for (const r of themeUrlRows)
                themeUrlExpander.remove(r);
            themeUrlRows.length = 0;
            const entries = Object.entries(compCfg.custom_theme_urls ?? {});
            themeUrlExpander.subtitle = `${entries.length}`;
            for (const [tKey, tUrl] of entries) {
                const row = new Adw.ActionRow({ use_markup: false, title: tKey, subtitle: String(tUrl) });
                const delBtn = new Gtk.Button({ icon_name: 'user-trash-symbolic', valign: Gtk.Align.CENTER, css_classes: ['flat'] });
                delBtn.connect('clicked', () => {
                    delete compCfg.custom_theme_urls[tKey];
                    saveCompanionSettings(compCfg);
                    rebuildThemeUrls();
                });
                row.add_suffix(delBtn);
                themeUrlExpander.add_row(row);
                themeUrlRows.push(row);
            }
        };
        const addThemeUrlRow = new Adw.EntryRow({
            title: _('Bind theme (e.g. GoogleDot-Black-14=https://github.com/ful1e5/Google_Cursor)'),
            show_apply_button: true,
        });
        addThemeUrlRow.connect('apply', () => {
            const txt = addThemeUrlRow.get_text().trim();
            const eq = txt.indexOf('=');
            if (eq <= 0)
                return;
            const k = txt.slice(0, eq).trim();
            const v = txt.slice(eq + 1).trim();
            if (!k || !v.startsWith('https://'))
                return;
            compCfg.custom_theme_urls = { ...(compCfg.custom_theme_urls ?? {}), [k]: v };
            saveCompanionSettings(compCfg);
            addThemeUrlRow.set_text('');
            rebuildThemeUrls();
        });
        rebuildThemeUrls();
        themeUrlGroup.add(addThemeUrlRow);
        themeUrlGroup.add(themeUrlExpander);
        providersPage.add(themeUrlGroup);

        // Interactive Hardware Patterns
        const hwPatternsGroup = new Adw.PreferencesGroup({
            title: esc(_('Hardware & Kernel Classification')),
            description: esc(_('Packages matching these glob patterns always bypass the notification threshold and appear in the priority callout.')),
        });
        const patternsExpander = new Adw.ExpanderRow({ title: _('Priority Package Patterns') });
        const patternRows = [];

        const rebuildPatterns = () => {
            for (const r of patternRows)
                patternsExpander.remove(r);
            patternRows.length = 0;
            const current = settings.get_strv('hardware-package-patterns');
            patternsExpander.subtitle = `${current.length} ${_('active patterns')}`;
            for (const pat of current) {
                const row = new Adw.ActionRow({ title: pat });
                const delBtn = new Gtk.Button({
                    icon_name: 'user-trash-symbolic',
                    valign: Gtk.Align.CENTER,
                    css_classes: ['flat'],
                    tooltip_text: _('Remove pattern'),
                });
                delBtn.connect('clicked', () => {
                    settings.set_strv('hardware-package-patterns', settings.get_strv('hardware-package-patterns').filter(p => p !== pat));
                    rebuildPatterns();
                });
                row.add_suffix(delBtn);
                patternsExpander.add_row(row);
                patternRows.push(row);
            }
        };

        const addPatternRow = new Adw.EntryRow({
            title: _('Add pattern (e.g. amdgpu*, kernel-*)'),
            show_apply_button: true,
        });
        addPatternRow.connect('apply', () => {
            const val = addPatternRow.get_text().trim();
            if (!val)
                return;
            const current = settings.get_strv('hardware-package-patterns');
            if (!current.includes(val)) {
                settings.set_strv('hardware-package-patterns', [...current, val]);
                rebuildPatterns();
            }
            addPatternRow.set_text('');
        });

        const resetPatRow = new Adw.ActionRow({
            use_markup: false,
            title: _('Restore Default Hardware Patterns'),
            subtitle: _('Reset priority patterns back to the curated Linux kernel & driver list'),
        });
        const resetPatBtn = new Gtk.Button({ label: _('Restore'), valign: Gtk.Align.CENTER });
        resetPatBtn.connect('clicked', () => {
            settings.reset('hardware-package-patterns');
            rebuildPatterns();
        });
        resetPatRow.add_suffix(resetPatBtn);

        rebuildPatterns();
        hwPatternsGroup.add(addPatternRow);
        hwPatternsGroup.add(patternsExpander);
        hwPatternsGroup.add(resetPatRow);
        providersPage.add(hwPatternsGroup);

        // Name Overrides
        const overrideGroup = new Adw.PreferencesGroup({
            title: _('Custom Display Name Overrides'),
            description: _('Rename any package in the list using raw-package=Display Name format.'),
        });
        const overrideExpander = new Adw.ExpanderRow({ title: _('Saved Overrides') });
        const overrideRows = [];

        const rebuildOverrides = () => {
            for (const r of overrideRows)
                overrideExpander.remove(r);
            overrideRows.length = 0;
            const entries = Object.entries(settings.get_value('name-overrides').deepUnpack());
            overrideExpander.subtitle = `${entries.length} ${_('overrides')}`;
            for (const [rawKey, displayVal] of entries) {
                const row = new Adw.ActionRow({ title: displayVal, subtitle: rawKey });
                const delBtn = new Gtk.Button({ icon_name: 'user-trash-symbolic', valign: Gtk.Align.CENTER, css_classes: ['flat'] });
                delBtn.connect('clicked', () => {
                    const next = { ...settings.get_value('name-overrides').deepUnpack() };
                    delete next[rawKey];
                    settings.set_value('name-overrides', new GLib.Variant('a{ss}', next));
                    rebuildOverrides();
                });
                row.add_suffix(delBtn);
                overrideExpander.add_row(row);
                overrideRows.push(row);
            }
        };

        const addOverrideRow = new Adw.EntryRow({
            title: _('Add override (raw-name=Display Name)'),
            show_apply_button: true,
        });
        addOverrideRow.connect('apply', () => {
            const text = addOverrideRow.get_text().trim();
            const eq = text.indexOf('=');
            if (eq <= 0)
                return;
            const k = text.slice(0, eq).trim();
            const v = text.slice(eq + 1).trim();
            if (!k || !v)
                return;
            const next = { ...settings.get_value('name-overrides').deepUnpack(), [k]: v };
            settings.set_value('name-overrides', new GLib.Variant('a{ss}', next));
            addOverrideRow.set_text('');
            rebuildOverrides();
        });

        rebuildOverrides();
        overrideGroup.add(addOverrideRow);
        overrideGroup.add(overrideExpander);
        providersPage.add(overrideGroup);

        window.add(providersPage);

        // ===================================================================
        // PAGE 4: FULL ENGINE DIAGNOSTICS, LOCATIONS & ARCHITECTURE
        // ===================================================================
        const enginePage = new Adw.PreferencesPage({
            title: _('Full Engine'),
            icon_name: 'applications-system-symbolic',
        });

        const howGroup = new Adw.PreferencesGroup({
            title: _('How Full Engine Mode Works'),
            description: _('Refit works out of the box as a standalone GNOME extension. When the native Rust Refit Companion (dev.mo4tal.Refit) is installed, heavy scanning, theme updates, rollback checkpoints, and raw logs run outside GNOME Shell for zero desktop stutter.'),
        });

        const liveStatusRow = new Adw.ActionRow({
            title: _('Active Engine Mode'),
            subtitle: _('Checking Session D-Bus (dev.mo4tal.Refit)…'),
        });
        const liveStatusPill = makePill('muted', _('Checking…'));
        const recheckBtn = new Gtk.Button({
            icon_name: 'view-refresh-symbolic',
            valign: Gtk.Align.CENTER,
            css_classes: ['flat'],
            tooltip_text: _('Re-probe D-Bus status'),
        });
        liveStatusRow.add_suffix(liveStatusPill);
        liveStatusRow.add_suffix(recheckBtn);
        howGroup.add(liveStatusRow);
        enginePage.add(howGroup);

        // Detailed Component Locations
        const locGroup = new Adw.PreferencesGroup({
            title: esc(_('Installed Companion Components & Exact Paths')),
            description: esc(_('Exact filesystem locations probed by Refit on this machine.')),
        });

        const dbusFile = findDbusServiceFile();
        const refitdPath = findBin('refitd');
        const guiPath = findBin('refit-gui');
        const tuiPath = findBin('refit-tui');
        const helperPath = GLib.file_test('/usr/local/libexec/refit-helper', GLib.FileTest.IS_EXECUTABLE)
            ? '/usr/local/libexec/refit-helper'
            : null;
        const policyPath = GLib.file_test('/usr/share/polkit-1/actions/dev.mo4tal.Refit.policy', GLib.FileTest.IS_REGULAR)
            ? '/usr/share/polkit-1/actions/dev.mo4tal.Refit.policy'
            : null;

        const dbusRow = new Adw.ActionRow({
            title: _('D-Bus Activation File'),
            subtitle: dbusFile
                ? `${dbusFile.path} → Exec=${dbusFile.execLine}`
                : `${home}/.local/share/dbus-1/services/dev.mo4tal.Refit.service (${_('Not found')})`,
        });
        dbusRow.add_prefix(new Gtk.Image({ icon_name: 'network-transmit-receive-symbolic' }));
        dbusRow.add_suffix(makePill(dbusFile ? 'ok' : 'warn', dbusFile ? _('Registered') : _('Missing')));
        locGroup.add(dbusRow);

        const daemonRow = new Adw.ActionRow({
            title: _('Background Service (refitd)'),
            subtitle: refitdPath || `${home}/.local/bin/refitd (${_('Not installed')})`,
        });
        daemonRow.add_prefix(new Gtk.Image({ icon_name: 'system-run-symbolic' }));
        daemonRow.add_suffix(makePill(refitdPath ? 'ok' : 'muted', refitdPath ? _('Installed') : _('Missing')));
        locGroup.add(daemonRow);

        const guiRow = new Adw.ActionRow({
            title: _('Adaptive GTK4/Adwaita App (refit-gui)'),
            subtitle: guiPath || `${home}/.local/bin/refit-gui (${_('Not installed')})`,
        });
        guiRow.add_prefix(new Gtk.Image({ icon_name: 'application-x-executable-symbolic' }));
        if (guiPath) {
            const launchGuiBtn = new Gtk.Button({ label: _('Open'), valign: Gtk.Align.CENTER });
            launchGuiBtn.connect('clicked', () => {
                try {
                    Gio.Subprocess.new([guiPath], Gio.SubprocessFlags.NONE);
                } catch {
                    // Ignore
                }
            });
            guiRow.add_suffix(launchGuiBtn);
        }
        guiRow.add_suffix(makePill(guiPath ? 'ok' : 'muted', guiPath ? _('Installed') : _('Missing')));
        locGroup.add(guiRow);

        const tuiRow = new Adw.ActionRow({
            title: _('Adaptive Terminal App (refit-tui)'),
            subtitle: tuiPath || `${home}/.local/bin/refit-tui (${_('Not installed')})`,
        });
        tuiRow.add_prefix(new Gtk.Image({ icon_name: 'utilities-terminal-symbolic' }));
        if (tuiPath && detectedTermPath) {
            const launchTuiBtn = new Gtk.Button({ label: _('Open'), valign: Gtk.Align.CENTER });
            launchTuiBtn.connect('clicked', () => {
                try {
                    const argv = detectedTermPath.endsWith('xdg-terminal-exec')
                        ? [detectedTermPath, tuiPath]
                        : [detectedTermPath, '-e', tuiPath];
                    Gio.Subprocess.new(argv, Gio.SubprocessFlags.NONE);
                } catch {
                    // Ignore
                }
            });
            tuiRow.add_suffix(launchTuiBtn);
        }
        tuiRow.add_suffix(makePill(tuiPath ? 'ok' : 'muted', tuiPath ? _('Installed') : _('Missing')));
        locGroup.add(tuiRow);

        const helperRow = new Adw.ActionRow({
            use_markup: false,
            title: _('Root Polkit Broker (refit-helper)'),
            subtitle: helperPath && policyPath
                ? `${helperPath} + Polkit policy`
                : _('Optional root helper not installed (user/Flatpak & Terminal updates still work)'),
        });
        helperRow.add_prefix(new Gtk.Image({ icon_name: 'security-high-symbolic' }));
        helperRow.add_suffix(makePill(helperPath && policyPath ? 'ok' : 'muted', helperPath && policyPath ? _('Installed') : _('Optional')));
        locGroup.add(helperRow);

        enginePage.add(locGroup);

        // Data & Log Paths
        const dataGroup = new Adw.PreferencesGroup({
            title: esc(_('Data, Cache & Raw Log Directories')),
            description: esc(_('Refit keeps caches, logs, and custom asset configs strictly inside standard XDG directories.')),
        });

        for (const [title, dirPath, icon] of [
            [_('SQLite Cache & History'), `${home}/.cache/refit`, 'drive-harddisk-symbolic'],
            [_('Rollback Checkpoints'), `${home}/.local/state/refit/checkpoints`, 'document-revert-symbolic'],
            [_('Lossless Raw Logs & Events'), `${home}/.local/state/refit/runs`, 'text-x-generic-symbolic'],
            [_('Custom Assets Configuration'), `${home}/.config/refit`, 'preferences-desktop-appearance-symbolic'],
        ]) {
            const row = new Adw.ActionRow({ use_markup: false, title, subtitle: dirPath });
            row.add_prefix(new Gtk.Image({ icon_name: icon }));
            const openBtn = new Gtk.Button({
                icon_name: 'folder-open-symbolic',
                valign: Gtk.Align.CENTER,
                css_classes: ['flat'],
                tooltip_text: _('Open folder'),
            });
            openBtn.connect('clicked', () => openPathInFileManager(dirPath));
            row.add_suffix(openBtn);
            dataGroup.add(row);
        }

        const aboutRow = new Adw.ActionRow({
            use_markup: false,
            title: _('Extension Version & EGO Compliance'),
            subtitle: 'Refit v1 · Pure GJS/ESM · GPL-3.0-or-later · GNOME Shell 46–51',
        });
        dataGroup.add(aboutRow);
        enginePage.add(dataGroup);

        window.add(enginePage);

        // Live D-Bus Probe Function
        const probeDbus = () => {
            Gio.DBus.session.call(
                'org.freedesktop.DBus',
                '/org/freedesktop/DBus',
                'org.freedesktop.DBus',
                'ListActivatableNames',
                null,
                new GLib.VariantType('(as)'),
                Gio.DBusCallFlags.NONE,
                1000,
                null,
                (conn, res) => {
                    let activatable = false;
                    try {
                        const [names] = conn.call_finish(res).deepUnpack();
                        activatable = names.includes('dev.mo4tal.Refit');
                    } catch {
                        // Ignore
                    }
                    Gio.DBus.session.call(
                        'org.freedesktop.DBus',
                        '/org/freedesktop/DBus',
                        'org.freedesktop.DBus',
                        'NameHasOwner',
                        new GLib.Variant('(s)', ['dev.mo4tal.Refit']),
                        new GLib.VariantType('(b)'),
                        Gio.DBusCallFlags.NONE,
                        1000,
                        null,
                        (c2, r2) => {
                            let running = false;
                            try {
                                const [owned] = c2.call_finish(r2).deepUnpack();
                                running = Boolean(owned);
                            } catch {
                                // Ignore
                            }

                            if (running || activatable) {
                                const stateDetail = running
                                    ? _('Running live on Session D-Bus (dev.mo4tal.Refit)')
                                    : _('Registered for instant on-demand D-Bus activation (dev.mo4tal.Refit)');
                                liveStatusRow.set_subtitle(stateDetail);
                                liveStatusPill.set_label(_('Full Engine'));
                                liveStatusPill.set_css_classes(['refit-prefs-pill-ok']);
                                heroModePill.set_label(_('Full Engine'));
                                heroModePill.set_css_classes(['refit-prefs-pill-ok']);
                            } else {
                                liveStatusRow.set_subtitle(_('Built-in Extension Mode — install Refit Companion to enable Full Engine'));
                                liveStatusPill.set_label(_('Built-in Mode'));
                                liveStatusPill.set_css_classes(['refit-prefs-pill-muted']);
                                heroModePill.set_label(_('Built-in Mode'));
                                heroModePill.set_css_classes(['refit-prefs-pill-muted']);
                            }
                        }
                    );
                }
            );
        };

        recheckBtn.connect('clicked', probeDbus);
        probeDbus();
    }
}
