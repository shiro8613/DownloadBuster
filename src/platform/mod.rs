use crate::{
    config::{self, Config},
    core::Point,
};
use observer::{Input, Worker};
use player::{Demo, Player};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        System::{
            Com::*, LibraryLoader::GetModuleHandleW, RemoteDesktop::*, Threading::CreateMutexW,
        },
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, Result, w},
};

mod gdi;
mod notify;
mod observer;
mod overlay;
mod player;
mod progress;
mod scan;
mod tray;
mod views;

const SHELL: u32 = WM_APP + 1;
const READY: u32 = WM_APP + 2;
const DEGRADED: u32 = WM_APP + 3;
const TRAY: u32 = WM_APP + 4;
const RECOVER: u32 = WM_APP + 5;
const SHOW_MENU: u32 = WM_APP + 6;

const FRAME: usize = 1;
const REFRESH: usize = 2;
const POLL: usize = 3;
const BULK_TIMER: usize = 4;
const NAME: PCWSTR = w!("Download Buster");

thread_local! {
    static OBSERVER: RefCell<Option<Worker>> = const { RefCell::new(None) };
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    static TASKBAR: Cell<u32> = const { Cell::new(0) };
}

// CoUninitialize must run on the same thread as CoInitializeEx.
struct Apartment(std::marker::PhantomData<std::rc::Rc<()>>);

impl Apartment {
    fn new(mode: COINIT) -> Result<Self> {
        // SAFETY: The reserved pointer is null. Each successful call is balanced
        // even if this thread was already initialized.
        unsafe {
            CoInitializeEx(None, mode).ok()?;
        }
        Ok(Self(std::marker::PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: Apartment is local to the initializing thread.
        unsafe { CoUninitialize() }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn alert(s: &str) {
    let msg = wide(s);
    // SAFETY: Null-terminated strings live until the modal function returns.
    unsafe {
        MessageBoxW(None, PCWSTR(msg.as_ptr()), NAME, MB_OK | MB_ICONWARNING);
    }
}

fn observe(f: impl FnOnce(&Worker)) {
    OBSERVER.with_borrow(|v| {
        if let Some(w) = v {
            f(w);
        }
    });
}

unsafe extern "system" fn proc(hwnd: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    std::panic::catch_unwind(|| {
        // SAFETY: Messages are delivered on the owning thread. Reentrant callbacks
        // only enqueue owned data and never borrow the renderer or the menu.
        unsafe {
            match m {
                SHELL => {
                    if !PAUSED.get()
                        && let Some(change) = notify::decode(w, l)
                    {
                        observe(|o| o.send(Input::Notice(change, Instant::now())));
                    }
                }
                TRAY if matches!(l.0 as u32, WM_RBUTTONUP | WM_LBUTTONUP | WM_CONTEXTMENU) => {
                    let _ = PostMessageW(Some(hwnd), SHOW_MENU, WPARAM(0), LPARAM(0));
                }
                WM_DISPLAYCHANGE | WM_DPICHANGED | WM_POWERBROADCAST | WM_WTSSESSION_CHANGE => {
                    let _ = PostMessageW(Some(hwnd), RECOVER, WPARAM(0), LPARAM(0));
                }
                WM_CLOSE | WM_ENDSESSION => PostQuitMessage(0),
                _ if m != 0 && m == TASKBAR.get() => {
                    let _ = PostMessageW(Some(hwnd), RECOVER, WPARAM(1), LPARAM(0));
                }
                _ => return DefWindowProcW(hwnd, m, w, l),
            }
            LRESULT(0)
        }
    })
    .unwrap_or_else(|_| {
        // SAFETY: Request orderly teardown on the window's message thread.
        unsafe { PostQuitMessage(1) }
        LRESULT(0)
    })
}

struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: Single handle from CreateMutexW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Controller(HWND);

impl Controller {
    fn new() -> Result<Self> {
        // SAFETY: The class and callback live until exit. No state pointer is used.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: w!("DownloadBuster.Observer"),
                hInstance: instance,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            TASKBAR.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.lpszClassName,
                NAME,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
            Ok(Self(hwnd))
        }
    }

    fn timer(&self, id: usize, ms: u32) -> Result<()> {
        // SAFETY: WM_TIMER is delivered to the controller, no function pointer.
        if unsafe { SetTimer(Some(self.0), id, ms, None) } == 0 {
            return Err(windows::core::Error::from_thread());
        }
        Ok(())
    }

    fn cancel(&self, id: usize) {
        // SAFETY: Missing timers are harmless.
        unsafe {
            let _ = KillTimer(Some(self.0), id);
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        if let Some(w) = OBSERVER.take() {
            w.stop();
        }
        // SAFETY: All senders and hooks are gone before destroying the controller.
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.0);
            let _ = DestroyWindow(self.0);
        }
    }
}

fn center() -> Point {
    let mut cursor = POINT::default();
    // SAFETY: Stack POINT is writable.
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }
    let (r, _) = overlay::screen(Point {
        x: cursor.x,
        y: cursor.y,
    });
    Point {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2 + 48,
    }
}

fn status(c: &Config, shadow: bool) -> &'static str {
    if !c.effects.enabled {
        "Download Buster · 一時停止中"
    } else if shadow {
        "Download Buster · Shadow（記録のみ）"
    } else {
        "Download Buster · 監視中"
    }
}

fn refresh() {
    if !PAUSED.get() {
        observe(Worker::request_snapshot);
    }
}

fn reset() {
    observe(Worker::reset);
}

fn show_menu(
    tray: &mut tray::Tray,
    window: &Controller,
    player: &mut Player,
    c: &mut Config,
    shadow: bool,
) -> Result<bool> {
    let action = tray.menu(c, shadow)?;
    match action {
        tray::EXIT => return Ok(false),
        tray::SINGLE..=tray::THOUSAND => {
            let n = [1, 10, 100, 1000][(action - tray::SINGLE) as usize];
            player.start_demo(window, c, Demo::Single(n))?;
        }
        tray::BULK => player.start_demo(window, c, Demo::Bulk)?,
        tray::FOLDER => {
            let _ = std::process::Command::new("explorer.exe")
                .arg(config::directory())
                .spawn();
        }
        tray::PAUSE | tray::REDUCE | tray::AUTO => {
            match action {
                tray::PAUSE => {
                    c.effects.enabled = !c.effects.enabled;
                    PAUSED.set(!c.effects.enabled);
                    player.clear(window);
                    reset();
                    window.timer(REFRESH, 100)?;
                }
                tray::REDUCE => {
                    c.effects.reduced_motion = !c.effects.reduced_motion;
                    player.clear(window);
                }
                _ => {
                    if tray::autorun(!c.app.autostart).is_ok() {
                        c.app.autostart = !c.app.autostart;
                    } else {
                        alert("自動起動を変更できませんでした。");
                    }
                }
            }
            if c.save().is_err() {
                alert("設定を保存できませんでした。");
            }
            tray.status(status(c, shadow), false);
        }
        _ => {}
    }

    Ok(true)
}

fn deliver_batches(window: &Controller, player: &mut Player, c: &Config) -> Result<()> {
    // Release the thread-local borrow before drawing can dispatch another message.
    while let Some(output) = OBSERVER.with_borrow(|o| o.as_ref()?.next_output()) {
        if c.effects.enabled {
            player.live(window, c, output)?;
        }
    }
    Ok(())
}

fn execute(mut c: Config, scope: Option<PathBuf>, demo: Option<Demo>) -> Result<()> {
    let window = Controller::new()?;
    let hwnd = window.0;
    let mut player = Player::new()?;
    let shadow = scope.is_some();
    let mut tray = tray::Tray::new(hwnd)?;
    let mut hooks = None;
    if let Some(mode) = demo {
        player.start_demo(&window, &c, mode)?;
    } else {
        if !tray.status(status(&c, shadow), true) {
            return Err(windows::core::Error::new(
                E_FAIL,
                "通知領域に登録できません。",
            ));
        }
        PAUSED.set(!c.effects.enabled);
        OBSERVER.set(Some(Worker::start(
            hwnd,
            c.observer.clone(),
            c.app.debug_logging,
            scope,
        )));
        hooks = Some(notify::Hooks::install(hwnd));
        window.timer(POLL, 1200)?;
        refresh();
    }
    let mut msg = MSG::default();
    loop {
        // SAFETY: No message filter, both WM_QUIT and API errors are handled.
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if result < 0 {
            return Err(windows::core::Error::from_thread());
        }
        if result == 0 {
            break;
        }
        if msg.hwnd == hwnd {
            match msg.message {
                WM_TIMER if msg.wParam.0 == BULK_TIMER => {
                    player.advance_demo(&window, &c)?;
                    continue;
                }
                WM_TIMER if msg.wParam.0 == FRAME => {
                    if !player.frame(&window, &c)? && demo.is_some() {
                        break;
                    }
                    continue;
                }
                WM_TIMER if matches!(msg.wParam.0, REFRESH | POLL) => {
                    if msg.wParam.0 == REFRESH {
                        window.cancel(REFRESH);
                    }
                    refresh();
                    continue;
                }
                READY => {
                    deliver_batches(&window, &mut player, &c)?;
                    continue;
                }
                RECOVER | DEGRADED => {
                    player.clear(&window);
                    reset();
                    if demo.is_some() {
                        break;
                    }
                    let label = if msg.message == DEGRADED {
                        "Download Buster · 通知が集中したため再同期中"
                    } else {
                        status(&c, shadow)
                    };
                    tray.status(label, msg.wParam.0 == 1);
                    window.timer(REFRESH, 150)?;
                    continue;
                }
                SHOW_MENU if demo.is_none() => {
                    if !show_menu(&mut tray, &window, &mut player, &mut c, shadow)? {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
        }
        // SAFETY: Dispatch the unmodified message returned by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    drop(hooks);
    Ok(())
}

pub fn run() -> Result<()> {
    let _apartment = Apartment::new(COINIT_APARTMENTTHREADED)?;
    // SAFETY: Set awareness before creating windows. The mutex is per-session
    // and only its existence is used, never ownership or blocking waits.
    let (_instance, exists) = unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let mutex = CreateMutexW(None, false, w!("Local\\DownloadBuster.Instance.1"))?;
        (Instance(mutex), GetLastError() == ERROR_ALREADY_EXISTS)
    };
    if exists {
        return Ok(());
    }
    let mut args = std::env::args_os().skip(1);
    let (scope, demo) = match (args.next(), args.next(), args.next()) {
        (None, None, None) => (None, None),
        (Some(k), Some(v), None) if k == "--shadow" && PathBuf::from(&v).is_dir() => {
            (Some(std::path::absolute(v)?), None)
        }
        (Some(k), Some(v), None) if k == "--demo" && v == "bulk" => (None, Some(Demo::Bulk)),
        (Some(k), Some(v), None)
            if k == "--demo" && matches!(v.to_str(), Some("1" | "10" | "100" | "1000")) =>
        {
            (None, v.to_string_lossy().parse().ok().map(Demo::Single))
        }
        _ => {
            alert(
                "使い方  DownloadBuster.exe [--demo 1|10|100|1000|bulk] または [--shadow 試験フォルダー]",
            );
            return Ok(());
        }
    };
    let c = if demo.is_some() {
        Config::default()
    } else {
        match Config::load() {
            Ok(c) => c,
            Err(e) => {
                alert(&format!(
                    "設定を読み込めません。config.toml を確認してください。\n{e}"
                ));
                return Ok(());
            }
        }
    };
    execute(c, scope, demo)
}
