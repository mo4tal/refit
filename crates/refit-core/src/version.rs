// SPDX-License-Identifier: GPL-3.0-or-later
// Unified, total-order Version Algebra for Arch/CachyOS pkgver-pkgrel, SemVer, PEP 440, Git tags & dates.

use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PreStage {
    Dev = 0,
    Alpha = 1,
    Beta = 2,
    Rc = 3,
    Other = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreAtom {
    Num(u64),
    Text(String),
}

impl Ord for PreAtom {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Num(_)) => Ordering::Greater,
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreAtom {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVersion {
    pub epoch: u64,
    pub core: Vec<u64>,
    /// None means final/release (ranks ABOVE any `Some(prerelease)`).
    pub pre: Option<(PreStage, Vec<PreAtom>)>,
    /// Optional post-release number (`.post1` -> `Some(1)` ranks ABOVE final release).
    pub post: Option<u64>,
    /// Optional distro `pkgrel` (`-1`, `-1.1`, `-2.1`), compared only when upstream `(epoch, core, pre, post)` are equal.
    pub pkgrel: Option<Vec<PreAtom>>,
}

fn split_atoms(s: &str) -> Vec<PreAtom> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_is_num: Option<bool> = None;

    let flush = |buf: &mut String, is_num: Option<bool>, out: &mut Vec<PreAtom>| {
        if buf.is_empty() {
            return;
        }
        if is_num == Some(true) {
            if let Ok(n) = buf.parse::<u64>() {
                out.push(PreAtom::Num(n));
            } else {
                out.push(PreAtom::Text(buf.to_ascii_lowercase()));
            }
        } else {
            out.push(PreAtom::Text(buf.to_ascii_lowercase()));
        }
        buf.clear();
    };

    for ch in s.chars() {
        if !ch.is_ascii_alphanumeric() {
            flush(&mut cur, cur_is_num, &mut out);
            cur_is_num = None;
            continue;
        }
        let d = ch.is_ascii_digit();
        if let Some(prev_d) = cur_is_num
            && prev_d != d {
                flush(&mut cur, cur_is_num, &mut out);
            }
        cur_is_num = Some(d);
        cur.push(ch);
    }
    flush(&mut cur, cur_is_num, &mut out);
    out
}

fn detect_pre_stage(atoms: &[PreAtom]) -> PreStage {
    for a in atoms {
        if let PreAtom::Text(t) = a {
            return match t.as_str() {
                "dev" | "nightly" | "canary" | "snapshot" => PreStage::Dev,
                "a" | "alpha" => PreStage::Alpha,
                "b" | "beta" => PreStage::Beta,
                "rc" | "pre" => PreStage::Rc,
                _ => continue,
            };
        }
    }
    PreStage::Other
}

fn looks_like_pkgrel(s: &str) -> bool {
    !s.is_empty()
        && s.as_bytes()[0].is_ascii_digit()
        && s.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

fn strip_v_prefix(s: &str) -> &str {
    let t = s.trim();
    if (t.starts_with('v') || t.starts_with('V')) && t.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit()) {
        &t[1..]
    } else {
        t
    }
}

/// Extracts trailing PEP 440 / inline prerelease or post-release suffix from the core string,
/// e.g. `1.0.0rc1` -> `("1.0.0", Some("rc1"), None)`.
fn split_inline_pep440(core: &str) -> (&str, Option<&str>, Option<u64>) {
    // Check explicit `.postN` or `postN`
    if let Some(idx) = core.to_ascii_lowercase().rfind("post") {
        let before = &core[..idx];
        let after = &core[idx + 4..];
        let digits = after.trim_start_matches('.');
        if !before.is_empty() && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
            let trimmed_before = before.trim_end_matches('.');
            return (trimmed_before, None, digits.parse::<u64>().ok());
        }
    }
    // Check tilde prerelease `1.0.0~beta1`
    if let Some((c, p)) = core.split_once('~') {
        return (c, Some(p), None);
    }
    // Check inline `alpha`, `beta`, `rc`, `dev`, `aN`, `bN` attached to digits (`1.0.0rc1`, `1.0.0b2`, `1.0.0a1`)
    let bytes = core.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i].is_ascii_alphabetic() {
            // Do not split VCS `.r45.gabcdef` here
            let tail = &core[i..];
            let low = tail.to_ascii_lowercase();
            let is_pep_pre = low.starts_with("rc")
                || low.starts_with("alpha")
                || low.starts_with("beta")
                || low.starts_with("dev")
                || ((low.starts_with('a') || low.starts_with('b'))
                    && tail.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit()));
            if is_pep_pre {
                let head = core[..i].trim_end_matches('.');
                if !head.is_empty() && head.chars().any(|c| c.is_ascii_digit()) {
                    return (head, Some(tail), None);
                }
            }
            break;
        }
    }
    (core, None, None)
}

impl ParsedVersion {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut s = strip_v_prefix(raw);
        if s.is_empty() {
            return None;
        }

        // Epoch (`1:2.0.0`)
        let epoch = if let Some((ep, rest)) = s.split_once(':') {
            if !ep.is_empty() && ep.chars().all(|c| c.is_ascii_digit()) {
                s = strip_v_prefix(rest);
                ep.parse::<u64>().ok().unwrap_or(0)
            } else {
                0
            }
        } else {
            0
        };

        // Strip SemVer build metadata (`+...`) unless it's Arch `+rN+gSHA`
        let no_build = s.split('+').next().unwrap_or(s);

        // Split on first `-` to separate prerelease and/or pkgrel
        let (core_raw, dash_tail) = match no_build.split_once('-') {
            Some((c, t)) if !t.is_empty() => (c, Some(t)),
            _ => (no_build, None),
        };

        // If `dash_tail` is `rc.1-2` (prerelease followed by pkgrel), split the last `-pkgrel`
        let (pre_from_dash, pkgrel_str) = match dash_tail {
            Some(tail) => {
                if looks_like_pkgrel(tail) {
                    (None, Some(tail))
                } else if let Some((pre_p, rel_p)) = tail.rsplit_once('-') {
                    if looks_like_pkgrel(rel_p) {
                        (Some(pre_p), Some(rel_p))
                    } else {
                        (Some(tail), None)
                    }
                } else {
                    (Some(tail), None)
                }
            }
            None => (None, None),
        };

        let (core_clean, inline_pre, post) = split_inline_pep440(core_raw);

        // Strip Arch VCS `.rN.gXXXX` suffix from core if present so `1.2.r45.gabc` keeps `[1, 2]` core
        let core_no_vcs = if let Some(pos) = core_clean.find(".r") {
            let after = &core_clean[pos + 2..];
            if after.chars().next().is_some_and(|c| c.is_ascii_digit()) && after.contains(".g") {
                &core_clean[..pos]
            } else {
                core_clean
            }
        } else {
            core_clean
        };

        let core: Vec<u64> = core_no_vcs
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<u64>().ok())
            .collect();

        if core.is_empty() {
            return None;
        }

        let pre_str = pre_from_dash.or(inline_pre);
        let pre = pre_str.map(|p| {
            let atoms = split_atoms(p);
            let stage = detect_pre_stage(&atoms);
            (stage, atoms)
        });
        let pkgrel = pkgrel_str.map(split_atoms);

        Some(Self {
            epoch,
            core,
            pre,
            post,
            pkgrel,
        })
    }

    pub fn cmp_core_and_pre(&self, other: &Self) -> Ordering {
        match self.epoch.cmp(&other.epoch) {
            Ordering::Equal => {}
            ord => return ord,
        }
        let max_len = self.core.len().max(other.core.len());
        for i in 0..max_len {
            let a = self.core.get(i).copied().unwrap_or(0);
            let b = other.core.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                Ordering::Equal => {}
                ord => return ord,
            }
        }
        match (&self.pre, &other.pre) {
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some((sa, aa)), Some((sb, ab))) => sa.cmp(sb).then_with(|| aa.cmp(ab)),
            (None, None) => self.post.cmp(&other.post),
        }
    }
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_core_and_pre(other).then_with(|| match (&self.pkgrel, &other.pkgrel) {
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (None, None) => Ordering::Equal,
        })
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Total-order comparison between two version strings (safe for `.sort_by`).
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    match (ParsedVersion::parse(a), ParsedVersion::parse(b)) {
        (Some(pa), Some(pb)) => pa.cmp(&pb),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => a.trim().cmp(b.trim()),
    }
}

/// Returns `true` strictly when `latest` is a higher version than `current`.
/// Never fabricates updates for empty or non-numeric sentinel strings (like `"installed"` / `"yerel"`).
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some(lp) = ParsedVersion::parse(latest) else {
        return false;
    };
    let Some(cp) = ParsedVersion::parse(current) else {
        return false;
    };
    lp > cp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_epochs_pep440_semver_pkgrel_and_rc10() {
        assert!(is_newer_version("2.0", "1:1.0"));
        assert!(!is_newer_version("1:1.0", "2.0"));

        // PEP 440 non-hyphenated prereleases must rank BELOW stable!
        assert!(!is_newer_version("1.0.0", "1.0.0rc1"));
        assert!(!is_newer_version("1.0.0", "1.0.0b2"));
        assert!(is_newer_version("1.0.0a1", "1.0.0b2"));
        assert!(is_newer_version("1.0.0b2", "1.0.0rc1"));
        assert!(is_newer_version("1.0.0rc1", "1.0.0"));
        assert!(is_newer_version("1.0.0", "1.0.0.post1"));

        // Numeric prerelease atom comparison (rc10 > rc2)
        assert!(is_newer_version("1.0.0-rc.2", "1.0.0-rc.10"));
        assert!(is_newer_version("1.0.0-rc2", "1.0.0-rc10"));

        // Arch pkgrel
        assert!(is_newer_version("1.2.3-1", "1.2.3-2"));
        assert!(is_newer_version("1.2.3-1", "1.2.4-1"));
        assert!(!is_newer_version("1.2.3-2", "1.2.3-1"));

        // Sentinel strings must not cause false updates
        assert!(!is_newer_version("installed", "1.0.0"));
    }

    #[test]
    fn compare_versions_is_total_order() {
        let mut items = vec!["1.0.0-rc10", "1.0.0", "1.0.0-rc2", "1:0.1", "invalid", "1.0.0-beta.1"];
        items.sort_by(|a, b| compare_versions(a, b));
        assert_eq!(items, vec!["invalid", "1.0.0-beta.1", "1.0.0-rc2", "1.0.0-rc10", "1.0.0", "1:0.1"]);
    }
}
