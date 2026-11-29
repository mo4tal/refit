#!/usr/bin/env python3
"""Live GNOME Shell 51 headless lifecycle test (enable -> disable -> enable)."""
import subprocess
import sys
import time

SCRIPT = r"""
set -e
gnome-shell --headless --virtual-monitor 1280x800 > /tmp/refit-shell-test.log 2>&1 &
SHELL_PID=$!
trap "kill $SHELL_PID 2>/dev/null || true; wait $SHELL_PID 2>/dev/null || true" EXIT

for i in $(seq 1 30); do
    if gnome-extensions info refit@mo4tal.dev >/dev/null 2>&1; then
        break
    fi
    sleep 0.5
done

echo "--- INITIAL INFO ---"
gnome-extensions info refit@mo4tal.dev
echo "--- ENABLE 1 ---"
gnome-extensions enable refit@mo4tal.dev
sleep 1
gnome-extensions info refit@mo4tal.dev
echo "--- DISABLE ---"
gnome-extensions disable refit@mo4tal.dev
sleep 0.5
gnome-extensions info refit@mo4tal.dev
echo "--- ENABLE 2 ---"
gnome-extensions enable refit@mo4tal.dev
sleep 1
gnome-extensions info refit@mo4tal.dev
"""

proc = subprocess.run(
    ["dbus-run-session", "--", "bash", "-c", SCRIPT],
    capture_output=True,
    text=True,
    timeout=45,
)
print(proc.stdout)
if proc.stderr:
    print("STDERR:", proc.stderr, file=sys.stderr)

try:
    log = open("/tmp/refit-shell-test.log", encoding="utf-8", errors="replace").read()
    refit_lines = [l for l in log.splitlines() if "refit" in l.lower() or "js error" in l.lower()]
    if refit_lines:
        print("--- SHELL LOG (REFIT / JS ERRORS) ---")
        for l in refit_lines[:30]:
            print(l)
    else:
        print("--- SHELL LOG: 0 Refit/JS errors ---")
except OSError:
    pass

sys.exit(proc.returncode)
