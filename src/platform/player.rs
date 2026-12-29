use super::{BULK_TIMER, Controller, FRAME, center, observer::Output, overlay};
use crate::{
    config::Config,
    core::{Batch, Combo, Point},
    render::{Atlas, Scene},
};
use std::time::{Duration, Instant};
use windows::{Win32::Foundation::E_FAIL, core::Result};

#[derive(Clone, Copy)]
pub(super) enum Demo {
    Single(u64),
    Bulk,
}

struct Sequence {
    group: Instant,
    at: Point,
    step: usize,
}

impl Sequence {
    fn advance(&mut self) -> Output {
        self.step += 1;
        let count = match self.step {
            3 => 10,
            11 => 90,
            19 => 900,
            23 => return Output::Summary(self.group),
            _ => return Output::Progress(self.group, Some(self.at)),
        };
        let mut b = Batch::demo(count, self.at);
        b.operation = Some(self.group);
        b.total.bytes = count as u128 * 1_280_000;
        b.origins[0].total = b.total;
        Output::Hits(b)
    }
}

enum Playback {
    Live,
    Demo,
    Bulk(Sequence),
}

pub(super) struct Player {
    playback: Playback,
    displayed_group: Option<Instant>,
    scene: Scene,
    overlay: overlay::Overlay,
    combo: Combo,
    atlas: Atlas,
}

impl Player {
    pub(super) fn new() -> Result<Self> {
        let atlas = Atlas::new().map_err(|s| windows::core::Error::new(E_FAIL, &s))?;
        Ok(Self {
            displayed_group: None,
            playback: Playback::Live,
            scene: Scene::default(),
            overlay: overlay::Overlay::default(),
            combo: Combo::default(),
            atlas,
        })
    }

    pub(super) fn clear(&mut self, window: &Controller) {
        window.cancel(FRAME);
        window.cancel(BULK_TIMER);
        self.playback = Playback::Live;
        self.scene = Scene::default();
        self.overlay = overlay::Overlay::default();
        self.combo = Combo::default();
        self.displayed_group = None;
    }

    pub(super) fn start_demo(&mut self, window: &Controller, c: &Config, mode: Demo) -> Result<()> {
        self.clear(window);
        self.playback = Playback::Demo;
        let at = center();
        match mode {
            Demo::Single(n) => self.present(window, c, Output::Hits(Batch::demo(n, at))),
            Demo::Bulk => {
                let group = Instant::now();
                self.playback = Playback::Bulk(Sequence { group, at, step: 0 });
                window.timer(BULK_TIMER, 350)?;
                self.present(window, c, Output::Progress(group, Some(at)))
            }
        }
    }

    pub(super) fn advance_demo(&mut self, window: &Controller, c: &Config) -> Result<()> {
        let Playback::Bulk(sequence) = &mut self.playback else {
            return Ok(());
        };
        let output = sequence.advance();
        if matches!(output, Output::Summary(_)) {
            window.cancel(BULK_TIMER);
            self.playback = Playback::Demo;
        }
        self.present(window, c, output)
    }

    pub(super) fn frame(&mut self, window: &Controller, c: &Config) -> Result<bool> {
        if self
            .overlay
            .frame(&mut self.scene, Instant::now(), &c.effects)?
        {
            return Ok(true);
        }
        window.cancel(FRAME);
        // A bulk demo can have idle frames between two scheduled steps.
        Ok(matches!(self.playback, Playback::Bulk(_)))
    }

    pub(super) fn live(&mut self, window: &Controller, c: &Config, output: Output) -> Result<()> {
        if !matches!(self.playback, Playback::Live) {
            self.clear(window);
        }
        self.present(window, c, output)
    }

    fn hit(&mut self, now: Instant, c: &Config, batch: Batch) {
        let cfg = &c.effects;
        let total = self.combo.push(
            now,
            Duration::from_millis(cfg.combo_timeout_ms),
            batch.total,
            batch.operation,
        );
        self.displayed_group = batch.operation;
        for (i, o) in batch.origins.iter().enumerate() {
            self.scene.add(
                o,
                total,
                overlay::screen(o.at),
                cfg,
                now,
                (i + 1 == batch.origins.len()).then_some(&self.atlas),
            );
        }
    }

    fn present(&mut self, window: &Controller, c: &Config, output: Output) -> Result<()> {
        let now = Instant::now();
        match output {
            Output::Hits(batch) => self.hit(now, c, batch),
            Output::Progress(group, point) => {
                if self.displayed_group == Some(group) {
                    self.scene.hold_total(now, c.effects.text_lifetime_ms);
                }
                let Some(at) = point else { return Ok(()) };
                self.scene.progress(at, overlay::screen(at).0, now);
            }
            Output::Summary(id) => {
                // The last hit already displayed the final count. End the hold
                // without creating a new HUD, burst or animation timer.
                if self.displayed_group == Some(id) {
                    self.displayed_group = None;
                    self.scene.release_total(now);
                }
                return Ok(());
            }
        }
        self.overlay.frame(&mut self.scene, now, &c.effects)?;
        window.timer(FRAME, (1000 / c.effects.max_fps).max(1))
    }
}

#[test]
fn bulk_demo_reaches_one_thousand_without_counting_pulses() {
    let group = Instant::now();
    let mut demo = Sequence {
        group,
        at: Point::default(),
        step: 0,
    };
    let mut combo = Combo::default();
    let mut counts = Vec::new();
    let mut total = crate::core::Total::default();
    for tick in 1..=23 {
        match demo.advance() {
            Output::Hits(b) => {
                total = combo.push(
                    group + Duration::from_millis(350 * tick),
                    Duration::from_millis(2200),
                    b.total,
                    b.operation,
                );
                counts.push(total.count);
            }
            Output::Progress(..) => {}
            Output::Summary(id) => {
                assert_eq!(id, group);
                assert_eq!(tick, 23);
            }
        }
    }
    assert_eq!(counts, [10, 100, 1000]);
    assert_eq!(total.label(crate::config::Units::Si), "1.28 GB 撃破！");
}
