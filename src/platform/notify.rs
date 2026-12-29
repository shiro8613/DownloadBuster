use super::*;
use crate::correlate::Change;
use std::{
    cell::Cell,
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::Win32::UI::Shell::{Common::ITEMIDLIST, *};

pub struct Watch(u32);

impl Watch {
    pub fn new(hwnd: HWND, dir: &Path) -> Option<Self> {
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut pidl = std::ptr::null_mut();
        // SAFETY: The terminated path and entry live through registration.
        unsafe {
            SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None).ok()?;
            let entry = SHChangeNotifyEntry {
                pidl,
                fRecursive: true.into(),
            };
            let flags = SHCNE_DELETE
                | SHCNE_RMDIR
                | SHCNE_RENAMEITEM
                | SHCNE_RENAMEFOLDER
                | SHCNE_CREATE
                | SHCNE_MKDIR
                | SHCNE_UPDATEDIR
                | SHCNE_UPDATEITEM;
            let id = SHChangeNotifyRegister(
                hwnd,
                SHCNRF_ShellLevel | SHCNRF_NewDelivery,
                flags.0 as i32,
                SHELL,
                1,
                &entry,
            );
            CoTaskMemFree(Some(pidl.cast()));
            (id != 0).then_some(Self(id))
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: This registration is uniquely owned by the STA worker.
        unsafe {
            let _ = SHChangeNotifyDeregister(self.0);
        }
    }
}

struct Lock(HANDLE);

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: Lock is constructed only after a successful notification lock.
        unsafe {
            let _ = SHChangeNotification_Unlock(self.0);
        }
    }
}

fn recycled(path: &Path) -> bool {
    path.components()
        .nth(2)
        .is_some_and(|part| part.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

pub fn decode(w: WPARAM, l: LPARAM) -> Option<Change> {
    let mut ids = std::ptr::null_mut();
    let mut event = 0;
    // SAFETY: NewDelivery supplies a shared handle and PID. The PIDLs belong to
    // the shell and is read only inside the lock, never sent to another thread.
    unsafe {
        let handle = SHChangeNotification_Lock(
            HANDLE(w.0 as _),
            l.0 as u32,
            Some(&mut ids),
            Some(&mut event),
        );
        if handle.is_invalid() {
            return None;
        }
        let _lock = Lock(handle);
        if ids.is_null() {
            return None;
        }
        let path = |id: *mut ITEMIDLIST| {
            if id.is_null() {
                return None;
            }
            let mut buf = [0u16; 32768];
            if !SHGetPathFromIDListEx(id, &mut buf, GPFIDL_DEFAULT).as_bool() {
                return None;
            }
            let n = buf.iter().position(|c| *c == 0)?;
            Some(PathBuf::from(OsString::from_wide(&buf[..n])))
        };
        let p = path(*ids)?;
        let kind = SHCNE_ID(event as u32 & !SHCNE_INTERRUPT.0);
        match kind {
            SHCNE_DELETE | SHCNE_RMDIR => Some(Change::Delete(p, kind == SHCNE_RMDIR)),
            SHCNE_RENAMEITEM | SHCNE_RENAMEFOLDER
                if path(*ids.add(1)).is_some_and(|q| recycled(&q)) =>
            {
                Some(Change::Delete(p, kind == SHCNE_RENAMEFOLDER))
            }
            SHCNE_UPDATEDIR => Some(Change::Dirty(p)),
            _ => Some(Change::Invalidate(p)),
        }
    }
}

pub struct Hooks(Vec<windows::Win32::UI::Accessibility::HWINEVENTHOOK>);
thread_local! {
    static TARGET: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

unsafe extern "system" fn changed(
    _: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    obj: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let _ = std::panic::catch_unwind(|| {
        if event == EVENT_OBJECT_LOCATIONCHANGE && obj != 0 {
            return;
        }
        // SAFETY: Out-of-context hooks run on the installing thread.
        // The source HWND is never retained.
        unsafe {
            if event != EVENT_SYSTEM_FOREGROUND
                && GetAncestor(hwnd, GA_ROOT) != GetForegroundWindow()
            {
                return;
            }
            let _ = TARGET.try_with(|c| {
                let _ = SetTimer(Some(c.get()), REFRESH, 32, None);
            });
        }
    });
}

impl Hooks {
    pub fn install(hwnd: HWND) -> Self {
        TARGET.set(hwnd);
        let mut hooks = Vec::new();
        for (start, end) in [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_OBJECT_FOCUS, EVENT_OBJECT_SELECTIONWITHIN),
            (EVENT_OBJECT_CONTENTSCROLLED, EVENT_OBJECT_CONTENTSCROLLED),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
            (EVENT_OBJECT_REORDER, EVENT_OBJECT_REORDER),
        ] {
            // SAFETY: Static function, no injected code, released on this same thread.
            let h = unsafe {
                windows::Win32::UI::Accessibility::SetWinEventHook(
                    start,
                    end,
                    None,
                    Some(changed),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if !h.is_invalid() {
                hooks.push(h);
            }
        }
        Self(hooks)
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            // SAFETY: Each hook was successfully installed on this thread.
            unsafe {
                let _ = windows::Win32::UI::Accessibility::UnhookWinEvent(h);
            }
        }
    }
}
