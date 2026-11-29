// SPDX-License-Identifier: GPL-3.0-or-later
// Read-only live smoke scan (NO package upgrades, NO mutations)
// Measures real scan latency, detected providers, naming accuracy, and notification verdict.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { MetadataResolver } from '../extension/lib/metadata.js';
import { scanStandalone } from '../extension/lib/providers.js';
import { evaluateNotification } from '../extension/lib/urgency.js';

const repoRoot = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent();
const schemaDir = repoRoot.get_child('extension').get_child('schemas').get_path();
const schemaSource = Gio.SettingsSchemaSource.new_from_directory(
    schemaDir,
    Gio.SettingsSchemaSource.get_default(),
    false
);
const schema = schemaSource.lookup('org.gnome.shell.extensions.refit', true);
const settings = new Gio.Settings({ settings_schema: schema });

const resolver = new MetadataResolver();
const cancellable = new Gio.Cancellable();
const loop = new GLib.MainLoop(null, false);

const t0 = GLib.get_monotonic_time();

scanStandalone(settings, resolver, cancellable)
    .then(res => {
        const elapsedMs = Math.round((GLib.get_monotonic_time() - t0) / 1000);
        const verdict = evaluateNotification(res.items, {
            minThreshold: settings.get_int('min-notification-threshold'),
            alwaysNotifyHardware: settings.get_boolean('always-notify-hardware'),
            alwaysNotifySecurity: settings.get_boolean('always-notify-security'),
        });

        print(`=== Refit Live Read-Only Smoke Scan (${elapsedMs} ms) ===`);
        print(`Detected providers: ${res.detectedProviders.join(', ') || '(none)'}`);
        print(`Total updates: ${res.items.length} | Errors: ${res.errors.length}`);
        print(`Notification verdict: shouldNotify=${verdict.shouldNotify} reason=${verdict.reason} (hw=${verdict.hardwareCount}, sec=${verdict.securityCount})`);

        if (res.errors.length > 0) {
            print('Errors:');
            for (const err of res.errors)
                print(`  - ${err}`);
        }

        print('Sample items (up to 15):');
        for (const item of res.items.slice(0, 15)) {
            print(`  [${item.provider}/${item.urgency}] ${item.displayName} (${item.rawName}) [${item.nameSource}] ${item.currentVersion} -> ${item.newVersion} | icon=${item.iconName}`);
        }

        resolver.destroy();
        loop.quit();
    })
    .catch(err => {
        printerr(`Smoke scan failed: ${err.message ?? err}`);
        resolver.destroy();
        loop.quit();
    });

loop.run();
