//! Observe progress dialogs only from the selected Explorer process.
//! No input hooks, dialog actions, or file names are sent to the renderer.

use super::{observer::Input, *};
use std::{
    sync::mpsc::{Receiver, RecvTimeoutError, SyncSender},
    time::{Duration, Instant},
};
use windows::Win32::{System::Variant::VARIANT, UI::Accessibility::*};

pub struct Selection {
    pub group: Instant,
    pub pid: u32,
}

fn pid(hwnd: HWND) -> u32 {
    let mut id = 0;
    // SAFETY: Borrowed window; the output is a local DWORD.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut id));
    }
    id
}

fn matches_window(hwnd: HWND, owner: u32) -> bool {
    if owner == 0 || pid(hwnd) != owner {
        return false;
    }
    let mut name = [0u16; 64];
    // SAFETY: Bounded output on this thread; the window may have disappeared.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let n = GetClassNameW(hwnd, &mut name);
        let class = &name[..n.max(0) as usize];
        if class
            .iter()
            .copied()
            .eq("OperationStatusWindow".encode_utf16())
        {
            return true;
        }
        if !class.iter().copied().eq("#32770".encode_utf16()) {
            return false;
        }
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        let s = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        s.contains('%') || deletion_text(&s) || s.contains("削除") || s.starts_with("Delete ")
    }
}

fn deletion_text(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    [
        "削除中",
        "削除しています",
        "ごみ箱に移動中",
        "ごみ箱に移動しています",
        "ごみ箱へ移動中",
        "ごみ箱へ移動しています",
        "リサイクル中",
    ]
    .iter()
    .any(|w| s.contains(w))
        || lower.starts_with("deleting ")
        || lower.starts_with("recycling ")
}

fn deleting(auto: &IUIAutomation, hwnd: HWND) -> Result<bool> {
    // SAFETY: Automation objects never leave this MTA; the query is limited to
    // a single verified dialog. Text is discarded immediately after matching.
    unsafe {
        let root = auto.ElementFromHandle(hwnd)?;
        if deletion_text(&root.CurrentName()?.to_string()) {
            return Ok(true);
        }
        let condition = auto.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TextControlTypeId.0),
        )?;
        let labels = root.FindAll(TreeScope_Descendants, &condition)?;
        for i in 0..labels.Length()?.min(48) {
            if deletion_text(&labels.GetElement(i)?.CurrentName()?.to_string()) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

struct Search {
    owner: u32,
    found: HWND,
}

unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> windows::core::BOOL {
    std::panic::catch_unwind(|| {
        // SAFETY: Synchronous EnumWindows passes our stack Search back unchanged.
        let s = unsafe { &mut *(param.0 as *mut Search) };
        if matches_window(hwnd, s.owner) {
            s.found = hwnd;
            return false.into();
        }
        true.into()
    })
    .unwrap_or_default()
}

fn find(owner: u32) -> HWND {
    let mut s = Search {
        owner,
        found: HWND::default(),
    };
    // SAFETY: No pointer is retained after the synchronous enumeration.
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM((&raw mut s) as isize));
    }
    s.found
}

pub fn run(rx: Receiver<Option<Selection>>, send: SyncSender<Input>) {
    let Ok(_apt) = Apartment::new(COINIT_MULTITHREADED) else {
        return;
    };
    // SAFETY: This thread owns the component and all its interfaces.
    let auto: Result<IUIAutomation> =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) };
    let mut selection: Option<Selection> = None;
    let mut hwnd = HWND::default();
    let mut next = Instant::now();
    let mut positive = false;
    let mut handoff_until = None;
    loop {
        let delay = if selection.is_some() {
            next.saturating_duration_since(Instant::now())
        } else {
            Duration::from_secs(60)
        };
        match rx.recv_timeout(delay) {
            Ok(None) => {
                selection = None;
                hwnd = HWND::default();
                positive = false;
                handoff_until = None;
                continue;
            }
            Ok(Some(s)) if hwnd.is_invalid() => {
                selection = Some(s);
                handoff_until = None;
            }
            Ok(Some(_)) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let Some(s) = &selection else { continue };
        let now = Instant::now();
        if now < next {
            continue;
        }
        next = now + Duration::from_millis(350);
        if hwnd.is_invalid() {
            if handoff_until.map_or_else(
                || now.saturating_duration_since(s.group) > crate::correlate::TTL,
                |until| now >= until,
            ) {
                selection = None;
                continue;
            }
            hwnd = find(s.pid);
            if hwnd.is_invalid() {
                continue;
            }
            handoff_until = None;
        } else if !matches_window(hwnd, s.pid) {
            // A confirmation prompt can be replaced by a separate progress
            // window without returning to the folder view. Keep its group ID
            // for the next two polls, even after a long confirmation wait.
            let _ = send.send(Input::Closed(s.group));
            hwnd = HWND::default();
            if positive {
                selection = None;
            } else {
                handoff_until = Some(now + Duration::from_millis(850));
            }
            positive = false;
            continue;
        }
        if !positive {
            positive = auto
                .as_ref()
                .is_ok_and(|a| deleting(a, hwnd).unwrap_or(false));
        }
        if send.send(Input::Progress(s.group, positive)).is_err() {
            break;
        }
    }
}

#[test]
fn activity_labels_are_not_completion_evidence() {
    for s in [
        "C から 329 個の項目を削除中",
        "ごみ箱に移動しています",
        "Recycling 12 items",
        "Deleting 3 items",
    ] {
        assert!(deletion_text(s));
    }
    for s in [
        "20% 完了",
        "削除しますか？",
        "Moving 2 items",
        "ファイルのコピー中",
        "Delete 20 items?",
    ] {
        assert!(!deletion_text(s));
    }
}

#[test]
#[ignore = "requires an interactive Windows desktop and UI Automation"]
fn native_progress_lifecycle() -> Result<()> {
    // This test uses an off-screen window owned by the test process. Explorer
    // and the filesystem are not touched.
    use std::sync::mpsc::sync_channel;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let _apt = Apartment::new(COINIT_APARTMENTTHREADED)?;
    let group = Instant::now();
    // SAFETY: The class has a static procedure and no user data. The window is
    // created, pumped and destroyed on this test thread.
    let window = unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(super::proc),
            lpszClassName: w!("OperationStatusWindow"),
            hInstance: instance,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.lpszClassName,
            w!("Download Buster テスト · 削除中（模擬）"),
            WS_POPUP | WS_VISIBLE,
            -30000,
            -30000,
            120,
            30,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    let (tx, rx) = sync_channel(2);
    let (events, receive) = sync_channel(16);
    let monitor = std::thread::spawn(move || run(rx, events));
    tx.send(Some(Selection {
        group,
        pid: std::process::id(),
    }))
    .unwrap();
    let mut detected = false;
    let mut closed = false;
    while group.elapsed() < Duration::from_secs(7) {
        // SAFETY: Dispatch local messages for the UIA provider.
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        match receive.recv_timeout(Duration::from_millis(10)) {
            Ok(Input::Progress(g, true)) if g == group && !detected => {
                detected = true;
                // SAFETY: Hide the test window on its creating thread.
                unsafe {
                    let _ = ShowWindow(window, SW_HIDE);
                }
            }
            Ok(Input::Closed(g)) if g == group => {
                closed = true;
                break;
            }
            _ => {}
        }
    }
    drop(tx);
    drop(receive);
    // SAFETY: No more use of the test window by its owner.
    unsafe {
        DestroyWindow(window)?;
    }
    monitor.join().unwrap();
    assert!(detected && closed, "detected={detected} closed={closed}");
    Ok(())
}
