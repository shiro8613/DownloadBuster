use crate::{
    config::Observer,
    correlate::{Job, Tree},
};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub fn safe(m: &fs::Metadata) -> bool {
    // Reparse point, offline, recall-on-open, recall-on-data-access.
    m.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000) == 0
}

pub fn scan(job: &Job, c: &Observer) -> Option<Tree> {
    let deadline = Instant::now() + Duration::from_millis(c.folder_scan_timeout_ms);
    let mut tree = Tree {
        complete: true,
        ..Default::default()
    };
    let mut dirs = vec![(job.path.clone(), 0)];
    let mut entries = 0;
    while let Some((p, depth)) = dirs.pop() {
        if job.stop.load(Ordering::Relaxed) {
            return None;
        }
        if Instant::now() >= deadline {
            tree.complete = false;
            break;
        }
        let Ok(before) = fs::symlink_metadata(&p) else {
            tree.complete = false;
            continue;
        };
        if !safe(&before) || !before.is_dir() || depth > 128 {
            tree.complete = false;
            continue;
        }
        let Ok(iter) = fs::read_dir(&p) else {
            tree.complete = false;
            continue;
        };
        for entry in iter {
            if job.stop.load(Ordering::Relaxed) {
                return None;
            }
            entries += 1;
            if entries > c.folder_scan_max_entries || Instant::now() >= deadline {
                tree.complete = false;
                return Some(tree);
            }
            let Ok(entry) = entry else {
                tree.complete = false;
                continue;
            };
            let Ok(m) = entry.metadata() else {
                tree.complete = false;
                continue;
            };
            if !safe(&m) {
                tree.complete = false;
                continue;
            }
            if m.is_dir() {
                dirs.push((entry.path(), depth + 1));
            } else if m.is_file() {
                tree.files.insert(entry.path(), m.len());
            }
        }
        if !fs::symlink_metadata(&p)
            .is_ok_and(|after| safe(&after) && after.last_write_time() == before.last_write_time())
        {
            tree.complete = false;
        }
    }
    Some(tree)
}

#[test]
fn cancelled() {
    use std::sync::{Arc, atomic::AtomicBool};
    let j = Job {
        path: ".".into(),
        id: 1,
        stop: Arc::new(AtomicBool::new(true)),
    };
    assert!(scan(&j, &Observer::default()).is_none());
}
