use super::*;
use crate::{
    config::{self, Observer},
    core::{Batch, Point},
    correlate::{Change, Index, Job, Snapshot, Tree},
};
use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::*,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub enum Input {
    Progress(Instant, bool),
    Closed(Instant),
    Rows(Vec<Snapshot>),
    Notice(Change, Instant),
    Scanned(Job, Option<Tree>),
    Reset,
    Stop,
}

pub enum Output {
    Hits(Batch),
    Progress(Instant, Option<Point>),
    Summary(Instant),
}

fn missing(p: &std::path::Path) -> bool {
    std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

pub struct Worker {
    input: SyncSender<Input>,
    refresh: SyncSender<bool>,
    batches: Receiver<Output>,
    overflow: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

fn log(line: &str) {
    let path = config::directory().join("observer.log");
    if path.metadata().is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::rename(&path, path.with_extension("old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

impl Worker {
    pub fn start(hwnd: HWND, c: Observer, debug: bool, scope: Option<PathBuf>) -> Self {
        let target = hwnd.0 as usize;
        let (input, rx) = sync_channel(16384);
        let (refresh, requests) = sync_channel(1);
        let (publish, batches) = sync_channel(64);
        let overflow = Arc::new(AtomicBool::new(false));
        let flag = overflow.clone();
        let send = input.clone();
        let limit = c.icon_cache_mib * 1024 * 1024;
        let shadow = scope.is_some();
        let mut threads = vec![thread::spawn(move || {
            views::run(target, requests, send, limit, scope);
        })];
        let mut jobs = Vec::new();
        for _ in 0..c.worker_threads {
            let (tx, rx) = sync_channel::<Job>(16);
            jobs.push(tx);
            let config = c.clone();
            let send = input.clone();
            threads.push(thread::spawn(move || {
                while let Ok(job) = rx.recv() {
                    let tree = scan::scan(&job, &config);
                    if send.send(Input::Scanned(job, tree)).is_err() {
                        break;
                    }
                }
            }));
        }
        let ui = UiSink {
            target,
            publish,
            overflow: flag,
            shadow,
        };
        let coordinator = Coordinator {
            ui,
            jobs,
            turn: 0,
            index: Index::default(),
            window: Duration::from_millis(c.batch_window_ms),
            diagnostics: debug || shadow,
            tracked: None,
            last_progress: None,
        };
        threads.push(thread::spawn(move || coordinator.run(rx)));
        Self {
            input,
            refresh,
            batches,
            threads,
            overflow,
        }
    }

    pub fn send(&self, v: Input) {
        if self.input.try_send(v).is_err() {
            self.overflow.store(true, Ordering::Release);
        }
    }

    pub fn request_snapshot(&self) {
        let _ = self.refresh.try_send(true);
    }

    pub fn reset(&self) {
        self.send(Input::Reset);
        let _ = self.refresh.try_send(false);
        while self.next_output().is_some() {}
    }

    pub fn next_output(&self) -> Option<Output> {
        self.batches.try_recv().ok()
    }

    pub fn stop(self) {
        drop(self.refresh);
        let _ = self.input.send(Input::Stop);
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

// The controller outlives all workers. Only this sink posts to its HWND.
struct UiSink {
    target: usize,
    publish: SyncSender<Output>,
    overflow: Arc<AtomicBool>,
    shadow: bool,
}

impl UiSink {
    fn post(&self, message: u32) {
        // SAFETY: Controller::drop joins all workers before destroying this window.
        // Both wake-up messages have empty payloads.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.target as _)), message, WPARAM(0), LPARAM(0));
        }
    }

    fn emit(&self, message: Output) {
        if self.shadow {
            return;
        }
        match self.publish.try_send(message) {
            Ok(()) => self.post(READY),
            // Progress is cosmetic. Lost hits or a lost summary require a resync.
            Err(
                TrySendError::Full(Output::Progress(..))
                | TrySendError::Disconnected(Output::Progress(..)),
            ) => {}
            Err(_) => self.overflow.store(true, Ordering::Release),
        }
    }
}

// The coordinator is the sole owner of the correlation index. Scan workers
// return results by job ID and never touch the selection or the UI directly.
struct Coordinator {
    ui: UiSink,
    jobs: Vec<SyncSender<Job>>,
    turn: usize,
    index: Index,
    window: Duration,
    diagnostics: bool,
    tracked: Option<(Point, usize, (u64, u64))>,
    last_progress: Option<(Instant, bool)>,
}

impl Coordinator {
    fn run(mut self, rx: Receiver<Input>) {
        let mut cleanup = Instant::now();
        let mut check = cleanup;
        loop {
            let now = Instant::now();
            if self.ui.overflow.swap(false, Ordering::AcqRel) {
                self.index.reset(now);
                self.ui.post(DEGRADED);
            }
            if now >= check {
                self.index.reconcile(now, self.window, missing);
                check = now + Duration::from_millis(100);
            }
            self.publish_due(now);
            if now >= cleanup {
                self.index.expire(now);
                cleanup = now + Duration::from_secs(1);
            }
            let mut until = self.index.deadline.unwrap_or(cleanup).min(cleanup);
            if self.last_progress.is_some() || self.index.has_tail() {
                until = until.min(check);
            }
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(input) => {
                    if !self.handle(input) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn publish_due(&mut self, now: Instant) {
        // Always deliver the last confirmed batch before releasing its HUD.
        if self.index.deadline.is_some_and(|t| t <= now) {
            let batch = self.index.flush(now, missing);
            if self.diagnostics {
                log(&format!(
                    "batch files={} bytes={} unknown={} origins={}",
                    batch.total.count,
                    batch.total.bytes,
                    batch.total.unknown,
                    batch.origins.len()
                ));
            }
            if !batch.origins.is_empty() {
                self.ui.emit(Output::Hits(batch));
            }
        }
        if let Some(group) = self.index.finish_operation(now) {
            self.ui.emit(Output::Summary(group));
        }
    }

    fn remember_rows(&mut self, rows: Vec<Snapshot>) {
        if self.diagnostics
            && let Some(first) = rows.first().filter(|r| !r.tentative)
        {
            let p = first.origin.at;
            let key = (p, rows.len(), first.stamp);
            if self.tracked != Some(key) {
                self.tracked = Some(key);
                log(&format!(
                    "snapshot entries={} x={} y={} folder={}",
                    rows.len(),
                    p.x,
                    p.y,
                    first.origin.folder
                ));
            }
        }
        for row in rows {
            let Some(job) = self.index.remember(row) else {
                continue;
            };
            let queue = &self.jobs[self.turn];
            self.turn = (self.turn + 1) % self.jobs.len();
            if let Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) =
                queue.try_send(job)
            {
                self.index.finish(&job, None);
            }
        }
    }

    fn handle(&mut self, input: Input) -> bool {
        match input {
            Input::Progress(group, deleting) => {
                let now = Instant::now();
                if self.diagnostics && self.last_progress != Some((group, deleting)) {
                    log(if deleting {
                        "progress deleting"
                    } else {
                        "progress holding"
                    });
                }
                self.last_progress = Some((group, deleting));
                let point = self.index.progress(group, now, deleting);
                self.ui.emit(Output::Progress(group, point));
            }
            Input::Closed(group) => {
                if self.diagnostics {
                    log("progress closed");
                }
                self.last_progress = None;
                self.index.close_dialog(group, Instant::now());
            }
            Input::Rows(rows) => self.remember_rows(rows),
            Input::Scanned(job, tree) => {
                if self.diagnostics
                    && let Some(t) = &tree
                {
                    log(&format!(
                        "scan files={} complete={}",
                        t.files.len(),
                        t.complete
                    ));
                }
                self.index.finish(&job, tree);
            }
            Input::Notice(change, time) => {
                if self.diagnostics {
                    log(match &change {
                        Change::Delete(_, true) => "remove-folder",
                        Change::Delete(_, false) => "delete",
                        Change::Dirty(_) => "directory-changed",
                        Change::Invalidate(_) => "invalidate",
                    });
                }
                self.index.notify(change, time, self.window);
            }
            Input::Reset => {
                self.last_progress = None;
                self.index.reset(Instant::now());
            }
            Input::Stop => return false,
        }
        true
    }
}

#[test]
fn overflow_requests_resync() {
    let (input, _rx) = sync_channel(1);
    let (refresh, _) = sync_channel(1);
    let (_, batches) = sync_channel(1);
    let worker = Worker {
        input,
        refresh,
        batches,
        threads: Vec::new(),
        overflow: Arc::new(AtomicBool::new(false)),
    };
    worker.send(Input::Reset);
    worker.send(Input::Reset);
    assert!(worker.overflow.load(Ordering::Acquire));
}
