use std::ptr::NonNull;
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, SIZE},
        Graphics::Gdi::*,
        UI::Shell::{IShellItemImageFactory, SIIGBF_ICONONLY, SIIGBF_INCACHEONLY},
    },
    core::{Error, Result},
};

fn info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

struct MemoryDc(HDC);

impl MemoryDc {
    fn new() -> Result<Self> {
        // SAFETY: Create a private memory DC compatible with this thread's screen.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(Error::from_thread());
        }
        Ok(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: The DC was created by CreateCompatibleDC on this thread.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: Dib restores the previous selection before freeing its bitmap.
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

pub(super) fn icon_pixels(factory: &IShellItemImageFactory) -> Option<Vec<u32>> {
    // SAFETY: GetImage transfers ownership of an unselected bitmap to the caller.
    let bitmap = Bitmap(
        unsafe {
            factory.GetImage(
                SIZE { cx: 32, cy: 32 },
                SIIGBF_ICONONLY | SIIGBF_INCACHEONLY,
            )
        }
        .ok()?,
    );
    let mut bm = BITMAP::default();
    // SAFETY: The output buffer matches the given BITMAP size.
    let read = unsafe {
        GetObjectW(
            bitmap.0.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast()),
        )
    };
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    if read <= 0 || !(1..=128).contains(&w) || !(1..=128).contains(&h) {
        return None;
    }
    let dc = MemoryDc::new().ok()?;
    let mut pixels = vec![0u32; (w * h) as usize];
    // SAFETY: The checked dimensions and 32-bpp format match the allocated slice.
    let lines = unsafe {
        GetDIBits(
            dc.0,
            bitmap.0,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info(w, h),
            DIB_RGB_COLORS,
        )
    };
    (lines == h && pixels.iter().any(|p| *p >> 24 > 100)).then_some(pixels)
}

pub(super) struct Dib {
    dc: MemoryDc,
    _bitmap: Bitmap,
    old: HGDIOBJ,
    bits: NonNull<u32>,
    size: (i32, i32),
}

impl Dib {
    pub fn new(w: i32, h: i32) -> Result<Self> {
        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 4_000_000 {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        let dc = MemoryDc::new()?;
        let mut bits = std::ptr::null_mut();
        // SAFETY: The checked top-down 32-bpp DIB needs no row padding.
        let bitmap = Bitmap(unsafe {
            CreateDIBSection(Some(dc.0), &info(w, h), DIB_RGB_COLORS, &mut bits, None, 0)?
        });
        let bits = NonNull::new(bits.cast()).ok_or_else(|| Error::from_hresult(E_FAIL))?;
        // SAFETY: Both handles stay alive until the old object is restored.
        let old = unsafe { SelectObject(dc.0, bitmap.0.into()) };
        if old.is_invalid() {
            return Err(Error::from_hresult(E_FAIL));
        }
        Ok(Self {
            dc,
            _bitmap: bitmap,
            old,
            bits,
            size: (w, h),
        })
    }

    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    pub fn dc(&self) -> HDC {
        self.dc.0
    }

    pub fn pixels(&mut self) -> &mut [u32] {
        let (w, h) = self.size;
        // SAFETY: The bitmap owns w*h contiguous pixels. This exclusive borrow
        // ends before the DC is submitted to UpdateLayeredWindow or dropped.
        unsafe { std::slice::from_raw_parts_mut(self.bits.as_ptr(), (w * h) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: The saved object belongs to this DC. Restore it before field drops.
        unsafe {
            SelectObject(self.dc.0, self.old);
        }
    }
}
