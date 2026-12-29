use super::*;
use crate::config::Config;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::{System::Registry::*, UI::Shell::*};

pub const SINGLE: i32 = 10;
pub const TEN: i32 = 11;
pub const HUNDRED: i32 = 12;
pub const THOUSAND: i32 = 13;
pub const BULK: i32 = 14;
pub const PAUSE: i32 = 1;
pub const REDUCE: i32 = 2;
pub const AUTO: i32 = 3;
pub const FOLDER: i32 = 4;
pub const EXIT: i32 = 5;

pub struct Tray {
    data: NOTIFYICONDATAW,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let mut pixels = [0u32; 256];
        let mut mask = [255u8; 32];
        let lines = [
            ".......x........",
            "....x..xx....x..",
            "....xo.xx...ox..",
            ".x..xoyox..oyx..",
            "..xoooyoyoyox...",
            "...xoywwwyox..xx",
            "xxooywwwwyyooox.",
            ".xoywwwwwwyox...",
            "..xoywwwwwyoox..",
            "..xoyywwwyyyoxx.",
            "..oyoyyyyyox....",
            ".ox.oxoyoxoxx...",
            ".x..x.oxo..ox...",
            "...x..ox....x...",
            "......x.........",
            "................",
        ];
        for (i, b) in lines.iter().flat_map(|s| s.bytes()).enumerate() {
            let color = match b {
                b'x' => 0x6f282a,
                b'o' => 0xff6f21,
                b'y' => 0xffce59,
                b'w' => 0xfff8d9,
                _ => continue,
            };
            pixels[i] = 0xff000000 | color;
            mask[i / 8] &= !(128 >> (i % 8));
        }
        // SAFETY: 16 rows of word-aligned mask and 16x16 BGRA pixels.
        let icon =
            unsafe { CreateIcon(None, 16, 16, 1, 32, mask.as_ptr(), pixels.as_ptr().cast())? };
        Ok(Self {
            data: NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: TRAY,
                hIcon: icon,
                ..Default::default()
            },
        })
    }

    pub fn status(&mut self, title: &str, add: bool) -> bool {
        self.data.szTip.fill(0);
        for (dst, c) in self
            .data
            .szTip
            .iter_mut()
            .take(127)
            .zip(title.encode_utf16())
        {
            *dst = c;
        }
        // SAFETY: The HWND and icon outlive this registration.
        unsafe { Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &self.data).as_bool() }
    }

    pub fn menu(&self, c: &Config, shadow: bool) -> Result<i32> {
        // SAFETY: Menu lives for the modal call. Strings are copied by AppendMenuW.
        unsafe {
            let menu = Menu(CreatePopupMenu()?);
            let add = |id: i32, label: &str, on: bool| {
                let text = wide(label);
                AppendMenuW(
                    menu.0,
                    if id == 0 {
                        MF_SEPARATOR
                    } else if on {
                        MF_CHECKED
                    } else {
                        MF_STRING
                    },
                    id as usize,
                    PCWSTR(text.as_ptr()),
                )
            };
            add(
                PAUSE,
                if c.effects.enabled {
                    "一時停止"
                } else {
                    "監視を再開"
                },
                false,
            )?;
            add(REDUCE, "低刺激モード", c.effects.reduced_motion)?;
            if !shadow {
                add(0, "", false)?;
                add(SINGLE, "デモ　単体  ·  24.5 MB", false)?;
                add(TEN, "デモ　10 COMBO!", false)?;
                add(HUNDRED, "デモ　100 COMBO!", false)?;
                add(THOUSAND, "デモ　1,000 COMBO!", false)?;
                add(BULK, "デモ　大量削除の流れ（約10秒）", false)?;
            }
            add(0, "", false)?;
            add(AUTO, "サインイン時に起動", c.app.autostart)?;
            add(FOLDER, "設定フォルダーを開く", false)?;
            add(EXIT, "終了", false)?;
            let mut p = POINT::default();
            GetCursorPos(&mut p)?;
            let _ = SetForegroundWindow(self.data.hWnd);
            let choice = TrackPopupMenu(
                menu.0,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                None,
                self.data.hWnd,
                None,
            );
            let _ = PostMessageW(Some(self.data.hWnd), WM_NULL, WPARAM(0), LPARAM(0));
            Ok(choice.0)
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: Unregister before destroying this tray's owned icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data);
            let _ = DestroyIcon(self.data.hIcon);
        }
    }
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: Only this guard owns the popup menu.
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

pub fn autorun(enabled: bool) -> Result<()> {
    let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("DownloadBuster");
    // SAFETY: Only the named per-user value changes. The string length
    // includes the terminator.
    unsafe {
        if enabled {
            let mut value = vec![34u16];
            value.extend(std::env::current_exe()?.as_os_str().encode_wide());
            value.extend([34, 0]);
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                name,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                (value.len() * 2) as u32,
            )
            .ok()
        } else {
            match RegDeleteKeyValueW(HKEY_CURRENT_USER, key, name) {
                ERROR_FILE_NOT_FOUND => Ok(()),
                e => e.ok(),
            }
        }
    }
}

#[test]
#[ignore = "requires interactive Windows shell"]
fn tray_cycle() -> Result<()> {
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    let window = Controller::new()?;
    let mut tray = Tray::new(window.0)?;
    assert!(tray.status("Download Buster · テスト", true));
    assert!(tray.status("Download Buster · テスト終了", false));
    Ok(())
}
