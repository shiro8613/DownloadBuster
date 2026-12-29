use super::operation::TAIL;
use super::*;

fn bulk(i: &mut Index, t: Instant, n: usize) -> Arc<()> {
    let lease = Arc::new(());
    for k in 0..n {
        let mut s = item(&format!("parent/file{k}"), false, t);
        s.bulk = true;
        s._watch = lease.clone();
        i.remember(s);
    }
    lease
}

#[test]
fn long_dialog_keeps_only_the_original_selection_and_finishes_once() {
    let mut i = Index::default();
    let mut combo = crate::core::Combo::default();
    let t = Instant::now();
    let lease = bulk(&mut i, t, 3);
    i.remember(item("other", false, t + Duration::from_millis(1)));
    let mut hits = Vec::new();
    for sec in 1..=90 {
        let at = t + Duration::from_secs(sec);
        i.progress(t, at, true);
        i.expire(at);
        if sec == 7 {
            assert_eq!(Arc::strong_count(&lease), 4);
            assert!(!i.records.contains_key(Path::new("other")));
        }
        if sec == 10 || sec == 48 {
            del(
                &mut i,
                if sec == 10 {
                    "parent/file0"
                } else {
                    "parent/file1"
                },
                at,
            );
            let b = i.flush(at + Duration::from_millis(150), |_| true);
            hits.push(combo.push(at, Duration::from_millis(2200), b.total, b.operation));
        }
        assert!(i.finish_operation(at).is_none());
    }
    let end = t + Duration::from_secs(91);
    i.close_dialog(t, end);
    assert!(i.finish_operation(end).is_none());
    assert_eq!(i.finish_operation(end + TAIL), Some(t));
    assert!(i.finish_operation(end + TAIL).is_none());
    assert_eq!(Arc::strong_count(&lease), 1);
    assert_eq!(hits[0].count, 1);
    assert_eq!(
        hits[1],
        Total {
            count: 2,
            bytes: 8,
            unknown: 0
        }
    );
    let next = combo.push(end, Duration::from_millis(2200), Total::file(Some(9)), None);
    assert_eq!(next.count, 1);
}

#[test]
fn cancellation_and_percentage_alone_do_not_count() {
    let mut i = Index::default();
    let t = Instant::now();
    bulk(&mut i, t, 10);
    assert!(i.progress(t, t, false).is_none());
    i.notify(Change::Dirty("parent".into()), t, TTL);
    i.reconcile(t, TTL, |_| panic!("no named delete in progress"));
    assert!(i.deadline.is_none());
    i.close_dialog(t, t);
    assert!(i.finish_operation(t + TAIL).is_none());
    assert!(i.records.is_empty());
}

#[test]
fn merged_changes_require_all_signals_and_a_second_missing_check() {
    let t = Instant::now();
    let mut i = Index::default();
    bulk(&mut i, t, 4);
    assert!(i.progress(t, t, true).is_some());
    i.notify(Change::Dirty("unrelated".into()), t, TTL);
    i.reconcile(t, TTL, |_| panic!("other directory"));
    i.notify(Change::Dirty("parent".into()), t, TTL);
    i.reconcile(t, TTL, |p| !p.ends_with("file0"));
    i.notify(Change::Invalidate("parent/file1".into()), t, TTL);
    del(&mut i, "parent/file3", t);
    let batch = i.flush(t + TTL, |p| !p.ends_with("file2"));
    assert_eq!(batch.total, Total::file(Some(4)));
    assert_eq!(batch.operation, Some(t));
}

#[test]
fn closing_dialog_drains_a_large_merged_update_in_waves() {
    let t = Instant::now();
    let mut i = Index::default();
    bulk(&mut i, t, 5000);
    let window = Duration::from_millis(150);
    i.progress(t, t, true);
    i.notify(Change::Dirty("parent".into()), t, window);
    i.close_dialog(t, t);
    let mut waves = 0;
    let mut sum = Total::default();
    let mut summaries = 0;
    for tick in 0..40 {
        let now = t + Duration::from_millis(100 * tick);
        i.reconcile(now, window, |_| true);
        if i.deadline.is_some_and(|d| d <= now) {
            let b = i.flush(now, |_| true);
            assert_eq!(b.operation, Some(t));
            sum.add(b.total);
            waves += 1;
        }
        if i.finish_operation(now).is_some() {
            summaries += 1;
        }
        i.expire(now);
    }
    assert_eq!((sum.count, sum.bytes, summaries), (5000, 20000, 1));
    assert!(waves > 1);
}

#[test]
fn folder_children_survive_updatedir_without_claiming_unseen_files() {
    let mut i = Index::default();
    let t = Instant::now();
    folder(&mut i, t, true);
    i.progress(t, t, true);
    let at = t + Duration::from_secs(8);
    i.notify(Change::Dirty("x".into()), at, TTL);
    del(&mut i, "x/a", at);
    del(&mut i, "x", at);
    assert_eq!(i.flush(at, |_| true).total, Total::file(Some(4)));
}

#[test]
fn progress_does_not_resurrect_expired_records_or_survive_reset() {
    let mut i = Index::default();
    let t = Instant::now();
    bulk(&mut i, t, 4);
    assert!(i.progress(t, t + TTL, true).is_none());
    i.reset(t + TTL);
    assert!(i.progress(t, t + TTL, true).is_none());
    assert!(i.operation.is_none());
}

#[test]
fn stale_and_tentative_positions() {
    let t = Instant::now();
    let mut i = Index::default();
    let mut s = item("x", false, t);
    s.origin.at.x = -123;
    i.remember(s.clone());
    s.time += Duration::from_millis(50);
    s.tentative = true;
    s.origin.at.x = 20;
    i.remember(s.clone());
    assert_eq!(i.records[Path::new("x")].item.origin.at.x, -123);
    s.viewport[0] = 20;
    i.remember(s.clone());
    assert_eq!(i.records[Path::new("x")].item.origin.at.x, 20);
    i.notify(Change::Delete("x".into(), false), s.time + TTL, TTL);
    assert!(i.deadline.is_none());
}

#[test]
fn dirty_scan_and_cancelled_job() {
    let mut i = Index::default();
    let t = Instant::now();
    let old = i.remember(item("x", true, t)).unwrap();
    i.notify(Change::Dirty("x".into()), t, TTL);
    let j = i
        .remember(item("x", true, t + Duration::from_millis(1)))
        .unwrap();
    assert_ne!(old.id, j.id);
    i.finish(
        &old,
        Some(Tree {
            complete: true,
            ..Default::default()
        }),
    );
    del(&mut i, "x", t + Duration::from_millis(5));
    assert!(
        i.flush(t + Duration::from_millis(200), |_| true)
            .origins
            .is_empty()
    );
}

#[test]
fn independent_entries_and_bounded_origins() {
    let mut i = Index::default();
    let t = Instant::now();
    for n in 0..1000 {
        let name = format!("file{n}");
        let mut s = item(&name, false, t);
        s.origin.at.x = n;
        i.remember(s);
        del(&mut i, &name, t + Duration::from_micros(n as u64));
    }
    assert_eq!(i.deadline, Some(t + Duration::from_millis(150)));
    let batch = i.flush(t + TTL, |_| true);
    assert_eq!(batch.total.count, 1000);
    assert_eq!(batch.total.bytes, 4000);
    assert_eq!(batch.origins.len(), 32);
}

fn item(name: &str, dir: bool, t: Instant) -> Snapshot {
    Snapshot {
        group: t,
        _watch: Arc::new(()),
        bulk: dir,
        path: name.into(),
        tentative: false,
        viewport: [0; 4],
        view: 1,
        time: t,
        stamp: (0, 0),
        origin: Origin {
            folder: dir,
            total: if dir {
                Total::default()
            } else {
                Total::file(Some(4))
            },
            ..Default::default()
        },
    }
}

fn del(i: &mut Index, name: &str, t: Instant) {
    i.notify(
        Change::Delete(name.into(), name == "x"),
        t,
        Duration::from_millis(150),
    );
}

fn folder(i: &mut Index, t: Instant, complete: bool) {
    let j = i.remember(item("x", true, t)).unwrap();
    i.finish(
        &j,
        Some(Tree {
            complete,
            files: HashMap::from([("x/a".into(), 4), ("x/b".into(), 9)]),
        }),
    );
}

#[test]
fn both_orders() {
    for first in ["x", "x/a"] {
        let mut i = Index::default();
        let t = Instant::now();
        folder(&mut i, t, true);
        i.remember(item("x/a", false, t));
        del(&mut i, first, t);
        del(&mut i, first, t);
        let mut total = i.flush(t, |_| true).total;
        del(&mut i, "x", t);
        del(&mut i, "x/a", t);
        total.add(i.flush(t, |_| true).total);
        assert_eq!(
            total,
            Total {
                count: 2,
                bytes: 13,
                unknown: 0
            }
        );
    }
}

#[test]
fn partial_and_stale() {
    let mut i = Index::default();
    let t = Instant::now();
    folder(&mut i, t, false);
    del(&mut i, "x/a", t);
    del(&mut i, "x", t);
    assert_eq!(i.flush(t, |_| true).total.count, 1);
    let t = t + TTL;
    let j = i.remember(item("x", true, t)).unwrap();
    i.reset(t);
    i.finish(&j, Some(Tree::default()));
    assert!(j.stop.load(Ordering::Relaxed));
    assert!(i.records.is_empty());
}

#[test]
fn rename_reuse_views() {
    let mut i = Index::default();
    let t = Instant::now();
    for view in [1, 2] {
        let mut s = item("a", false, t);
        s.view = view;
        i.remember(s);
    }
    del(&mut i, "a", t);
    i.notify(Change::Invalidate("a".into()), t, TTL);
    assert_eq!(i.flush(t, |_| true).total.count, 0);
    i.remember(item("a", false, t));
    del(&mut i, "a", t);
    assert!(i.deadline.is_none());
    for n in 1..=2 {
        let t = t + TTL * n;
        i.remember(item("a", false, t));
        del(&mut i, "a", t);
        assert_eq!(i.flush(t, |_| true).total.count, 1);
    }
}

#[test]
fn empty_and_missing_evidence() {
    let mut i = Index::default();
    let t = Instant::now();
    let job = i.remember(item("x", true, t)).unwrap();
    i.finish(
        &job,
        Some(Tree {
            complete: true,
            ..Default::default()
        }),
    );
    del(&mut i, "x", t);
    assert!(i.flush(t, |_| false).origins.is_empty());
    del(&mut i, "x", t);
    let b = i.flush(t, |_| true);
    assert_eq!(b.origins.len(), 1);
    assert_eq!(b.total.count, 0);
}
