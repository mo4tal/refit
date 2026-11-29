// SPDX-License-Identifier: GPL-3.0-or-later
// End-to-end Session D-Bus integration test: Extension CompanionBridge <-> Rust `refitd`

import GLib from 'gi://GLib';
import { CompanionBridge } from '../extension/lib/companion.js';

const loop = new GLib.MainLoop(null, false);
let exitCode = 0;

async function main() {
    let signalReceived = false;
    const bridge = new CompanionBridge({
        onSnapshotUpdated: () => {
            signalReceived = true;
        },
    });

    const ok = await bridge.probe();
    if (!ok)
        throw new Error('CompanionBridge.probe() returned false while refitd was running');

    await bridge.checkUpdates(true);
    const snap = await bridge.getSnapshot();
    if (!snap || !Array.isArray(snap.items) || !snap.preflight)
        throw new Error('Invalid snapshot JSON returned from refitd');

    print(`D-Bus E2E PASSED: providers=${snap.detected_providers.join(',')} items=${snap.items.length} preflight_ok=${snap.preflight.ok} signal=${signalReceived} scan_ms=${snap.scan_duration_ms}`);
    bridge.destroy();
}

main()
    .catch(err => {
        printerr(`D-Bus E2E FAILED: ${err.message ?? err}`);
        exitCode = 1;
    })
    .finally(() => loop.quit());

loop.run();
if (exitCode !== 0)
    imports.system.exit(exitCode);
