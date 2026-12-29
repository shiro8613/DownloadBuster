#![forbid(unsafe_code)]

use crate::core::{Batch, Origin, Total};
use operation::Operation;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

mod operation;
#[cfg(test)]
mod tests;

pub const TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Tree {
    pub files: HashMap<PathBuf, u64>,
    pub complete: bool,
}

#[derive(Clone)]
pub struct Snapshot {
    pub group: Instant,
    // Keep the STA's directory registration alive as long as this entry is usable.
    pub _watch: Arc<()>,
    pub bulk: bool,
    pub path: PathBuf,
    pub view: usize,
    pub time: Instant,
    pub origin: Origin,
    pub stamp: (u64, u64),
    // Only UIA may refine a tentative Shell coordinate for this capture.
    pub tentative: bool,
    pub viewport: [i32; 4],
}

pub struct Job {
    pub path: PathBuf,
    pub id: u64,
    pub stop: Arc<AtomicBool>,
}

// A pending scan remembers entries already animated before its result arrives.
enum Scan {
    Unavailable,
    Pending {
        stop: Arc<AtomicBool>,
        consumed: HashSet<PathBuf>,
    },
    Ready(Tree),
}

impl Scan {
    fn tree(&self) -> Option<&Tree> {
        match self {
            Self::Ready(tree) => Some(tree),
            _ => None,
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        // Removing a selection or invalidating its tree also cancels any in-flight job.
        if let Self::Pending { stop, .. } = self {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

struct Record {
    item: Snapshot,
    id: u64,
    scan: Scan,
    consumed: bool,
}

impl Record {
    fn invalidate_scan(&mut self) {
        match &mut self.scan {
            Scan::Pending { .. } => self.scan = Scan::Unavailable,
            Scan::Ready(tree) => tree.complete = false,
            Scan::Unavailable => {}
        }
    }

    fn into_hit(self) -> (Instant, Origin) {
        (self.item.group, self.item.origin)
    }
}

#[derive(Debug)]
pub enum Change {
    Delete(PathBuf, bool),
    Invalidate(PathBuf),
    Dirty(PathBuf),
}

#[derive(Default)]
pub struct Index {
    operation: Option<Operation>,
    updates: HashMap<PathBuf, Instant>,
    probe: Vec<PathBuf>,
    records: HashMap<PathBuf, Record>,
    pending: Vec<(PathBuf, bool)>,
    seen: HashSet<PathBuf>,
    pub deadline: Option<Instant>,
    next: u64,
    // Prevent a delayed snapshot from resurrecting an already consumed entry.
    barrier: Option<Instant>,
}

impl Index {
    pub fn reset(&mut self, now: Instant) {
        self.operation = None;
        self.updates.clear();
        self.probe.clear();
        self.records.clear();
        self.pending.clear();
        self.seen.clear();
        self.deadline = None;
        self.barrier = Some(now);
    }

    pub fn expire(&mut self, now: Instant) {
        self.updates
            .retain(|_, t| now.saturating_duration_since(*t) < TTL);
        self.records.retain(|p, r| {
            now.saturating_duration_since(r.item.time) < TTL
                || self.seen.contains(p)
                || self
                    .operation
                    .as_ref()
                    .is_some_and(|op| op.pins(r.item.group, now))
        });
    }

    // Only the selection associated with this Explorer operation is pinned.
    // A window alone never contributes a file or a byte.
    pub fn progress(
        &mut self,
        group: Instant,
        now: Instant,
        deleting: bool,
    ) -> Option<crate::core::Point> {
        if self
            .operation
            .as_ref()
            .is_none_or(|op| op.group != group && op.awaiting_dialog())
        {
            let recent = self
                .records
                .values()
                .any(|r| r.item.group == group && now.saturating_duration_since(r.item.time) < TTL);
            if !recent {
                return None;
            }
            self.operation = Some(Operation::new(group, now));
        }
        let op = self.operation.as_mut()?;
        if op.group != group {
            return None;
        }
        op.observe(now, deleting);
        if !op.should_pulse(now) {
            return None;
        }
        self.records
            .values()
            .filter(|r| r.item.group == group)
            .min_by_key(|r| r.id)
            .map(|r| r.item.origin.at)
    }

    pub fn close_dialog(&mut self, group: Instant, now: Instant) {
        if let Some(op) = &mut self.operation
            && op.group == group
        {
            op.close(now);
        }
    }

    pub fn has_tail(&self) -> bool {
        self.operation.as_ref().is_some_and(Operation::draining)
    }

    pub fn finish_operation(&mut self, now: Instant) -> Option<Instant> {
        let op = self.operation.as_ref()?;
        if self.deadline.is_some() || !op.expired(now) {
            return None;
        }
        let op = self.operation.take()?;
        self.probe.clear();
        self.updates.clear();
        self.records.retain(|_, r| r.item.group != op.group);
        op.summary()
    }

    // An UPDATEDIR alone, a missing path alone, and a progress percentage
    // alone are all insufficient. Probe only the selected entries of the
    // changed parent while Explorer explicitly reports deletion/recycling.
    pub fn reconcile(&mut self, now: Instant, window: Duration, missing: impl Fn(&Path) -> bool) {
        let Some(op) = &mut self.operation else {
            return;
        };
        if !op.allows_probe(now, !self.probe.is_empty()) {
            return;
        }
        let group = op.group;
        if self.probe.is_empty() && !self.updates.is_empty() {
            self.probe.extend(
                self.records
                    .iter()
                    .filter(|(p, r)| {
                        r.item.group == group
                            && !self.seen.contains(*p)
                            && p.parent()
                                .and_then(|parent| self.updates.get(parent))
                                .is_some_and(|t| {
                                    *t >= r.item.time && now.saturating_duration_since(*t) < TTL
                                })
                    })
                    .map(|(p, _)| p.clone()),
            );
            self.updates.clear();
        }
        // Finish draining a *previously qualified* large update even when the
        // progress window has closed. Never block the worker on the full list.
        if !self.probe.is_empty() {
            op.extend_drain(now, window);
        }
        for _ in 0..256 {
            let Some(path) = self.probe.pop() else { break };
            if self.seen.contains(&path) {
                continue;
            }
            let Some(r) = self.records.get(&path) else {
                continue;
            };
            if r.item.group == group && missing(&path) {
                let dir = r.item.origin.folder;
                // flush() rechecks absence after the normal veto window.
                self.notify(Change::Delete(path, dir), now, window);
            }
        }
    }

    fn valid(&self, r: &Record, now: Instant) -> bool {
        r.item.time <= now
            && (now.duration_since(r.item.time) < TTL
                || self
                    .operation
                    .as_ref()
                    .is_some_and(|op| op.pins(r.item.group, now)))
    }

    fn source(&self, p: &Path, dir: bool, now: Instant) -> Option<&Record> {
        self.records
            .get(p)
            .filter(|r| r.item.origin.folder == dir && self.valid(r, now))
            .or_else(|| {
                if dir {
                    return None;
                }
                p.ancestors()
                    .skip(1)
                    .filter_map(|a| self.records.get(a))
                    .find(|r| {
                        self.valid(r, now) && r.scan.tree().is_some_and(|t| t.files.contains_key(p))
                    })
            })
    }

    pub fn remember(&mut self, mut s: Snapshot) -> Option<Job> {
        if self.barrier.is_some_and(|t| s.time <= t) || self.seen.contains(&s.path) {
            return None;
        }
        if let Some(r) = self.records.get_mut(&s.path) {
            if s.time < r.item.time {
                return None;
            }
            if self
                .operation
                .as_ref()
                .is_some_and(|op| op.group == r.item.group)
                && s.group != r.item.group
                && s.stamp.0 == r.item.stamp.0
            {
                return None;
            }
            if r.item.stamp == s.stamp
                && r.item.origin.folder == s.origin.folder
                && r.item.view == s.view
                && (!matches!(r.scan, Scan::Unavailable) || !r.item.origin.folder)
            {
                if s.tentative && !r.item.tentative && r.item.viewport == s.viewport {
                    s.origin.at = r.item.origin.at;
                    s.tentative = false;
                }
                r.item = s;
                return None;
            }
        }
        if self.records.len() >= 8192 && !self.records.contains_key(&s.path) {
            return None;
        }
        self.next = self.next.wrapping_add(1);
        let job = s.origin.folder.then(|| Job {
            path: s.path.clone(),
            id: self.next,
            stop: Arc::new(AtomicBool::new(false)),
        });
        let scan = job.as_ref().map_or(Scan::Unavailable, |job| Scan::Pending {
            stop: Arc::clone(&job.stop),
            consumed: HashSet::new(),
        });
        self.records.insert(
            s.path.clone(),
            Record {
                item: s,
                id: self.next,
                scan,
                consumed: false,
            },
        );
        job
    }

    pub fn finish(&mut self, job: &Job, mut tree: Option<Tree>) {
        let Some(record) = self.records.get(&job.path) else {
            return;
        };
        if record.id != job.id || job.stop.load(Ordering::Relaxed) {
            return;
        }
        let Scan::Pending { consumed, .. } = &record.scan else {
            return;
        };
        if !consumed.is_empty()
            && let Some(t) = &mut tree
        {
            t.files
                .retain(|file, _| !file.ancestors().any(|path| consumed.contains(path)));
        }
        // A multi-selection must not multiply the per-scan memory budget.
        let used: usize = self
            .records
            .values()
            .filter_map(|r| r.scan.tree())
            .map(|t| t.files.len())
            .sum();
        if let Some(t) = &mut tree
            && used + t.files.len() > 100_000
        {
            t.complete = false;
            let mut available = 100_000usize.saturating_sub(used);
            t.files.retain(|_, _| {
                let keep = available > 0;
                available = available.saturating_sub(1);
                keep
            });
            t.files.shrink_to_fit();
        }
        if let Some(r) = self.records.get_mut(&job.path)
            && r.id == job.id
            && !job.stop.load(Ordering::Relaxed)
        {
            r.scan = tree.map_or(Scan::Unavailable, Scan::Ready);
        }
    }

    pub fn notify(&mut self, c: Change, now: Instant, window: Duration) {
        match c {
            Change::Delete(p, dir) => {
                let Some(r) = self.source(&p, dir, now) else {
                    return;
                };
                let group = r.item.group;
                if self.operation.is_none() && r.item.bulk {
                    self.operation = Some(Operation::new(group, now));
                }
                if self.seen.insert(p.clone()) {
                    self.pending.push((p, dir));
                    self.deadline.get_or_insert(now + window);
                }
            }
            Change::Invalidate(p) => {
                self.records.retain(|root, _| !root.starts_with(&p));
                self.pending.retain(|(path, _)| !path.starts_with(&p));
                self.seen.retain(|path| !path.starts_with(&p));
                self.dirty(&p, now);
            }
            Change::Dirty(p) => {
                if self.updates.len() < 64 || self.updates.contains_key(&p) {
                    self.updates.insert(p.clone(), now);
                }
                // An aggregated update invalidates the whole-tree estimate, not
                // the known identities needed for later individual deletes.
                for root in p.ancestors() {
                    if let Some(r) = self.records.get_mut(root)
                        && r.item.origin.folder
                    {
                        r.invalidate_scan();
                    }
                }
                self.barrier = Some(now);
            }
        }
    }

    fn dirty(&mut self, p: &Path, now: Instant) {
        for root in p.ancestors() {
            if let Some(r) = self.records.get_mut(root)
                && r.item.origin.folder
            {
                r.invalidate_scan();
                if let Scan::Ready(tree) = &mut r.scan
                    && tree.files.remove(p).is_none()
                {
                    tree.files.retain(|child, _| !child.starts_with(p));
                }
            }
        }
        self.barrier = Some(now);
    }

    // A complete folder claims only the remainder after confirmed children.
    fn take_folder(&mut self, path: &Path) -> Option<(Instant, Origin)> {
        let mut record = self.records.remove(path)?;
        let tree = record.scan.tree().filter(|tree| tree.complete)?;
        let already_shown = tree.files.is_empty() && record.consumed;
        let mut total = Total::default();
        for &size in tree.files.values() {
            total.add(Total::file(Some(size)));
        }

        self.records.retain(|root, parent| {
            if root.starts_with(path) {
                return false;
            }
            if path.starts_with(root) {
                match &mut parent.scan {
                    Scan::Ready(tree) => tree.files.retain(|p, _| !p.starts_with(path)),
                    Scan::Pending { consumed, .. } => {
                        consumed.insert(path.to_owned());
                    }
                    Scan::Unavailable => {}
                }
                parent.consumed = true;
            }
            true
        });
        if already_shown {
            return None;
        }
        record.item.origin.total = total;
        Some(record.into_hit())
    }

    fn take_file(&mut self, path: &Path) -> Option<(Instant, Origin)> {
        let mut hit = self.records.remove(path).map(Record::into_hit);
        // Prefer a directly selected file. Still subtract it from every ancestor.
        for root in path.ancestors().skip(1) {
            let Some(parent) = self.records.get_mut(root) else {
                continue;
            };
            match &mut parent.scan {
                Scan::Pending { consumed, .. } if hit.is_some() => {
                    consumed.insert(path.to_owned());
                }
                Scan::Ready(tree) => {
                    let Some(size) = tree.files.remove(path) else {
                        continue;
                    };
                    hit.get_or_insert_with(|| {
                        let mut origin = parent.item.origin.clone();
                        origin.total = Total::file(Some(size));
                        (parent.item.group, origin)
                    });
                }
                _ => continue,
            }
            parent.consumed = true;
        }
        hit
    }

    pub fn flush(&mut self, now: Instant, missing: impl Fn(&Path) -> bool) -> Batch {
        self.deadline = None;
        self.barrier = Some(now);
        self.seen.clear();
        let mut batch = Batch::default();
        // Consume files then deepest folders first. Hard links have distinct paths.
        let mut pending = std::mem::take(&mut self.pending);
        pending.sort_by_key(|(p, dir)| (*dir, std::cmp::Reverse(p.components().count())));
        for (path, dir) in pending.drain(..) {
            if !missing(&path) {
                continue;
            }
            let hit = if dir {
                self.take_folder(&path)
            } else {
                self.take_file(&path)
            };
            let Some((group, origin)) = hit else { continue };
            if let Some(op) = &mut self.operation
                && op.group == group
                && origin.total.count > 0
            {
                batch.operation = Some(group);
                op.record_hit(now);
            }
            batch.append(origin);
        }
        self.pending = pending;
        batch
    }
}
