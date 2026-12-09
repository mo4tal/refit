// SPDX-License-Identifier: GPL-3.0-or-later
// 6-Tier Authoritative Package Naming & Semantic Version Diff Engine
// Zero UI dependencies so it can be unit-tested directly with `gjs -m`.

const BRAND_DICTIONARY = Object.freeze({
    'alacritty': 'Alacritty',
    'alsa': 'ALSA',
    'amd': 'AMD',
    'amdgpu': 'AMDGPU',
    'arch': 'Arch',
    'asdf': 'asdf',
    'btrfs': 'Btrfs',
    'bun': 'Bun',
    'cachyos': 'CachyOS',
    'cargo': 'Cargo',
    'cli': 'CLI',
    'cmake': 'CMake',
    'codium': 'VSCodium',
    'cpu': 'CPU',
    'cuda': 'CUDA',
    'cups': 'CUPS',
    'dbus': 'D-Bus',
    'deno': 'Deno',
    'dkms': 'DKMS',
    'dns': 'DNS',
    'docker': 'Docker',
    'dotnet': '.NET',
    'efi': 'EFI',
    'eslint': 'ESLint',
    'ffmpeg': 'FFmpeg',
    'firefox': 'Firefox',
    'flatpak': 'Flatpak',
    'fwupd': 'fwupd',
    'gcc': 'GCC',
    'gdb': 'GDB',
    'ghostty': 'Ghostty',
    'gimp': 'GIMP',
    'git': 'Git',
    'gjs': 'GJS',
    'glib2': 'GLib 2',
    'glibc': 'glibc',
    'gnome': 'GNOME',
    'gnu': 'GNU',
    'gpg': 'GPG',
    'gpu': 'GPU',
    'grub': 'GRUB',
    'gstreamer': 'GStreamer',
    'gtk': 'GTK',
    'gtk3': 'GTK 3',
    'gtk4': 'GTK 4',
    'gui': 'GUI',
    'html': 'HTML',
    'http': 'HTTP',
    'intel': 'Intel',
    'jetbrains': 'JetBrains',
    'json': 'JSON',
    'kde': 'KDE',
    'kitty': 'Kitty',
    'libadwaita': 'Libadwaita',
    'linux': 'Linux',
    'llvm': 'LLVM',
    'lts': 'LTS',
    'mesa': 'Mesa',
    'mise': 'mise',
    'mpv': 'mpv',
    'neovim': 'Neovim',
    'nixos': 'NixOS',
    'nodejs': 'Node.js',
    'npm': 'npm',
    'nvidia': 'NVIDIA',
    'nvme': 'NVMe',
    'obs': 'OBS',
    'opengl': 'OpenGL',
    'openssl': 'OpenSSL',
    'opensuse': 'openSUSE',
    'ostree': 'OSTree',
    'pacman': 'Pacman',
    'papirus': 'Papirus',
    'pipewire': 'PipeWire',
    'pipx': 'pipx',
    'pnpm': 'pnpm',
    'podman': 'Podman',
    'ptyxis': 'Ptyxis',
    'python': 'Python',
    'qt5': 'Qt 5',
    'qt6': 'Qt 6',
    'rustup': 'rustup',
    'sdl2': 'SDL 2',
    'sdl3': 'SDL 3',
    'snapd': 'snapd',
    'ssh': 'SSH',
    'ssl': 'SSL',
    'systemd': 'systemd',
    'tls': 'TLS',
    'ucode': 'Microcode',
    'uefi': 'UEFI',
    'usb': 'USB',
    'uv': 'uv',
    'vlc': 'VLC',
    'vscodium': 'VSCodium',
    'vulkan': 'Vulkan',
    'wayland': 'Wayland',
    'wireplumber': 'WirePlumber',
    'xdg': 'XDG',
    'xorg': 'X.Org',
    'yarn': 'Yarn',
    'yt-dlp': 'yt-dlp',
    'zfs': 'ZFS',
    'zsh': 'Zsh',
});

const EXACT_PACKAGE_OVERRIDES = Object.freeze({
    'yt-dlp': 'yt-dlp',
    'pavucontrol': 'PulseAudio Volume Control',
    'gparted': 'GParted',
    'xdg-desktop-portal': 'XDG Desktop Portal',
    'xdg-desktop-portal-gnome': 'XDG Desktop Portal (GNOME)',
    'xdg-desktop-portal-gtk': 'XDG Desktop Portal (GTK)',
    'linux-firmware': 'Linux Firmware',
    'amd-ucode': 'AMD Microcode',
    'intel-ucode': 'Intel Microcode',
});

/**
 * Escapes a literal string for RegExp construction.
 * @param {string} str
 * @returns {string}
 */
function escapeRegex(str) {
    return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/**
 * Tier 3: Token-Alignment Matcher.
 * Searches authoritative package text (summary, description, title) for the exact
 * spelling of `rawName` (preserving authentic apostrophes like `'s`, hyphens, and casing,
 * while NEVER inventing apostrophes that do not exist in the source text).
 *
 * @param {string} rawName
 * @param {string} text
 * @returns {string|null}
 */
export function matchAuthoritativeNameInText(rawName, text) {
    if (!rawName || !text)
        return null;

    // Strip common packaging prefixes/suffixes before aligning
    const cleaned = rawName
        .replace(/^(lib32-|ttf-|otf-|woff2-|python-|python3-|nodejs-)/i, '')
        .replace(/(-bin|-git|-nightly|-beta|-appimage)$/i, '');

    const rawTokens = cleaned.split(/[-_.\s]+/).filter(Boolean);
    if (rawTokens.length === 0 || rawTokens.length > 6)
        return null;

    // Allow optional apostrophe before trailing 's' ONLY IF present in the source text
    const tokenPatterns = rawTokens.map(tok => {
        const lower = tok.toLowerCase();
        if (lower.length > 2 && lower.endsWith('s')) {
            const stem = escapeRegex(tok.slice(0, -1));
            return `${stem}['’]?s`;
        }
        return escapeRegex(tok);
    });

    const pattern = new RegExp(`(?<![\\p{L}\\p{N}])(${tokenPatterns.join('[\\s\\-_]+')})(?![\\p{L}\\p{N}])`, 'iu');
    const match = text.match(pattern);
    if (!match || !match[1])
        return null;

    const candidate = match[1].trim();
    // Accept only if it adds real casing/punctuation fidelity over plain lowercase rawName
    if (candidate === rawName)
        return null;

    return candidate;
}

/**
 * Formats a single token using the curated brand dictionary or conservative title-casing.
 * Never fabricates apostrophes.
 * @param {string} token
 * @returns {string}
 */
function formatToken(token) {
    if (!token)
        return '';
    const lower = token.toLowerCase();
    if (BRAND_DICTIONARY[lower])
        return BRAND_DICTIONARY[lower];
    return lower.charAt(0).toUpperCase() + lower.slice(1);
}

/**
 * 6-Tier Authoritative Display Name Resolver.
 *
 * @param {object} input
 * @param {string} input.rawName
 * @param {string} [input.appStreamName]
 * @param {string} [input.desktopName]
 * @param {string} [input.summary]
 * @param {string} [input.description]
 * @param {Record<string,string>} [input.userOverrides]
 * @returns {{ displayName: string, source: string }}
 */
export function resolveDisplayName(input) {
    const rawName = (input.rawName ?? '').trim();
    if (!rawName)
        return { displayName: '', source: 'fallback' };

    // Tier 6 (Highest priority when explicitly set by user): User Override
    if (input.userOverrides && input.userOverrides[rawName]) {
        return {
            displayName: input.userOverrides[rawName].trim(),
            source: 'user_override',
        };
    }

    // Tier 1: AppStream localized name
    if (input.appStreamName && input.appStreamName.trim()) {
        return {
            displayName: input.appStreamName.trim(),
            source: 'appstream',
        };
    }

    // Tier 2: Installed .desktop entry Name
    if (input.desktopName && input.desktopName.trim()) {
        return {
            displayName: input.desktopName.trim(),
            source: 'desktop',
        };
    }

    // Tier 3: Description / Summary token-alignment cross-reference
    const corpus = [input.summary, input.description].filter(Boolean).join(' — ');
    const matched = matchAuthoritativeNameInText(rawName, corpus);
    if (matched) {
        return {
            displayName: matched,
            source: 'description_match',
        };
    }

    // Tier 4: Exact curated package dictionary
    const lowerRaw = rawName.toLowerCase();
    if (EXACT_PACKAGE_OVERRIDES[lowerRaw]) {
        return {
            displayName: EXACT_PACKAGE_OVERRIDES[lowerRaw],
            source: 'dictionary',
        };
    }

    // Handle reverse-DNS Flatpak IDs when AppStream is missing (e.g. org.gnome.Loupe -> Loupe)
    if (/^(org|com|io|net|dev|app|me|moe|xyz|de|fr|uk|tr)(\.[a-z0-9_-]+){2,}$/i.test(rawName)) {
        const lastSegment = rawName.split('.').pop();
        if (lastSegment && !/^\d+$/.test(lastSegment)) {
            return {
                displayName: formatToken(lastSegment),
                source: 'fallback',
            };
        }
    }

    // Handle well-known structural prefixes/suffixes cleanly
    let base = rawName;
    const tags = [];

    if (/^lib32-/i.test(base)) {
        base = base.slice(6);
        tags.push('32-bit');
    } else if (/^(ttf|otf|woff2)-/i.test(base)) {
        base = base.replace(/^(ttf|otf|woff2)-/i, '');
        if (!/font/i.test(base))
            tags.push('Font');
    }

    if (/-headers$/i.test(base)) {
        base = base.slice(0, -8);
        tags.push('Headers');
    } else if (/-dkms$/i.test(base)) {
        base = base.slice(0, -5);
        tags.push('DKMS');
    }

    // Tier 4b + Tier 5: Dictionary-aware conservative formatter (NO invented apostrophes)
    const tokens = base.split(/[-_]+/).filter(Boolean);
    let usedDictionary = false;
    const formatted = tokens.map(tok => {
        if (BRAND_DICTIONARY[tok.toLowerCase()])
            usedDictionary = true;
        return formatToken(tok);
    }).join(' ');

    const finalName = tags.length > 0 ? `${formatted} (${tags.join(', ')})` : formatted;
    return {
        displayName: finalName || rawName,
        source: usedDictionary ? 'dictionary' : 'fallback',
    };
}

/**
 * Classifies semantic version bump magnitude and computes visual prefix/diff segments.
 *
 * @param {string} currentVer
 * @param {string} newVer
 * @returns {{ bump: 'major'|'minor'|'patch'|'rebuild'|'unknown', commonPrefix: string, oldDiff: string, newDiff: string }}
 */
export function diffVersions(currentVer, newVer) {
    const oldStr = (currentVer ?? '').trim();
    const newStr = (newVer ?? '').trim();

    if (!oldStr || !newStr || oldStr === newStr) {
        return {
            bump: 'unknown',
            commonPrefix: oldStr,
            oldDiff: '',
            newDiff: newStr === oldStr ? '' : newStr,
        };
    }

    // Compute longest common prefix up to a version separator for clean visual diffs
    let i = 0;
    const maxLen = Math.min(oldStr.length, newStr.length);
    while (i < maxLen && oldStr[i] === newStr[i])
        i++;

    // Snap common prefix back to separator if split mid-number/identifier
    let splitAt = i;
    while (splitAt > 0 && /[0-9a-z]/i.test(oldStr[splitAt - 1])
        && (/[0-9a-z]/i.test(oldStr[splitAt] ?? '') || /[0-9a-z]/i.test(newStr[splitAt] ?? '')))
        splitAt--;

    const parseEpoch = v => {
        const m = v.match(/^(\d+):(.*)$/);
        return m ? [Number.parseInt(m[1], 10), m[2]] : [0, v];
    };
    const [oldEpoch, oldNoEpoch] = parseEpoch(oldStr);
    const [newEpoch, newNoEpoch] = parseEpoch(newStr);
    const [oldUpstream, oldRel = ''] = oldNoEpoch.split('-', 2);
    const [newUpstream, newRel = ''] = newNoEpoch.split('-', 2);

    let bump = 'unknown';
    if (oldEpoch !== newEpoch) {
        bump = 'major';
    } else if (oldUpstream === newUpstream && oldRel !== newRel) {
        bump = 'rebuild';
    } else {
        const parseSeg = s => {
            const m = String(s).match(/^(\d+)/);
            return m ? Number.parseInt(m[1], 10) : Number.NaN;
        };
        const oldParts = oldUpstream.split('.').map(parseSeg);
        const newParts = newUpstream.split('.').map(parseSeg);
        if (!Number.isNaN(oldParts[0]) && !Number.isNaN(newParts[0])) {
            if (oldParts[0] !== newParts[0])
                bump = 'major';
            else if ((oldParts[1] ?? 0) !== (newParts[1] ?? 0))
                bump = 'minor';
            else
                bump = 'patch';
        }
    }

    return {
        bump,
        commonPrefix: oldStr.slice(0, splitAt),
        oldDiff: oldStr.slice(splitAt),
        newDiff: newStr.slice(splitAt),
    };
}
