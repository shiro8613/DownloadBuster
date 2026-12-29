use super::gdi::Dib;
use super::*;
use crate::{
    config::Effects,
    core::Point,
    render::{Canvas, Rect, Scene},
};
use std::time::Instant;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

pub fn screen(p: Point) -> (Rect, f32) {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut x, mut y) = (96, 96);
    // SAFETY: The monitor is borrowed, both output structures are initialized.
    unsafe {
        let m = MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        if !GetMonitorInfoW(m, &mut info).as_bool() {
            return (
                Rect {
                    x: p.x - 320,
                    y: p.y - 240,
                    w: 640,
                    h: 480,
                },
                1.,
            );
        }
    }
    let r = info.rcWork;
    (
        Rect {
            x: r.left,
            y: r.top,
            w: (r.right - r.left).max(1),
            h: (r.bottom - r.top).max(1),
        },
        (x as f32 / 96.).clamp(1., 4.),
    )
}

struct Surface {
    hwnd: HWND,
    dib: Dib,
    shown: bool,
}

impl Surface {
    fn new(r: Rect) -> Result<Self> {
        let dib = Dib::new(r.w, r.h)?;
        // SAFETY: The built-in control lives for the process lifetime.
        // The window has no owner and does not take input focus.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                r.x,
                r.y,
                r.w,
                r.h,
                None,
                None,
                None,
                None,
            )?
        };
        Ok(Self {
            hwnd,
            dib,
            shown: false,
        })
    }

    fn paint(&mut self, r: Rect, scene: &Scene, time: Instant, cfg: &Effects) -> Result<()> {
        if self.dib.size() != (r.w, r.h) {
            self.dib = Dib::new(r.w, r.h)?;
        }
        let pixels = self.dib.pixels();
        scene.draw(&mut Canvas { pixels, rect: r }, time, cfg);
        // SAFETY: The drawing borrow has ended. The surface owns the live
        // window and selected DC, and the arguments outlive this call.
        unsafe {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x: r.x, y: r.y }),
                Some(&SIZE { cx: r.w, cy: r.h }),
                Some(self.dib.dc()),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            if !self.shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.shown = true;
            }
        }
        Ok(())
    }

    fn hide(&mut self) {
        if self.shown {
            // SAFETY: Hide this thread's own nonactivating popup.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: Window created on this thread and not shared.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[derive(Default)]
pub struct Overlay {
    surfaces: Vec<Surface>,
    regions: Vec<Rect>,
    pub bytes: u64,
}

impl Overlay {
    pub fn frame(&mut self, scene: &mut Scene, time: Instant, cfg: &Effects) -> Result<bool> {
        scene.regions(time, cfg, &mut self.regions);
        for (i, r) in self.regions.iter().copied().enumerate() {
            if i == self.surfaces.len() {
                self.surfaces.push(Surface::new(r)?);
            }
            self.surfaces[i].paint(r, scene, time, cfg)?;
            self.bytes = self.bytes.saturating_add((r.w * r.h) as u64 * 4);
        }
        for s in &mut self.surfaces[self.regions.len()..] {
            s.hide();
        }
        Ok(!self.regions.is_empty())
    }
}

#[test]
#[ignore = "interactive desktop: renders one brief static effect"]
fn layered_stress() -> Result<()> {
    use crate::{core::Batch, render::Atlas};
    use windows::Win32::System::Threading::*;
    let resources = || {
        // SAFETY: Pseudo handle to current process only. No transferred ownership.
        unsafe {
            (
                GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS),
                GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS),
            )
        }
    };
    let at = super::center();
    let point = POINT { x: at.x, y: at.y };
    let desktop = || {
        // SAFETY: These calls return borrowed window IDs for equality checks.
        unsafe { (GetForegroundWindow(), WindowFromPoint(point)) }
    };
    let initial = desktop();
    let bounds = screen(at);
    let cfg = Effects::default();
    let atlas = Atlas::new().unwrap();
    let batch = Batch::demo(1, at);
    let mut overlay = Overlay::default();
    let mut samples = Vec::new();
    let mut baseline = None;
    for i in 0..1000 {
        let start = Instant::now();
        let mut scene = Scene::default();
        scene.add(
            &batch.origins[0],
            batch.total,
            bounds,
            &cfg,
            start,
            Some(&atlas),
        );
        assert!(overlay.frame(&mut scene, start, &cfg)?);
        samples.push(start.elapsed().as_micros());
        if i == 10 {
            baseline = Some(resources());
            assert_eq!(desktop(), initial);
        }
    }
    let final_count = resources();
    assert_eq!(baseline, Some(final_count));
    assert_eq!(desktop(), initial);
    samples.sort_unstable();
    println!(
        "frames=1000 p95={}us p99={}us bytes={} GDI/USER={final_count:?} focus+hit=unchanged",
        samples[949], samples[989], overlay.bytes
    );
    assert!(!overlay.frame(&mut Scene::default(), Instant::now(), &cfg)?);
    Ok(())
}
