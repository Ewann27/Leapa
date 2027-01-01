//! Hard storage quota auto-cleaner for the clips folder (Slice 3c).
//!
//! When the clips folder exceeds the configured max GB, the oldest **unpinned**
//! clips are deleted first; pinned / bookmarked clips are never touched. The
//! ordering is pure and unit-tested ([`plan_eviction`]).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// One clip file in the clips folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipFile {
    /// Clip id = file name (e.g. `leapa_replay_1798751159.mp4`).
    pub id: String,
    pub path: PathBuf,
    pub bytes: u64,
    /// Last-modified time in milliseconds since the Unix epoch (oldest = smallest).
    pub modified_ms: u128,
    /// Pinned / bookmarked: the cleaner must never delete it.
    pub pinned: bool,
}

/// Pure eviction plan: which clips to delete (in deletion order) and the
/// resulting folder size.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvictionPlan {
    /// Unpinned clips to delete, **oldest first** (ties broken by id).
    pub delete: Vec<ClipFile>,
    /// Total bytes remaining after the planned deletions.
    pub bytes_after: u64,
    /// Bytes kept in pinned clips (for reporting / over-quota diagnostics).
    pub pinned_bytes: u64,
}

impl EvictionPlan {
    /// True when the folder is still over quota after deleting every unpinned clip.
    pub fn over_quota(&self, quota_bytes: u64) -> bool {
        self.bytes_after > quota_bytes
    }
}

/// Plan eviction of the oldest unpinned clips until the total size fits
/// `quota_bytes`. Pinned clips are never selected. If the pinned clips alone
/// exceed the quota, nothing pinned is touched and the plan reports the
/// remaining over-quota size.
pub fn plan_eviction(files: &[ClipFile], quota_bytes: u64) -> EvictionPlan {
    let total: u64 = files.iter().map(|f| f.bytes).sum();
    let pinned_bytes: u64 = files.iter().filter(|f| f.pinned).map(|f| f.bytes).sum();
    if total <= quota_bytes {
        return EvictionPlan {
            delete: Vec::new(),
            bytes_after: total,
            pinned_bytes,
        };
    }
    let mut candidates: Vec<&ClipFile> = files.iter().filter(|f| !f.pinned).collect();
    candidates.sort_by(|a, b| {
        a.modified_ms
            .cmp(&b.modified_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut remaining = total;
    let mut delete = Vec::new();
    for c in candidates {
        if remaining <= quota_bytes {
            break;
        }
        remaining -= c.bytes;
        delete.push(c.clone());
    }
    EvictionPlan {
        delete,
        bytes_after: remaining,
        pinned_bytes,
    }
}

/// Scan `dir` for clip files (`*.mp4`, case-insensitive). Missing folder → empty.
pub fn scan_clips(dir: &Path, pinned: &[String]) -> Vec<ClipFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_ascii_lowercase().ends_with(".mp4") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis())
            .unwrap_or(0);
        out.push(ClipFile {
            pinned: pinned.iter().any(|p| p == &name),
            id: name,
            path,
            bytes: meta.len(),
            modified_ms,
        });
    }
    out
}

/// Result of enforcing the quota on disk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupReport {
    pub scanned: usize,
    /// Ids deleted, in deletion order (oldest unpinned first).
    pub deleted: Vec<String>,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub pinned_bytes: u64,
    /// True when pinned clips alone keep the folder over quota.
    pub over_quota: bool,
}

/// Enforce the quota on `dir`: delete the oldest unpinned clips until the
/// folder fits `quota_bytes`. Pinned clips are never deleted.
pub fn enforce_quota(
    dir: &Path,
    quota_bytes: u64,
    pinned: &[String],
) -> std::io::Result<CleanupReport> {
    let files = scan_clips(dir, pinned);
    let bytes_before: u64 = files.iter().map(|f| f.bytes).sum();
    let plan = plan_eviction(&files, quota_bytes);
    let mut deleted = Vec::new();
    let mut bytes_after = plan.bytes_after;
    for f in &plan.delete {
        match std::fs::remove_file(&f.path) {
            Ok(()) => deleted.push(f.id.clone()),
            Err(e) => {
                // A clip we could not delete still occupies space; report it honestly.
                bytes_after += f.bytes;
                let _ = e;
            }
        }
    }
    Ok(CleanupReport {
        scanned: files.len(),
        deleted,
        bytes_before,
        bytes_after,
        pinned_bytes: plan.pinned_bytes,
        over_quota: bytes_after > quota_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(id: &str, bytes: u64, modified_ms: u128, pinned: bool) -> ClipFile {
        ClipFile {
            id: id.into(),
            path: PathBuf::from(id),
            bytes,
            modified_ms,
            pinned,
        }
    }

    fn ids(plan: &EvictionPlan) -> Vec<&str> {
        plan.delete.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn under_quota_deletes_nothing() {
        let files = vec![clip("a", 100, 1, false), clip("b", 100, 2, false)];
        let p = plan_eviction(&files, 1000);
        assert!(p.delete.is_empty());
        assert_eq!(p.bytes_after, 200);
        assert!(!p.over_quota(1000));
    }

    #[test]
    fn evicts_oldest_unpinned_first_until_under_quota() {
        // Total 500, quota 250: delete oldest (a=100) -> 400, then b=100 -> 300,
        // then c=100 -> 200 <= 250. d/e (newer) stay.
        let files = vec![
            clip("e", 100, 50, false),
            clip("c", 100, 30, false),
            clip("a", 100, 10, false),
            clip("b", 100, 20, false),
            clip("d", 100, 40, false),
        ];
        let p = plan_eviction(&files, 250);
        assert_eq!(ids(&p), ["a", "b", "c"]);
        assert_eq!(p.bytes_after, 200);
        assert!(!p.over_quota(250));
    }

    #[test]
    fn eviction_plan_continues_until_fit_or_all_unpinned_gone() {
        let files = vec![
            clip("a", 300, 1, true),
            clip("b", 200, 2, false),
            clip("c", 200, 3, false),
            clip("d", 200, 4, false),
        ];
        let p = plan_eviction(&files, 500);
        assert_eq!(ids(&p), ["b", "c"], "700 after b still > 500 so c goes too");
        assert_eq!(p.bytes_after, 500);
        assert_eq!(p.pinned_bytes, 300);
        assert!(!p.over_quota(500));
    }

    #[test]
    fn all_pinned_deletes_nothing_and_reports_over_quota() {
        let files = vec![clip("a", 400, 1, true), clip("b", 400, 2, true)];
        let p = plan_eviction(&files, 500);
        assert!(p.delete.is_empty());
        assert_eq!(p.bytes_after, 800);
        assert_eq!(p.pinned_bytes, 800);
        assert!(p.over_quota(500));
    }

    #[test]
    fn equal_mtime_ties_break_by_id_deterministically() {
        let files = vec![
            clip("c", 100, 7, false),
            clip("a", 100, 7, false),
            clip("b", 100, 7, false),
        ];
        let p = plan_eviction(&files, 150);
        assert_eq!(ids(&p), ["a", "b"]);
        assert_eq!(p.bytes_after, 100);
    }

    #[test]
    fn scanning_and_enforcing_on_disk_removes_oldest_unpinned_only() {
        let dir = std::env::temp_dir().join("leapa_quota_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 4 clips x 1000 bytes; a is pinned. Give distinct mtimes.
        let now = std::time::SystemTime::now();
        for (i, name) in ["a.mp4", "b.mp4", "c.mp4", "d.mp4"].iter().enumerate() {
            let p = dir.join(name);
            std::fs::write(&p, vec![0u8; 1000]).unwrap();
            let t = now - std::time::Duration::from_secs(100 - i as u64 * 10);
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(t).unwrap();
        }
        // A non-mp4 file is ignored.
        std::fs::write(dir.join("notes.txt"), vec![0u8; 5000]).unwrap();

        let pinned = vec!["a.mp4".to_string()];
        let files = scan_clips(&dir, &pinned);
        assert_eq!(files.len(), 4);
        assert!(files.iter().find(|f| f.id == "a.mp4").unwrap().pinned);

        // Quota 2500 bytes: 4000 total -> delete b (oldest unpinned) -> 3000 >
        // 2500 -> delete c -> 2000 <= 2500. Pinned a stays, d stays.
        let report = enforce_quota(&dir, 2500, &pinned).unwrap();
        assert_eq!(report.scanned, 4);
        assert_eq!(
            report.deleted,
            vec!["b.mp4".to_string(), "c.mp4".to_string()]
        );
        assert_eq!(report.bytes_before, 4000);
        assert_eq!(report.bytes_after, 2000);
        assert_eq!(report.pinned_bytes, 1000);
        assert!(!report.over_quota);
        assert!(dir.join("a.mp4").exists(), "pinned clip must survive");
        assert!(dir.join("d.mp4").exists(), "newest clip must survive");
        assert!(!dir.join("b.mp4").exists());
        assert!(!dir.join("c.mp4").exists());
        assert!(
            dir.join("notes.txt").exists(),
            "non-clip files are never touched"
        );

        // Quota smaller than the pinned clip: deletes the remaining unpinned one
        // and reports over-quota honestly.
        let report2 = enforce_quota(&dir, 500, &pinned).unwrap();
        assert_eq!(report2.deleted, vec!["d.mp4".to_string()]);
        assert_eq!(report2.bytes_after, 1000);
        assert_eq!(report2.pinned_bytes, 1000);
        assert!(report2.over_quota);
        assert!(dir.join("a.mp4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
