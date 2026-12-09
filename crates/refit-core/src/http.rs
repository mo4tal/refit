// SPDX-License-Identifier: GPL-3.0-or-later
// Lightweight Pooled HTTPS Fetcher + SQLite ETag (`304 Not Modified`) Cache (zero extra crate deps).

use crate::preflight::{find_in_path, run_cmd_timeout};
use crate::storage::RefitStore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedHttpEntry {
    ts: u64,
    etag: Option<String>,
    body: String,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Fetches `url` over HTTPS using `curl` with optional SQLite `meta_kv` TTL + `If-None-Match` ETag revalidation.
pub fn http_get_cached(
    url: &str,
    ttl_secs: u64,
    bypass_cache: bool,
    timeout_secs: u64,
    store: Option<&RefitStore>,
) -> Option<String> {
    if !url.starts_with("https://") {
        return None;
    }
    let cache_key = format!("http_etag:{url}");
    let now = now_epoch();

    let prev_entry = if !bypass_cache {
        store
            .and_then(|st| st.get_meta(&cache_key).ok().flatten())
            .and_then(|raw| serde_json::from_str::<CachedHttpEntry>(&raw).ok())
    } else {
        None
    };

    if let Some(ref entry) = prev_entry
        && now.saturating_sub(entry.ts) < ttl_secs {
            return Some(entry.body.clone());
        }

    let curl = find_in_path("curl")?;
    let max_t = timeout_secs.to_string();
    let mut args = vec![
        "-sS",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        &max_t,
        "-D",
        "-",
        "-w",
        "\n__REFIT_HTTP_CODE__:%{http_code}",
    ];
    let etag_hdr;
    if let Some(ref entry) = prev_entry
        && let Some(ref etag) = entry.etag {
            etag_hdr = format!("If-None-Match: {etag}");
            args.push("-H");
            args.push(&etag_hdr);
        }
    args.push(url);

    let out = run_cmd_timeout(&curl, &args, None, Duration::from_secs(timeout_secs + 2)).ok()?;
    if !out.status.success() {
        return prev_entry.map(|e| e.body);
    }

    let raw_all = String::from_utf8_lossy(&out.stdout);
    let (resp_with_hdrs, code_str) = raw_all.rsplit_once("\n__REFIT_HTTP_CODE__:")?;
    let status_code = code_str.trim().parse::<u16>().unwrap_or(0);

    if status_code == 304 {
        if let Some(mut entry) = prev_entry {
            entry.ts = now;
            if let (Some(st), Ok(ser)) = (store, serde_json::to_string(&entry)) {
                let _ = st.set_meta(&cache_key, &ser);
            }
            return Some(entry.body);
        }
        return None;
    }

    if !(200..300).contains(&status_code) {
        return None;
    }

    let (hdrs, body) = resp_with_hdrs
        .rsplit_once("\r\n\r\n")
        .or_else(|| resp_with_hdrs.rsplit_once("\n\n"))
        .unwrap_or(("", resp_with_hdrs));

    let etag = hdrs.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("etag") {
            let clean = v.trim();
            (!clean.is_empty()).then(|| clean.to_string())
        } else {
            None
        }
    });

    let body_str = body.to_string();
    if let Some(st) = store {
        let entry = CachedHttpEntry {
            ts: now,
            etag,
            body: body_str.clone(),
        };
        if let Ok(ser) = serde_json::to_string(&entry) {
            let _ = st.set_meta(&cache_key, &ser);
        }
    }
    Some(body_str)
}

/// Fetches a batch of HTTPS URLs concurrently using a bounded `std::thread::scope` pool.
pub fn http_get_batch(urls: &[String], max_workers: usize, ttl_secs: u64, timeout_secs: u64) -> HashMap<String, String> {
    if urls.is_empty() {
        return HashMap::new();
    }
    let queue = Mutex::new(urls.to_vec());
    let results = Mutex::new(HashMap::new());
    let workers = max_workers.clamp(1, 8).min(urls.len());

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let store = RefitStore::open(&RefitStore::default_db_path()).ok();
                loop {
                    let next = queue.lock().unwrap().pop();
                    let Some(url) = next else {
                        break;
                    };
                    if let Some(body) = http_get_cached(&url, ttl_secs, false, timeout_secs, store.as_ref()) {
                        results.lock().unwrap().insert(url, body);
                    }
                }
            });
        }
    });

    results.into_inner().unwrap()
}
