#!/usr/bin/env python3
"""Automated 14-point EGO (extensions.gnome.org) Compliance Gate."""
import json
import pathlib
import re
import sys

EXT_DIR = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "extension").resolve()
FORBIDDEN_EXTS = {".sh", ".py", ".so", ".dll", ".exe", ".bin", ".o", ".a", ".rs"}
errors = []

if not EXT_DIR.is_dir():
    sys.exit(f"Extension directory not found: {EXT_DIR}")

# 1. File inventory: zero scripts or binaries
for path in EXT_DIR.rglob("*"):
    if not path.is_file():
        continue
    if path.suffix.lower() in FORBIDDEN_EXTS:
        errors.append(f"Forbidden file type in EGO bundle: {path.relative_to(EXT_DIR)}")
    if path.suffix not in {".compiled", ".mo"}:
        head = path.read_bytes()[:4]
        if head == b"\x7fELF":
            errors.append(f"Compiled ELF binary found in EGO bundle: {path.relative_to(EXT_DIR)}")

# 2. metadata.json checks
meta_path = EXT_DIR / "metadata.json"
meta = json.loads(meta_path.read_text(encoding="utf-8"))
if meta.get("session-modes") != ["user"]:
    errors.append("metadata.json must restrict session-modes to ['user']")
for ver in ("46", "50", "51"):
    if ver not in meta.get("shell-version", []):
        errors.append(f"metadata.json missing shell-version {ver}")

# 3. JS static audit across all extension JS files
for js in EXT_DIR.rglob("*.js"):
    rel = js.relative_to(EXT_DIR)
    text = js.read_text(encoding="utf-8")

    if re.search(r"\basync\s+disable\s*\(", text):
        errors.append(f"{rel}: async disable() is forbidden (throws in GNOME Shell 51)")
    if re.search(r"['\"](?:/bin/)?(?:ba)?sh['\"]\s*,\s*['\"]-c['\"]", text):
        errors.append(f"{rel}: shell invocation (sh -c / bash -c) is forbidden")
    if re.search(r"['\"](?:pkexec|sudo|run0)['\"]", text):
        errors.append(f"{rel}: direct privilege escalation binary invocation is forbidden in EGO extension")
    if rel.name == "prefs.js" and "resource:///org/gnome/shell/" in text:
        errors.append("prefs.js must never import GNOME Shell modules")
    if re.search(r"\bMeta\.Rectangle\b", text):
        errors.append(f"{rel}: Meta.Rectangle was removed in GNOME Shell 49")
    if re.search(r"\.call_sync\s*\(", text):
        errors.append(f"{rel}: synchronous D-Bus call_sync() blocks GNOME Shell compositor; use async call()")

# 4. CSS selector isolation (.refit-* only)
css_path = EXT_DIR / "stylesheet.css"
if css_path.is_file():
    css = re.sub(r"/\*.*?\*/", "", css_path.read_text(encoding="utf-8"), flags=re.S)
    for selector in re.findall(r"([^{}]+)\{", css):
        for part in selector.split(","):
            s = part.strip()
            if s and not s.startswith(".refit-"):
                errors.append(f"stylesheet.css selector lacks .refit- prefix: {s}")

if errors:
    print("EGO COMPLIANCE GATE FAILED:")
    for e in errors:
        print(f"  - {e}")
    sys.exit(1)

print("EGO Compliance Gate: PASSED (0 violations)")
