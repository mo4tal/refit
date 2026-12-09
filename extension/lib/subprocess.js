// SPDX-License-Identifier: GPL-3.0-or-later
// Safe argv-only Gio.Subprocess helper (ZERO `sh -c`, Cancellable, idle-priority, timeout)

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const NICE_PATH = GLib.find_program_in_path('nice');
const IONICE_PATH = GLib.find_program_in_path('ionice');

/**
 * Wraps a read-only argv command with `nice -n 19` and `ionice -c 3` when available
 * so background update checks never impact desktop responsiveness.
 *
 * @param {string[]} argv
 * @returns {string[]}
 */
export function wrapLowPriority(argv) {
    const out = [];
    if (IONICE_PATH)
        out.push(IONICE_PATH, '-c', '3');
    if (NICE_PATH)
        out.push(NICE_PATH, '-n', '19');
    out.push(...argv);
    return out;
}

/**
 * Executes a fixed argv command asynchronously with timeout and Cancellable support.
 * Never invokes a shell (`sh -c` is strictly forbidden).
 *
 * @param {string[]} argv
 * @param {object} [options]
 * @param {Gio.Cancellable} [options.cancellable]
 * @param {number} [options.timeoutMs=30000]
 * @param {boolean} [options.lowPriority=true]
 * @returns {Promise<{ ok: boolean, status: number, stdout: string, stderr: string }>}
 */
export function runCommand(argv, options = {}) {
    const {
        cancellable = null,
        timeoutMs = 30000,
        lowPriority = true,
    } = options;

    return new Promise((resolve, reject) => {
        if (cancellable?.is_cancelled()) {
            reject(new Gio.IOErrorEnum({ code: Gio.IOErrorEnum.CANCELLED, message: 'Cancelled' }));
            return;
        }

        const finalArgv = lowPriority ? wrapLowPriority(argv) : argv;
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE,
        });
        launcher.setenv('LC_ALL', 'C', true);

        let proc;
        try {
            proc = launcher.spawnv(finalArgv);
        } catch (err) {
            reject(err);
            return;
        }

        let timeoutId = 0;
        let killTimerId = 0;
        const localCancel = new Gio.Cancellable();
        let parentSignalId = 0;

        const terminateProc = () => {
            try {
                proc.send_signal(15);
            } catch {
                proc.force_exit();
                return;
            }
            if (killTimerId === 0) {
                killTimerId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
                    killTimerId = 0;
                    try {
                        proc.force_exit();
                    } catch {
                        // Already exited
                    }
                    return GLib.SOURCE_REMOVE;
                });
            }
        };

        if (cancellable) {
            parentSignalId = cancellable.connect(() => {
                localCancel.cancel();
                terminateProc();
            });
        }

        if (timeoutMs > 0) {
            timeoutId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                timeoutId = 0;
                localCancel.cancel();
                terminateProc();
                return GLib.SOURCE_REMOVE;
            });
        }

        proc.communicate_utf8_async(null, localCancel, (p, res) => {
            if (timeoutId !== 0) {
                GLib.Source.remove(timeoutId);
                timeoutId = 0;
            }
            if (killTimerId !== 0) {
                GLib.Source.remove(killTimerId);
                killTimerId = 0;
            }
            if (cancellable && parentSignalId !== 0) {
                cancellable.disconnect(parentSignalId);
                parentSignalId = 0;
            }

            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(res);
                const status = p.get_exit_status();
                resolve({
                    ok: p.get_successful(),
                    status,
                    stdout: stdout ?? '',
                    stderr: stderr ?? '',
                });
            } catch (err) {
                reject(err);
            }
        });
    });
}
