use super::observer::Input;
use super::*;
use crate::{
    core::{Origin, Point, Total},
    correlate::Snapshot,
};
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{Arc, mpsc::*},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Graphics::Gdi::*,
        Storage::FileSystem::GetDriveTypeW,
        System::Variant::VARIANT,
        UI::{Accessibility::*, Shell::*},
    },
    core::Interface,
};

struct TaskMem(*mut std::ffi::c_void);

impl Drop for TaskMem {
    fn drop(&mut self) {
        // SAFETY: GetDisplayName and SHGetIDListFromObject transfer ownership
        // of the CoTaskMem allocation to the caller.
        unsafe {
            CoTaskMemFree(Some(self.0));
        }
    }
}

fn name(item: &IShellItem, kind: SIGDN) -> Option<OsString> {
    // SAFETY: The terminated name is copied before its storage is freed.
    unsafe {
        let ptr = item.GetDisplayName(kind).ok()?;
        let _mem = TaskMem(ptr.0.cast());
        Some(OsString::from_wide(ptr.as_wide()))
    }
}

fn local(path: &Path) -> bool {
    let mut iter = path.as_os_str().encode_wide();
    let (Some(letter), Some(58), Some(92)) = (iter.next(), iter.next(), iter.next()) else {
        return false;
    };
    let root = [letter, 58, 92, 0];
    // SAFETY: Four code units form the terminated root of a drive-letter path.
    matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3 | 6)
}

type Image = Arc<Vec<u32>>;

#[derive(Default)]
struct Icons {
    items: VecDeque<(PathBuf, u64, Image)>,
    bytes: usize,
}

impl Icons {
    fn image(&mut self, item: &IShellItem, path: &Path, stamp: u64, limit: usize) -> Option<Image> {
        if let Some(i) = self
            .items
            .iter()
            .position(|(p, s, _)| p == path && *s == stamp)
        {
            let v = self.items.remove(i)?;
            let img = Arc::clone(&v.2);
            self.items.push_front(v);
            return Some(img);
        }
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let image = Arc::new(gdi::icon_pixels(&factory)?);
        self.bytes += image.len() * 4;
        self.items
            .push_front((path.to_owned(), stamp, Arc::clone(&image)));
        while self.bytes > limit || self.items.len() > 512 {
            let Some((_, _, evicted)) = self.items.pop_back() else {
                break;
            };
            self.bytes -= evicted.len() * 4;
        }
        Some(image)
    }
}

struct Layout {
    view: usize,
    area: RECT,
    details: bool,
    px: i32,
    items: Vec<(OsString, Snapshot)>,
}

fn visible(rect: RECT, p: Point) -> bool {
    p.x >= rect.left && p.x < rect.right && p.y >= rect.top && p.y < rect.bottom
}

fn refine(auto: &IUIAutomation, layout: &mut Layout) -> Result<()> {
    // SAFETY: All UIA interfaces are local to this MTA. Only owned rectangles,
    // names and opaque window IDs cross thread boundaries.
    unsafe {
        let root = auto.ElementFromHandle(HWND(layout.view as _))?;
        let cond = auto.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_ListControlTypeId.0),
        )?;
        let list = root.FindFirst(TreeScope_Subtree, &cond)?;
        let sel: IUIAutomationSelectionPattern =
            list.GetCurrentPatternAs(UIA_SelectionPatternId)?;
        let selected = sel.GetCurrentSelection()?;
        let mut positions = HashMap::new();
        for i in 0..selected.Length()?.min(64) {
            let e = selected.GetElement(i)?;
            if e.CurrentIsOffscreen()?.as_bool() {
                continue;
            }
            let r = e.CurrentBoundingRectangle()?;
            let n = OsString::from_wide(&e.CurrentName()?);
            let pt = if layout.details {
                Point {
                    x: r.left + layout.px / 2 + 4,
                    y: (r.top + r.bottom) / 2,
                }
            } else {
                Point {
                    x: (r.left + r.right) / 2,
                    y: r.top + (layout.px / 2 + 3).min((r.bottom - r.top) / 2),
                }
            };
            if visible(layout.area, pt) {
                positions
                    .entry(n)
                    .and_modify(|p| *p = None)
                    .or_insert(Some(pt));
            }
        }
        let mut names = HashMap::new();
        for (n, _) in &layout.items {
            *names.entry(n.clone()).or_insert(0usize) += 1;
        }
        for (n, s) in &mut layout.items {
            s.tentative = false;
            if names.get(n) == Some(&1)
                && let Some(Some(p)) = positions.get(n)
            {
                s.origin.at = *p;
            }
        }
        Ok(())
    }
}

fn automation(rx: Receiver<Layout>, send: SyncSender<Input>) {
    let Ok(_com) = Apartment::new(COINIT_MULTITHREADED) else {
        return;
    };
    while let Ok(mut layout) = rx.recv() {
        // SAFETY: The automation object is created and released in this apartment.
        let auto: Result<IUIAutomation> =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) };
        if let Ok(auto) = auto
            && refine(&auto, &mut layout).is_ok()
        {
            let _ = send.try_send(Input::Rows(
                layout.items.into_iter().map(|(_, s)| s).collect(),
            ));
        }
    }
}

fn active() -> Option<(HWND, bool)> {
    // SAFETY: Querying the foreground window does not transfer ownership.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut buf);
        match String::from_utf16_lossy(&buf[..n as usize]).as_str() {
            "CabinetWClass" | "ExploreWClass" => Some((hwnd, false)),
            "Progman" | "WorkerW" => Some((hwnd, true)),
            _ => None,
        }
    }
}

fn folder() -> Result<Option<(IFolderView2, HWND, RECT)>> {
    let Some((front, desktop)) = active() else {
        return Ok(None);
    };
    // SAFETY: All Explorer automation calls use the local STA. Verify the
    // actual visible shell view's root to exclude background windows and tabs.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let count = if desktop { 1 } else { windows.Count()?.min(64) };
        for i in 0..count {
            let mut handle = 0;
            let dispatch = if desktop {
                windows.FindWindowSW(
                    &VARIANT::default(),
                    &VARIANT::default(),
                    SWC_DESKTOP,
                    &mut handle,
                    SWFO_NEEDDISPATCH,
                )
            } else {
                windows.Item(&VARIANT::from(i))
            };
            let Ok(service) = dispatch.and_then(|d| d.cast::<IServiceProvider>()) else {
                continue;
            };
            let Ok(browser) = service.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) else {
                continue;
            };
            let Ok(view) = browser.QueryActiveShellView() else {
                continue;
            };
            let Ok(hwnd) = view.GetWindow() else { continue };
            if !IsWindowVisible(hwnd).as_bool() || (!desktop && GetAncestor(hwnd, GA_ROOT) != front)
            {
                continue;
            }
            let mut area = RECT::default();
            GetWindowRect(hwnd, &mut area)?;
            return Ok(Some((view.cast()?, hwnd, area)));
        }
        Ok(None)
    }
}

fn position(
    folder: &IFolderView2,
    item: &IShellItem,
    hwnd: HWND,
    px: i32,
    details: bool,
) -> Option<Point> {
    // SAFETY: The pointer borrows the live absolute PIDL's last component.
    unsafe {
        let pidl = SHGetIDListFromObject(item).ok()?;
        let _owner = TaskMem(pidl.cast());
        let mut pos = folder.GetItemPosition(ILFindLastID(pidl)).ok()?;
        if !ClientToScreen(hwnd, &mut pos).as_bool() {
            return None;
        }
        Some(Point {
            x: pos.x + if details { px / 2 + 4 } else { px / 2 },
            y: pos.y + px / 2,
        })
    }
}

#[derive(Default)]
struct Cache {
    watches: HashMap<PathBuf, (notify::Watch, Arc<()>)>,
    icons: Icons,
}

impl Cache {
    fn capture(
        &mut self,
        target: usize,
        limit: usize,
        scope: Option<&Path>,
        send: &SyncSender<Input>,
        uia: &SyncSender<Layout>,
        progress: &SyncSender<Option<progress::Selection>>,
    ) -> Result<()> {
        let Some((folder, hwnd, area)) = folder()? else {
            return Ok(());
        };
        let mut mode = FVM_AUTO;
        let mut px = 32;
        // SAFETY: Selection and its items are local to the current shell apartment.
        unsafe {
            let _ = folder.GetViewModeAndIconSize(&mut mode, &mut px);
            px = px.clamp(16, 256);
            let details = matches!(
                mode,
                FVM_DETAILS | FVM_LIST | FVM_SMALLICON | FVM_CONTENT | FVM_TILE
            );
            let sel = folder.GetSelection(false)?;
            let count = sel.GetCount()?.min(8192);
            let group = Instant::now();
            let mut watching = false;
            let mut layout = Layout {
                view: hwnd.0 as usize,
                area,
                details,
                px,
                items: Vec::new(),
            };
            let center = Point {
                x: (area.left + area.right) / 2,
                y: (area.top + area.bottom) / 2,
            };
            let mut rows = Vec::new();
            for i in 0..count {
                let time = Instant::now();
                let Ok(item) = sel.GetItemAt(i) else { continue };
                let Some(path) = name(&item, SIGDN_FILESYSPATH).map(PathBuf::from) else {
                    continue;
                };
                if !local(&path) || scope.is_some_and(|s| !path.starts_with(s)) {
                    continue;
                }
                let Some(parent) = path.parent() else {
                    continue;
                };
                let watch = if let Some((_, token)) = self.watches.get(parent) {
                    token.clone()
                } else if self.watches.len() < 32
                    && let Some(w) = notify::Watch::new(HWND(target as _), parent)
                {
                    let token = Arc::new(());
                    self.watches.insert(parent.to_owned(), (w, token.clone()));
                    token
                } else {
                    continue;
                };
                let Ok(m) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if !super::scan::safe(&m) {
                    continue;
                }
                let dir = m.is_dir();
                let bulk = dir || count > 1;
                if bulk && !watching {
                    let mut pid = 0;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    watching = progress
                        .try_send(Some(progress::Selection { group, pid }))
                        .is_ok();
                }
                let stamp = (m.creation_time(), m.last_write_time());
                let at = if i < 64 {
                    position(&folder, &item, hwnd, px, details)
                        .filter(|p| visible(area, *p))
                        .unwrap_or(center)
                } else {
                    center
                };
                let icon = if i < 32 {
                    self.icons.image(&item, &path, stamp.1, limit)
                } else {
                    None
                };
                let origin = Origin {
                    at,
                    folder: dir,
                    total: if dir {
                        Total::default()
                    } else {
                        Total::file(Some(m.len()))
                    },
                    icon,
                };
                let s = Snapshot {
                    group,
                    bulk,
                    _watch: watch,
                    path,
                    view: layout.view,
                    tentative: i < 64,
                    viewport: [area.left, area.top, area.right, area.bottom],
                    time,
                    origin,
                    stamp,
                };
                if i < 64
                    && let Some(n) = name(&item, SIGDN_NORMALDISPLAY)
                {
                    layout.items.push((n, s.clone()));
                }
                rows.push(s);
                if rows.len() == 64 || i == 0 {
                    let _ = send.try_send(Input::Rows(std::mem::take(&mut rows)));
                }
                if i == 63 && !layout.items.is_empty() {
                    let _ = uia.try_send(Layout {
                        items: std::mem::take(&mut layout.items),
                        ..layout
                    });
                }
            }
            if !rows.is_empty() {
                let _ = send.try_send(Input::Rows(rows));
            }
            if !layout.items.is_empty() {
                let _ = uia.try_send(layout);
            }
            Ok(())
        }
    }
}

pub fn run(
    target: usize,
    rx: Receiver<bool>,
    send: SyncSender<Input>,
    limit: usize,
    scope: Option<PathBuf>,
) {
    let Ok(_com) = Apartment::new(COINIT_APARTMENTTHREADED) else {
        return;
    };
    let (tx, requests) = sync_channel(1);
    let out = send.clone();
    let mta = std::thread::spawn(move || automation(requests, out));
    let (progress, rx_progress) = sync_channel(4);
    let events = send.clone();
    let monitor = std::thread::spawn(move || progress::run(rx_progress, events));
    let mut cache = Cache::default();
    loop {
        // SAFETY: Dispatch only the worker's own pending STA messages.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(true) => {
                let _ = cache.capture(target, limit, scope.as_deref(), &send, &tx, &progress);
            }
            Ok(false) => {
                cache = Cache::default();
                let _ = progress.try_send(None);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        cache
            .watches
            .retain(|_, (_, token)| Arc::strong_count(token) > 1);
    }
    drop(tx);
    drop(progress);
    let _ = monitor.join();
    let _ = mta.join();
}
