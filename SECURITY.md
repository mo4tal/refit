# Security Policy

## Architectural Security Model

Refit is engineered around strict privilege separation and zero-trust archive handling:

1. **Zero Root Daemon Standing Attack Surface:**
   - The GNOME Shell extension (`refit@mo4tal.dev`), `refitd`, `refit-gui`, and `refit-tui` all run strictly as the **unprivileged desktop user**.
   - Privileged OS package transactions (`pacman`, `apt-get`, `dnf5`, `zypper`, `xbps-install`, `apk`, `emerge`, `eopkg`, `rpm-ostree`, `bootc`, `nixos-rebuild`) are executed solely through interactive **Polkit (`pkexec`)** authorization with explicit argument arrays (zero shell interpolation / `sh -c`).

2. **Optional Root Helper (`refit-helper`):**
   - Verifies caller UID/PID via kernel `SO_PEERCRED` over a `0600` Unix domain socket and rejects unauthorized peers immediately.

3. **Archive & Theme Update Hardening (`theme_updater.rs`):**
   - Enforces `https://` (`--proto =https --proto-redir =https`) and a 256 MiB ceiling on archive downloads.
   - Rejects path traversal (`..`), absolute paths, and escaping symlinks (`canonicalize` root-prefix check) before atomic swap.
   - Creates `.tar.zst` rollback backups with `0700` state directory permissions before replacing any user theme or cursor directory.

4. **Log Redaction:**
   - One-click bug report exports (`rawlog::export_bug_report`) automatically scrub `$HOME` usernames, hostnames, MAC addresses, and tokens.

## Reporting a Vulnerability

Please report security issues privately via GitHub Security Advisories on [`mo4tal/refit`](https://github.com/mo4tal/refit/security/advisories) rather than opening a public issue.
