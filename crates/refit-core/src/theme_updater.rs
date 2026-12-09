// SPDX-License-Identifier: GPL-3.0-or-later
// Industrial-Grade Native Icon, Cursor (Xcursor Binary Synthesizer!), GTK/Shell Theme & Font Updater
// Features:
// 1. Pure-Rust Xcursor binary parser (`"Xcur"` header + TOC + `0xfffd0002` ARGB32 animated frames)
//    that inspects embedded pixel sizes (e.g. `14px` in `GoogleDot-Black-14`) and automatically
//    synthesizes & injects missing custom pixel sizes (preserving animations & scaled hotspots!)
//    when updating from upstream release tarballs!
// 2. Pure-Rust Git Blob SHA-1 (`sha1("blob <len>\0<bytes>")`) calculator for zero-`.git` content verification.
// 3. Strict zip-slip / symlink-escape verification BEFORE extracting a single byte from `.tar.*` / `.zip`.
// 4. Full rollback archive backup in `~/.local/state/refit/checkpoints/` + atomic directory swap + cache refresh.

use crate::assets::validate_archive_entry;
use crate::preflight::{find_in_path, find_user_tool, run_cmd_timeout};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const XCURSOR_MAGIC: &[u8; 4] = b"Xcur";
const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeInstallManifest {
    pub source_url: String,
    pub strategy: String, // "release_archive" | "source_tarball" | "git_repo" | "hatter_managed"
    pub installed_version: String,
    pub installed_commit: Option<String>,
    pub asset_name: Option<String>,
    pub custom_cursor_sizes: Vec<u32>,
    pub updated_at_epoch: u64,
}

#[derive(Debug, Clone)]
pub struct XcursorImageFrame {
    pub subtype: u32,
    pub width: u32,
    pub height: u32,
    pub xhot: u32,
    pub yhot: u32,
    pub delay: u32,
    pub pixels_bgra: Vec<u8>,
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Inspects an Xcursor binary file and returns the sorted set of nominal pixel sizes (`subtype`s) inside it.
pub fn inspect_xcursor_sizes(data: &[u8]) -> Vec<u32> {
    if data.len() < 16 || &data[0..4] != XCURSOR_MAGIC {
        return Vec::new();
    }
    let Some(hdr_len) = read_u32_le(data, 4).map(|v| v as usize) else {
        return Vec::new();
    };
    let Some(ntoc) = read_u32_le(data, 12).map(|v| v as usize) else {
        return Vec::new();
    };
    if ntoc > 4096 || hdr_len < 16 {
        return Vec::new();
    }
    let mut sizes = BTreeSet::new();
    for i in 0..ntoc {
        let base = hdr_len.saturating_add(i.saturating_mul(12));
        let Some(t) = read_u32_le(data, base) else {
            break;
        };
        let Some(sub) = read_u32_le(data, base + 4) else {
            break;
        };
        if t == XCURSOR_IMAGE_TYPE && (8..=512).contains(&sub) {
            sizes.insert(sub);
        }
    }
    sizes.into_iter().collect()
}

/// Parses all image frames from an Xcursor binary (`0xfffd0002` chunks).
pub fn parse_xcursor_frames(data: &[u8]) -> Option<(u32, Vec<XcursorImageFrame>)> {
    if data.len() < 16 || &data[0..4] != XCURSOR_MAGIC {
        return None;
    }
    let hdr_len = read_u32_le(data, 4)? as usize;
    let file_ver = read_u32_le(data, 8)?;
    let ntoc = read_u32_le(data, 12)? as usize;
    if hdr_len < 16 || ntoc == 0 || ntoc > 4096 {
        return None;
    }

    let mut frames = Vec::new();
    for i in 0..ntoc {
        let toc_off = hdr_len.checked_add(i.checked_mul(12)?)?;
        let chunk_type = read_u32_le(data, toc_off)?;
        let _toc_sub = read_u32_le(data, toc_off + 4)?;
        let pos = read_u32_le(data, toc_off + 8)? as usize;
        if chunk_type != XCURSOR_IMAGE_TYPE {
            continue;
        }
        let chunk_hdr = read_u32_le(data, pos)? as usize;
        let ctype = read_u32_le(data, pos + 4)?;
        let subtype = read_u32_le(data, pos + 8)?;
        let _cver = read_u32_le(data, pos + 12)?;
        let width = read_u32_le(data, pos + 16)?;
        let height = read_u32_le(data, pos + 20)?;
        let xhot = read_u32_le(data, pos + 24)?;
        let yhot = read_u32_le(data, pos + 28)?;
        let delay = read_u32_le(data, pos + 32)?;
        if ctype != XCURSOR_IMAGE_TYPE || chunk_hdr < 36 || width == 0 || height == 0 || width > 1024 || height > 1024 {
            continue;
        }
        let pix_bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        let pix_start = pos.checked_add(chunk_hdr)?;
        let Some(pix_slice) = data.get(pix_start..pix_start.checked_add(pix_bytes)?) else {
            continue;
        };
        frames.push(XcursorImageFrame {
            subtype,
            width,
            height,
            xhot,
            yhot,
            delay,
            pixels_bgra: pix_slice.to_vec(),
        });
    }
    (!frames.is_empty()).then_some((file_ver, frames))
}

/// Encodes `XcursorImageFrame`s back into a valid Xcursor binary file.
pub fn encode_xcursor_frames(file_ver: u32, frames: &[XcursorImageFrame]) -> Vec<u8> {
    let ntoc = frames.len() as u32;
    let toc_bytes = frames.len() * 12;
    let mut cur_pos = (16 + toc_bytes) as u32;

    let mut out = Vec::with_capacity(16 + toc_bytes + frames.len() * 2500);
    out.extend_from_slice(XCURSOR_MAGIC);
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&file_ver.to_le_bytes());
    out.extend_from_slice(&ntoc.to_le_bytes());

    for fr in frames {
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&fr.subtype.to_le_bytes());
        out.extend_from_slice(&cur_pos.to_le_bytes());
        cur_pos = cur_pos.saturating_add(36 + fr.pixels_bgra.len() as u32);
    }

    for fr in frames {
        out.extend_from_slice(&36u32.to_le_bytes());
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&fr.subtype.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&fr.width.to_le_bytes());
        out.extend_from_slice(&fr.height.to_le_bytes());
        out.extend_from_slice(&fr.xhot.to_le_bytes());
        out.extend_from_slice(&fr.yhot.to_le_bytes());
        out.extend_from_slice(&fr.delay.to_le_bytes());
        out.extend_from_slice(&fr.pixels_bgra);
    }
    out
}

/// Area-averaged premultiplied BGRA resizer preserving crisp anti-aliased edges, aspect ratio, and exact hotspot coordinates.
fn resize_xcursor_frame(src: &XcursorImageFrame, target_size: u32) -> XcursorImageFrame {
    let ref_dim = src.subtype.max(src.width).max(src.height).max(1) as f64;
    let scale = target_size.max(8) as f64 / ref_dim;
    let dst_w = ((src.width as f64 * scale).round() as u32).max(1);
    let dst_h = ((src.height as f64 * scale).round() as u32).max(1);
    let mut dst = vec![0u8; (dst_w * dst_h * 4) as usize];

    let scale_x = src.width as f64 / dst_w as f64;
    let scale_y = src.height as f64 / dst_h as f64;

    for dy in 0..dst_h {
        let sy0 = dy as f64 * scale_y;
        let sy1 = ((dy + 1) as f64 * scale_y).min(src.height as f64);
        for dx in 0..dst_w {
            let sx0 = dx as f64 * scale_x;
            let sx1 = ((dx + 1) as f64 * scale_x).min(src.width as f64);

            let mut acc = [0.0f64; 4];
            let mut total_w = 0.0f64;

            let iy_start = sy0.floor() as u32;
            let iy_end = sy1.ceil().min(src.height as f64) as u32;
            let ix_start = sx0.floor() as u32;
            let ix_end = sx1.ceil().min(src.width as f64) as u32;

            for iy in iy_start..iy_end.max(iy_start + 1).min(src.height) {
                let wy = ((iy + 1) as f64).min(sy1) - (iy as f64).max(sy0);
                if wy <= 0.0 {
                    continue;
                }
                for ix in ix_start..ix_end.max(ix_start + 1).min(src.width) {
                    let wx = ((ix + 1) as f64).min(sx1) - (ix as f64).max(sx0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let idx = ((iy * src.width + ix) * 4) as usize;
                    for c in 0..4 {
                        acc[c] += src.pixels_bgra[idx + c] as f64 * w;
                    }
                    total_w += w;
                }
            }

            let out_idx = ((dy * dst_w + dx) * 4) as usize;
            if total_w > 0.0 {
                for c in 0..4 {
                    dst[out_idx + c] = (acc[c] / total_w).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    let xhot = ((src.xhot as f64 / scale_x).round() as u32).min(dst_w.saturating_sub(1));
    let yhot = ((src.yhot as f64 / scale_y).round() as u32).min(dst_h.saturating_sub(1));

    XcursorImageFrame {
        subtype: target_size,
        width: dst_w,
        height: dst_h,
        xhot,
        yhot,
        delay: src.delay,
        pixels_bgra: dst,
    }
}

/// Ensures every Xcursor binary file inside `cursors_dir` contains all `required_sizes` (e.g. `14`),
/// synthesizing missing sizes from the closest crispest source size (including multi-frame animations!).
pub fn inject_custom_xcursor_sizes_in_dir(cursors_dir: &Path, required_sizes: &[u32]) -> io::Result<usize> {
    if required_sizes.is_empty() || !cursors_dir.is_dir() {
        return Ok(0);
    }
    let mut patched_files = 0usize;
    for entry in fs::read_dir(cursors_dir)?.flatten() {
        let p = entry.path();
        if p.symlink_metadata().map(|m| m.file_type().is_symlink() || !m.is_file()).unwrap_or(true) {
            continue;
        }
        let Ok(bytes) = fs::read(&p) else {
            continue;
        };
        let Some((ver, mut frames)) = parse_xcursor_frames(&bytes) else {
            continue;
        };
        let existing: BTreeSet<u32> = frames.iter().map(|f| f.subtype).collect();
        let mut modified = false;

        for &target_sz in required_sizes {
            if existing.contains(&target_sz) || !(8..=256).contains(&target_sz) {
                continue;
            }
            // Pick smallest source subtype >= target_sz (e.g. 24px -> 14px) or largest available
            let donor_sub = existing
                .iter()
                .copied()
                .find(|&s| s >= target_sz)
                .or_else(|| existing.iter().next_back().copied());
            let Some(dsub) = donor_sub else {
                continue;
            };
            let synthesized: Vec<XcursorImageFrame> = frames
                .iter()
                .filter(|f| f.subtype == dsub)
                .map(|f| resize_xcursor_frame(f, target_sz))
                .collect();
            if !synthesized.is_empty() {
                frames.extend(synthesized);
                modified = true;
            }
        }

        if modified {
            let encoded = encode_xcursor_frames(ver, &frames);
            fs::write(&p, encoded)?;
            patched_files += 1;
        }
    }
    Ok(patched_files)
}

// ---------------------------------------------------------------------------
// Pure-Rust SHA-1 (`git hash-object` / Git Blob Hash) for Zero-Git Icon Verification
// ---------------------------------------------------------------------------

pub fn git_blob_sha1_hex(content: &[u8]) -> String {
    let header = format!("blob {}\0", content.len());
    let mut msg = Vec::with_capacity(header.len() + content.len());
    msg.extend_from_slice(header.as_bytes());
    msg.extend_from_slice(content);
    sha1_hex(&msg)
}

fn sha1_hex(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

// ---------------------------------------------------------------------------
// Safe Release Archive & Source Tarball Extraction + Atomic Theme Update + Rollback
// ---------------------------------------------------------------------------

pub fn strip_size_suffix(theme_name: &str) -> (&str, Option<u32>) {
    if let Some((base, num_str)) = theme_name.rsplit_once('-')
        && let Ok(sz) = num_str.parse::<u32>()
            && (10..=96).contains(&sz) && !base.is_empty() {
                return (base, Some(sz));
            }
    (theme_name, None)
}

fn make_tree_user_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = p.symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let mode = meta.permissions().mode();
        if meta.is_dir() {
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(mode | 0o700));
            make_tree_user_writable(&p);
        } else {
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(mode | 0o600));
        }
    }
}

fn verify_and_extract_archive(archive_path: &Path, dest_dir: &Path) -> io::Result<()> {
    let name = archive_path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let is_zip = name.ends_with(".zip")
        || fs::read(archive_path)
            .map(|b| b.starts_with(b"PK\x03\x04"))
            .unwrap_or(false);
    if is_zip {
        let unzip = find_in_path("unzip")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unzip bulunamadı"))?;
        let list = run_cmd_timeout(&unzip, &["-Z1", &archive_path.display().to_string()], None, Duration::from_secs(15))?;
        if !list.status.success() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "ZIP arşivi okunamadı"));
        }
        for line in String::from_utf8_lossy(&list.stdout).lines() {
            validate_archive_entry(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        let ext = run_cmd_timeout(
            &unzip,
            &["-q", &archive_path.display().to_string(), "-d", &dest_dir.display().to_string()],
            None,
            Duration::from_secs(60),
        )?;
        if !ext.status.success() {
            return Err(io::Error::other("ZIP çıkarma başarısız"));
        }
        verify_no_escaping_symlinks(dest_dir, &fs::canonicalize(dest_dir)?)?;
    } else {
        let tar = find_in_path("tar")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "tar bulunamadı"))?;
        let list = run_cmd_timeout(&tar, &["-tf", &archive_path.display().to_string()], None, Duration::from_secs(20))?;
        if !list.status.success() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Tar arşivi bozuk veya okunamadı"));
        }
        for line in String::from_utf8_lossy(&list.stdout).lines() {
            validate_archive_entry(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        let ext = run_cmd_timeout(
            &tar,
            &[
                "--no-same-owner",
                "--no-same-permissions",
                "-xf",
                &archive_path.display().to_string(),
                "-C",
                &dest_dir.display().to_string(),
            ],
            None,
            Duration::from_secs(90),
        )?;
        if !ext.status.success() {
            return Err(io::Error::other("Tar arşivi çıkarılamadı"));
        }
        // Verify no extracted symlink escapes `dest_dir`!
        verify_no_escaping_symlinks(dest_dir, &fs::canonicalize(dest_dir)?)?;
    }
    make_tree_user_writable(dest_dir);
    Ok(())
}

fn verify_no_escaping_symlinks(dir: &Path, root_canon: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let p = entry.path();
        let meta = p.symlink_metadata()?;
        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&p)?;
            if link_target.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Arşiv içinde mutlak sembolik bağ reddedildi: {}", p.display()),
                ));
            }
            if let Ok(resolved) = fs::canonicalize(&p)
                && !resolved.starts_with(root_canon) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Arşiv dışına çıkan sembolik bağ reddedildi: {}", p.display()),
                    ));
                }
        } else if meta.is_dir() {
            verify_no_escaping_symlinks(&p, root_canon)?;
        }
    }
    Ok(())
}

fn locate_theme_root_in_extracted(extracted_root: &Path, desired_name: &str) -> Option<PathBuf> {
    let (base_name, _) = strip_size_suffix(desired_name);
    let is_theme_dir = |p: &Path| p.join("index.theme").is_file() || p.join("cursors").is_dir();
    if is_theme_dir(extracted_root) {
        return Some(extracted_root.to_path_buf());
    }
    let children: Vec<PathBuf> = fs::read_dir(extracted_root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();

    // Exact match at depth 1
    for c in &children {
        let cname = c.file_name().unwrap_or_default().to_string_lossy();
        if (cname.eq_ignore_ascii_case(desired_name) || cname.eq_ignore_ascii_case(base_name)) && is_theme_dir(c) {
            return Some(c.clone());
        }
    }
    // Check depth 2..3 (e.g. GitHub repo wrapper `Mibea-Hatter-abc1234/Hatter/`)
    for c in &children {
        if let Ok(sub_entries) = fs::read_dir(c) {
            for s in sub_entries.flatten() {
                let sp = s.path();
                if sp.is_dir() {
                    let sname = sp.file_name().unwrap_or_default().to_string_lossy();
                    if (sname.eq_ignore_ascii_case(desired_name) || sname.eq_ignore_ascii_case(base_name))
                        && is_theme_dir(&sp)
                    {
                        return Some(sp);
                    }
                    if let Ok(sub3) = fs::read_dir(&sp) {
                        for s3 in sub3.flatten() {
                            let sp3 = s3.path();
                            if sp3.is_dir() {
                                let s3name = sp3.file_name().unwrap_or_default().to_string_lossy();
                                if (s3name.eq_ignore_ascii_case(desired_name)
                                    || s3name.eq_ignore_ascii_case(base_name))
                                    && is_theme_dir(&sp3)
                                {
                                    return Some(sp3);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // Single-directory wrapper fallback ONLY when it looks like a ready theme (not a raw build-script repo with install.sh/meson.build + src/)
    if children.len() == 1 && is_theme_dir(&children[0]) {
        let root = &children[0];
        let is_build_repo = (root.join("install.sh").is_file() || root.join("meson.build").is_file()) && root.join("src").is_dir();
        let cname = root.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let b_low = base_name.to_lowercase();
        if !is_build_repo && (cname.contains(&b_low) || (!cname.contains("light") && !cname.contains("dark"))) {
            return Some(root.clone());
        }
    }
    None
}

/// Creates a `.tar.zst` backup of an existing theme directory inside `backups_dir` for 1-click checkpoint rollback!
pub fn backup_theme_directory(target_dir: &Path, backups_dir: &Path, slug: &str) -> io::Result<Option<PathBuf>> {
    let Ok(meta) = target_dir.symlink_metadata() else {
        return Ok(None);
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Hedef tema dizini bir sembolik bağ ({}); üzerine yazılamaz.", target_dir.display()),
        ));
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(backups_dir)?;
    let archive = backups_dir.join(format!("{slug}.tar.zst"));
    let Some(parent) = target_dir.parent() else {
        return Ok(None);
    };
    let Some(dir_name) = target_dir.file_name() else {
        return Ok(None);
    };
    let tar = find_in_path("tar")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Yedekleme için `tar` bulunamadı"))?;
    let out = run_cmd_timeout(
        &tar,
        &[
            "--zstd",
            "-cf",
            &archive.display().to_string(),
            "-C",
            &parent.display().to_string(),
            &dir_name.to_string_lossy(),
        ],
        None,
        Duration::from_secs(45),
    )?;
    if out.status.success() && archive.is_file() {
        Ok(Some(archive))
    } else {
        Err(io::Error::other(format!(
            "Tema geri dönüş yedeği alınamadı: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

fn collect_top_level_symlinks(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut links = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.path().symlink_metadata().map(|m| m.file_type().is_symlink()).unwrap_or(false) {
                let lname = e.file_name().to_string_lossy().to_string();
                if let Ok(tgt) = fs::read_link(e.path()) {
                    links.push((lname, tgt));
                }
            }
        }
    }
    links
}

fn detect_custom_cursor_sizes(theme_name: &str, target_dir: &Path) -> Vec<u32> {
    let mut custom_sizes: Vec<u32> = Vec::new();
    let is_cursor_dir = target_dir.join("cursors").is_dir();
    if is_cursor_dir
        && let (_, Some(suffix_sz)) = strip_size_suffix(theme_name) {
            custom_sizes.push(suffix_sz);
        }
    for rel in ["cursors/default", "cursors/left_ptr"] {
        if let Ok(cur_bytes) = fs::read(target_dir.join(rel)) {
            for sz in inspect_xcursor_sizes(&cur_bytes) {
                if !matches!(sz, 24 | 32 | 48 | 64 | 96) && !custom_sizes.contains(&sz) {
                    custom_sizes.push(sz);
                }
            }
            if !custom_sizes.is_empty() {
                break;
            }
        }
    }
    custom_sizes.sort();
    custom_sizes
}

fn refresh_icon_cache_if_needed(target_dir: &Path) {
    if target_dir.join("index.theme").is_file()
        && let Some(gtk_cache) = find_user_tool("gtk-update-icon-cache")
            .or_else(|| find_user_tool("gtk4-update-icon-cache"))
        {
            let _ = run_cmd_timeout(
                &gtk_cache,
                &["-f", "-t", &target_dir.display().to_string()],
                None,
                Duration::from_secs(20),
            );
        }
}

/// Downloads & atomically installs an updated Icon, Cursor, or GTK/Shell theme from a release archive or source tarball,
/// automatically preserving custom Xcursor pixel sizes (like `14px` in `GoogleDot-Black-14`) and creating a rollback backup!
#[allow(clippy::too_many_arguments)]
pub fn apply_theme_archive_update<F>(
    theme_name: &str,
    target_dir: &Path,
    download_url: &str,
    source_repo_url: &str,
    new_version: &str,
    new_commit: Option<&str>,
    backups_dir: &Path,
    mut on_log: F,
) -> io::Result<()>
where
    F: FnMut(&str),
{
    if !download_url.starts_with("https://") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Yalnızca HTTPS indirme adresleri kabul edilir"));
    }
    let curl = find_in_path("curl")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "curl bulunamadı"))?;

    // 1. Detect existing custom Xcursor sizes & symlinks BEFORE touching the target
    let custom_sizes = detect_custom_cursor_sizes(theme_name, target_dir);
    let preserved_links = collect_top_level_symlinks(target_dir);

    let parent = target_dir
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Geçersiz hedef tema dizini"))?;
    fs::create_dir_all(parent)?;

    let stage_root = parent.join(format!(".refit-stage-{}-{}", theme_name, std::process::id()));
    let _ = fs::remove_dir_all(&stage_root);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&stage_root)?;

    let result = (|| -> io::Result<()> {
        let url_path = download_url.split(['?', '#']).next().unwrap_or(download_url).to_ascii_lowercase();
        let ext_guess = if url_path.ends_with(".zip") {
            "archive.zip"
        } else if url_path.ends_with(".tar.xz") || url_path.ends_with(".txz") {
            "archive.tar.xz"
        } else if url_path.ends_with(".tar.bz2") || url_path.ends_with(".tbz2") {
            "archive.tar.bz2"
        } else if url_path.ends_with(".tar.zst") {
            "archive.tar.zst"
        } else {
            "archive.tar.gz"
        };
        let dl_file = stage_root.join(ext_guess);
        on_log(&format!("[tema] İndiriliyor: {download_url}\n"));

        let dl = run_cmd_timeout(
            &curl,
            &[
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--connect-timeout",
                "15",
                "--max-time",
                "120",
                "--max-filesize",
                "268435456",
                "-H",
                "User-Agent: Refit-Updater",
                "-o",
                &dl_file.display().to_string(),
                download_url,
            ],
            None,
            Duration::from_secs(130),
        )?;
        if !dl.status.success() {
            return Err(io::Error::other(format!(
                "İndirme başarısız: {}",
                String::from_utf8_lossy(&dl.stderr).trim()
            )));
        }

        let unpack_dir = stage_root.join("unpacked");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&unpack_dir)?;
        on_log("[tema] Arşiv güvenlik denetiminden geçiriliyor ve açılıyor…\n");
        verify_and_extract_archive(&dl_file, &unpack_dir)?;

        let found_theme = locate_theme_root_in_extracted(&unpack_dir, theme_name).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Arşiv içinde `{theme_name}` için geçerli `index.theme` veya `cursors/` bulunamadı"),
            )
        })?;

        // Synthesize custom Xcursor pixel sizes (e.g. 14px!) if applicable
        if !custom_sizes.is_empty() && found_theme.join("cursors").is_dir() {
            let count = inject_custom_xcursor_sizes_in_dir(&found_theme.join("cursors"), &custom_sizes)?;
            on_log(&format!(
                "[tema] Özel imleç boyutları ({:?} px) {} imleç dosyasına kayıpsız işlendi.\n",
                custom_sizes, count
            ));
        }

        // Preserve compatibility symlinks if previous dir had any
        for (lname, ltgt) in preserved_links {
            let link_dest = found_theme.join(&lname);
            if link_dest.symlink_metadata().is_err() {
                let _ = symlink(ltgt, link_dest);
            }
        }

        // Write `.refit-manifest.json` so future scans know exact installed tag/commit
        let manifest = ThemeInstallManifest {
            source_url: source_repo_url.to_string(),
            strategy: if new_commit.is_some() {
                "source_tarball".into()
            } else {
                "release_archive".into()
            },
            installed_version: new_version.to_string(),
            installed_commit: new_commit.map(str::to_string),
            asset_name: download_url.rsplit('/').next().map(str::to_string),
            custom_cursor_sizes: custom_sizes,
            updated_at_epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        };
        let mjson = serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?;
        let mut mf = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o644)
            .open(found_theme.join(".refit-manifest.json"))?;
        mf.write_all(mjson.as_bytes())?;
        mf.flush()?;

        // Backup existing theme for checkpoint rollback!
        if let Some(bak) = backup_theme_directory(target_dir, backups_dir, theme_name)? {
            on_log(&format!("[tema] Geri dönüş yedeği alındı: {}\n", bak.display()));
        }

        // Atomic swap (`target_dir` <-> `found_theme`)
        let prev_swap = parent.join(format!(".{theme_name}.refit-prev"));
        let _ = fs::remove_dir_all(&prev_swap);
        let had_existing = target_dir.symlink_metadata().is_ok();
        if had_existing {
            fs::rename(target_dir, &prev_swap)?;
        }
        if let Err(e) = fs::rename(&found_theme, target_dir) {
            if had_existing {
                let _ = fs::rename(&prev_swap, target_dir);
            }
            return Err(e);
        }
        if had_existing {
            let _ = fs::remove_dir_all(&prev_swap);
        }

        refresh_icon_cache_if_needed(target_dir);
        on_log(&format!("[tema] `{theme_name}` başarıyla `{new_version}` sürümüne güncellendi!\n"));
        Ok(())
    })();

    let _ = fs::remove_dir_all(&stage_root);
    result
}

/// Applies an already-downloaded local archive file onto `target_dir` with full Xcursor size synthesis,
/// `.tar.zst` rollback backup, atomic directory swap, and `.refit-manifest.json` persistence.
#[allow(clippy::too_many_arguments)]
pub fn install_local_theme_archive<F>(
    theme_name: &str,
    target_dir: &Path,
    archive_file: &Path,
    source_repo_url: &str,
    new_version: &str,
    new_commit: Option<&str>,
    backups_dir: &Path,
    mut on_log: F,
) -> io::Result<()>
where
    F: FnMut(&str),
{
    let custom_sizes = detect_custom_cursor_sizes(theme_name, target_dir);
    let preserved_links = collect_top_level_symlinks(target_dir);

    let parent = target_dir
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Geçersiz hedef tema dizini"))?;
    fs::create_dir_all(parent)?;

    let stage_root = parent.join(format!(".refit-localstage-{}-{}", theme_name, std::process::id()));
    let _ = fs::remove_dir_all(&stage_root);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&stage_root)?;

    let res = (|| -> io::Result<()> {
        let unpack_dir = stage_root.join("unpacked");
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&unpack_dir)?;
        verify_and_extract_archive(archive_file, &unpack_dir)?;
        let found_theme = locate_theme_root_in_extracted(&unpack_dir, theme_name).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "Arşiv içinde geçerli tema kökü bulunamadı")
        })?;
        if !custom_sizes.is_empty() && found_theme.join("cursors").is_dir() {
            let count = inject_custom_xcursor_sizes_in_dir(&found_theme.join("cursors"), &custom_sizes)?;
            on_log(&format!("[tema] {} imleç dosyasına {:?} px işlendi.\n", count, custom_sizes));
        }
        for (lname, ltgt) in preserved_links {
            let link_dest = found_theme.join(&lname);
            if link_dest.symlink_metadata().is_err() {
                let _ = symlink(ltgt, link_dest);
            }
        }
        let manifest = ThemeInstallManifest {
            source_url: source_repo_url.to_string(),
            strategy: "release_archive".into(),
            installed_version: new_version.to_string(),
            installed_commit: new_commit.map(str::to_string),
            asset_name: archive_file.file_name().map(|n| n.to_string_lossy().to_string()),
            custom_cursor_sizes: custom_sizes,
            updated_at_epoch: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        };
        fs::write(
            found_theme.join(".refit-manifest.json"),
            serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?,
        )?;
        let _ = backup_theme_directory(target_dir, backups_dir, theme_name)?;
        let prev_swap = parent.join(format!(".{theme_name}.refit-prev"));
        let _ = fs::remove_dir_all(&prev_swap);
        let had_existing = target_dir.symlink_metadata().is_ok();
        if had_existing {
            fs::rename(target_dir, &prev_swap)?;
        }
        if let Err(e) = fs::rename(&found_theme, target_dir) {
            if had_existing {
                let _ = fs::rename(&prev_swap, target_dir);
            }
            return Err(e);
        }
        if had_existing {
            let _ = fs::remove_dir_all(&prev_swap);
        }
        refresh_icon_cache_if_needed(target_dir);
        Ok(())
    })();

    let _ = fs::remove_dir_all(&stage_root);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_blob_sha1_matches_git_hash_object_standard() {
        // `printf "hello world\n" | git hash-object --stdin` == `3b18e512dba79e4c8300dd08aeb37f8e728b8dad`
        assert_eq!(
            git_blob_sha1_hex(b"hello world\n"),
            "3b18e512dba79e4c8300dd08aeb37f8e728b8dad"
        );
    }

    #[test]
    fn xcursor_binary_roundtrip_and_14px_animated_synthesis() {
        let frames = vec![
            XcursorImageFrame {
                subtype: 24,
                width: 24,
                height: 24,
                xhot: 6,
                yhot: 4,
                delay: 30,
                pixels_bgra: vec![0x80; 24 * 24 * 4],
            },
            XcursorImageFrame {
                subtype: 24,
                width: 24,
                height: 24,
                xhot: 6,
                yhot: 4,
                delay: 30,
                pixels_bgra: vec![0xFF; 24 * 24 * 4],
            },
        ];
        let raw = encode_xcursor_frames(0x0001_0000, &frames);
        assert_eq!(inspect_xcursor_sizes(&raw), vec![24]);

        let tmp = std::env::temp_dir().join(format!("refit-xcur-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let cur_file = tmp.join("watch");
        fs::write(&cur_file, &raw).unwrap();

        let count = inject_custom_xcursor_sizes_in_dir(&tmp, &[14]).unwrap();
        assert_eq!(count, 1);

        let updated_bytes = fs::read(&cur_file).unwrap();
        assert_eq!(inspect_xcursor_sizes(&updated_bytes), vec![14, 24]);

        let (_, parsed_after) = parse_xcursor_frames(&updated_bytes).unwrap();
        // Both animation frames must be synthesized at 14x14 (2 original + 2 synthesized = 4 frames)!
        assert_eq!(parsed_after.len(), 4);
        let f14: Vec<_> = parsed_after.iter().filter(|f| f.subtype == 14).collect();
        assert_eq!(f14.len(), 2);
        assert_eq!((f14[0].width, f14[0].height), (14, 14));
        assert_eq!(f14[0].delay, 30);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn full_cursor_archive_install_preserves_14px_creates_zst_backup_and_manifest() {
        let root = std::env::temp_dir().join(format!("refit-cur-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let icons_dir = root.join("icons");
        let existing_theme = icons_dir.join("GoogleDot-Black-14");
        fs::create_dir_all(existing_theme.join("cursors")).unwrap();
        fs::write(
            existing_theme.join("index.theme"),
            "[Icon Theme]\nName=GoogleDot-Black-14\nComment=Old v1.9\n",
        )
        .unwrap();
        let old_cur = encode_xcursor_frames(
            0x0001_0000,
            &[
                XcursorImageFrame {
                    subtype: 14,
                    width: 14,
                    height: 14,
                    xhot: 2,
                    yhot: 2,
                    delay: 50,
                    pixels_bgra: vec![0xAA; 14 * 14 * 4],
                },
                XcursorImageFrame {
                    subtype: 24,
                    width: 24,
                    height: 24,
                    xhot: 4,
                    yhot: 4,
                    delay: 50,
                    pixels_bgra: vec![0xAA; 24 * 24 * 4],
                },
            ],
        );
        fs::write(existing_theme.join("cursors/default"), &old_cur).unwrap();

        // Build upstream release archive `GoogleDot-Black.tar.gz` containing ONLY 24px and 32px + intra-archive symlink
        let upstream_src = root.join("upstream_build/GoogleDot-Black");
        fs::create_dir_all(upstream_src.join("cursors")).unwrap();
        fs::write(
            upstream_src.join("index.theme"),
            "[Icon Theme]\nName=GoogleDot-Black\nComment=New v2.0.2\n",
        )
        .unwrap();
        let new_cur = encode_xcursor_frames(
            0x0001_0000,
            &[
                XcursorImageFrame {
                    subtype: 24,
                    width: 24,
                    height: 24,
                    xhot: 4,
                    yhot: 4,
                    delay: 50,
                    pixels_bgra: vec![0xCC; 24 * 24 * 4],
                },
                XcursorImageFrame {
                    subtype: 32,
                    width: 32,
                    height: 32,
                    xhot: 5,
                    yhot: 5,
                    delay: 50,
                    pixels_bgra: vec![0xDD; 32 * 32 * 4],
                },
            ],
        );
        fs::write(upstream_src.join("cursors/default"), &new_cur).unwrap();
        symlink("default", upstream_src.join("cursors/left_ptr")).unwrap();

        let tar_gz = root.join("GoogleDot-Black.tar.gz");
        let tar = find_in_path("tar").unwrap();
        let pack = run_cmd_timeout(
            &tar,
            &[
                "-czf",
                &tar_gz.display().to_string(),
                "-C",
                &root.join("upstream_build").display().to_string(),
                "GoogleDot-Black",
            ],
            None,
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(pack.status.success());

        let backups_dir = root.join("backups");
        let mut logs = String::new();
        install_local_theme_archive(
            "GoogleDot-Black-14",
            &existing_theme,
            &tar_gz,
            "https://github.com/ful1e5/Google_Cursor",
            "v2.0.2",
            None,
            &backups_dir,
            |s| logs.push_str(s),
        )
        .unwrap();

        // 1. Verify updated cursor has synthesized 14px + upstream 24px & 32px!
        let installed_cur = fs::read(existing_theme.join("cursors/default")).unwrap();
        assert_eq!(inspect_xcursor_sizes(&installed_cur), vec![14, 24, 32]);
        assert!(existing_theme.join("cursors/left_ptr").symlink_metadata().unwrap().file_type().is_symlink());

        // 2. Verify `.refit-manifest.json` recorded `v2.0.2` and `custom_cursor_sizes: [14]`
        let mf_txt = fs::read_to_string(existing_theme.join(".refit-manifest.json")).unwrap();
        let mf: ThemeInstallManifest = serde_json::from_str(&mf_txt).unwrap();
        assert_eq!(mf.installed_version, "v2.0.2");
        assert_eq!(mf.custom_cursor_sizes, vec![14]);

        // 3. Verify `.tar.zst` rollback backup exists and cleanly restores v1.9!
        let zst_bak = backups_dir.join("GoogleDot-Black-14.tar.zst");
        assert!(zst_bak.is_file());
        fs::remove_dir_all(&existing_theme).unwrap();
        let restore = run_cmd_timeout(
            &tar,
            &[
                "--zstd",
                "-xf",
                &zst_bak.display().to_string(),
                "-C",
                &icons_dir.display().to_string(),
            ],
            None,
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(restore.status.success());
        let restored_idx = fs::read_to_string(existing_theme.join("index.theme")).unwrap();
        assert!(restored_idx.contains("Old v1.9"));

        let _ = fs::remove_dir_all(&root);
    }
}
