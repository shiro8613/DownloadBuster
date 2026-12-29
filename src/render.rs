#![forbid(unsafe_code)]

use crate::{
    config::Effects,
    core::{Origin, Point, Total},
};
use std::{collections::HashMap, time::Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    fn combine(self, b: Rect) -> Self {
        let x = self.x.min(b.x);
        let y = self.y.min(b.y);
        Self {
            x,
            y,
            w: (self.x + self.w).max(b.x + b.w) - x,
            h: (self.y + self.h).max(b.y + b.h) - y,
        }
    }

    fn clip(self, b: Rect) -> Self {
        let x = self.x.max(b.x);
        let y = self.y.max(b.y);
        Self {
            x,
            y,
            w: ((self.x + self.w).min(b.x + b.w) - x).max(0),
            h: ((self.y + self.h).min(b.y + b.h) - y).max(0),
        }
    }
}

pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub rect: Rect,
}

impl Canvas<'_> {
    fn block(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32, opacity: f32) {
        let r = Rect { x, y, w, h }.clip(self.rect);
        if r.w == 0 || r.h == 0 {
            return;
        }
        let a = (opacity.clamp(0., 1.) * 255.) as u32;
        let rb = ((color & 0xff00ff) * a + 0x800080) >> 8 & 0xff00ff;
        let g = ((color & 0xff00) * a + 0x8000) >> 8 & 0xff00;
        let src = (a << 24) | rb | g;
        for j in 0..r.h {
            let i = ((r.y - self.rect.y + j) * self.rect.w + r.x - self.rect.x) as usize;
            let row = &mut self.pixels[i..i + r.w as usize];
            if a == 255 {
                row.fill(0xff000000 | color);
            } else {
                for dst in row {
                    let inv = 255 - a;
                    let bg_rb = (((*dst & 0xff00ff) * inv) >> 8) & 0xff00ff;
                    let bg_ag = (((*dst >> 8) & 0xff00ff) * inv) & 0xff00ff00;
                    *dst = src + (bg_rb | bg_ag);
                }
            }
        }
    }

    fn dot(&mut self, x: i32, y: i32, d: i32, c: u32, a: f32) {
        self.block(x - d / 2, y - d / 2, d, d, c, a);
    }
}

struct Glyph {
    advance: i32,
    ink: Vec<(i32, i32)>,
}

pub struct Atlas(HashMap<char, Glyph>);
const CHARS: &str = "0123456789., BKMGTPEiCOM!撃破！容量不明以上";

impl Atlas {
    pub fn new() -> Result<Self, String> {
        let font = fontdue::Font::from_bytes(
            include_bytes!("../assets/fonts/DotGothic16-Regular.ttf") as &[u8],
            fontdue::FontSettings::default(),
        )
        .map_err(str::to_owned)?;
        let mut glyphs = HashMap::new();
        for c in CHARS.chars() {
            if !font.has_glyph(c) {
                return Err(format!("Missing glyph {c}"));
            }
            // DotGothic16 places its dot centres close to integer em/16
            // coordinates. Sampling those centres keeps adjacent strokes apart.
            let (m, mask) = font.rasterize(c, 128.);
            let advance = (m.advance_width / 8.).round() as i32;
            let mut ink = Vec::new();
            for y in 0..17 {
                for x in 0..advance {
                    let col = x * 8 + 7 - m.xmin;
                    let row = m.height as i32 + m.ymin - (14 - y) * 8 + 7;
                    if col >= 0
                        && row >= 0
                        && col < m.width as i32
                        && row < m.height as i32
                        && mask[row as usize * m.width + col as usize] >= 128
                    {
                        ink.push((x, y));
                    }
                }
            }
            glyphs.insert(c, Glyph { advance, ink });
        }
        Ok(Self(glyphs))
    }

    fn line(&self, s: &str, gold: bool) -> Line {
        let mut x = 2;
        let mut ink = Vec::new();
        for c in s.chars() {
            if let Some(g) = self.0.get(&c) {
                for &(dx, y) in &g.ink {
                    ink.push((x + dx, y + 2));
                }
                x += g.advance + 1;
            }
        }
        let width = x + 3;
        let mut bitmap = vec![0u32; (width * 23) as usize];
        let mut put = |x: i32, y: i32, c: u32| {
            if x >= 0 && x < width && (0..23).contains(&y) {
                bitmap[(y * width + x) as usize] = c;
            }
        };
        for &(x, y) in &ink {
            for i in -1..=1 {
                for j in -1..=1 {
                    put(x + 1 + i, y + 2 + j, 0x241529);
                }
            }
        }
        for &(x, y) in &ink {
            for i in -1..=1 {
                for j in -1..=1 {
                    put(x + i, y + j, 0x44251a);
                }
            }
        }
        for (x, y) in ink {
            put(
                x,
                y,
                match (gold, y) {
                    (true, 0..=6) => 0xfff3af,
                    (true, 7..=12) => 0xffce59,
                    (true, _) => 0xff9829,
                    (false, 0..=10) => 0xffffff,
                    _ => 0xfff3af,
                },
            );
        }
        let dots = bitmap
            .into_iter()
            .enumerate()
            .filter(|(_, v)| *v != 0)
            .map(|(i, v)| (i as i32 % width, i as i32 / width, v))
            .collect();
        Line { width, dots }
    }
}

struct Line {
    width: i32,
    dots: Vec<(i32, i32, u32)>,
}

struct Hud {
    lines: Vec<Line>,
    at: Point,
    bounds: Rect,
    scale: i32,
    start: Instant,
    hold: Option<(Instant, Instant)>,
}

impl Hud {
    fn elapsed(&self, now: Instant) -> std::time::Duration {
        let age = now.saturating_duration_since(self.start);
        let paused = self
            .hold
            .map_or(std::time::Duration::ZERO, |(from, until)| {
                now.min(until).saturating_duration_since(from)
            });
        age.saturating_sub(paused)
    }

    fn area(&self) -> Rect {
        let width = self.lines.iter().map(|l| l.width).max().unwrap_or(1);
        let w = (width * self.scale * 115 / 100 + 8).min(self.bounds.w);
        let h = (self.lines.len() as i32 * 24 * self.scale + 45 * self.scale).min(self.bounds.h);
        Rect {
            x: (self.at.x - w / 2).clamp(self.bounds.x, self.bounds.x + self.bounds.w - w),
            y: (self.at.y - h + 8 * self.scale)
                .clamp(self.bounds.y, self.bounds.y + self.bounds.h - h),
            w,
            h,
        }
    }

    fn draw(&self, canvas: &mut Canvas, now: Instant, lifetime: u64) {
        let elapsed = self.elapsed(now).as_secs_f32() * 1000.;
        let t = elapsed / lifetime as f32;
        let alpha = ((1. - t) / 0.36).clamp(0., 1.);
        let pop = 1. + 0.15 * (elapsed.min(150.) / 150. * std::f32::consts::PI).sin();
        let r = self.area();
        let s = (self.scale as f32 * pop)
            .min((r.w - 2) as f32 / self.lines.iter().map(|l| l.width).max().unwrap_or(1) as f32);
        let zoom = |v: i32| (s * v as f32).round() as i32;
        let y0 = r.y + r.h
            - zoom(self.lines.len() as i32 * 22)
            - ((14. + t * 15.) * self.scale as f32) as i32;
        for (i, line) in self.lines.iter().enumerate() {
            let x0 = r.x + (r.w - zoom(line.width)) / 2;
            for &(x, y, c) in &line.dots {
                canvas.block(
                    x0 + zoom(x),
                    y0 + zoom(y + i as i32 * 21),
                    zoom(x + 1) - zoom(x),
                    zoom(y + 1) - zoom(y),
                    c,
                    alpha,
                );
            }
        }
    }
}

fn tier(n: u64) -> usize {
    [2, 10, 50, 100, 500, 1000].partition_point(|&v| n >= v)
}

fn budget(bytes: u128) -> (f32, usize, f32) {
    match bytes {
        0..1_000_000 => (48., 36, 0.4),
        1_000_000..100_000_000 => (96., 80, 0.65),
        100_000_000..1_000_000_000 => (160., 152, 0.85),
        1_000_000_000..10_000_000_000 => (260., 248, 1.1),
        _ => (360., 400, 1.3),
    }
}

struct Particle {
    vx: f32,
    vy: f32,
    d: i32,
    color: u32,
    delay: f32,
    offset: (f32, f32),
    life: f32,
    shard: bool,
    texture: Option<[u32; 4]>,
}

struct Burst {
    at: Point,
    area: Rect,
    start: Instant,
    life: f32,
    radius: f32,
    stars: Vec<Particle>,
    level: usize,
    flash: bool,
    scale: f32,
}
const FIRE: [u32; 6] = [0xfff3af, 0xffce59, 0xff9829, 0xef4444, 0xffae27, 0xfff9df];

impl Burst {
    fn new(o: &Origin, total: Total, bounds: Rect, dpi: f32, c: &Effects, now: Instant) -> Self {
        let level = tier(total.count);
        let (base, count, life) = budget(o.total.bytes);
        let motion = if c.reduced_motion { 0.5 } else { 1. };
        let radius = ((base + [0., 8., 16., 30., 70., 96., 142.][level]) * dpi).min(380.) * motion;
        let count = ((count + [0, 15, 24, 40, 72, 96, 112][level]) as f32 * motion) as usize;
        let at = o.at;
        let r = (radius * 1.15) as i32 + 10;
        let area = Rect {
            x: at.x - r,
            y: at.y - r,
            w: r * 2,
            h: r * 2,
        }
        .clip(bounds);
        let mut seed =
            0x8f47235au32 ^ (at.x as u32).rotate_left(9) ^ at.y as u32 ^ total.count as u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 16777216.
        };
        let mut stars = Vec::with_capacity(count);
        let chain = if o.folder && o.total.count > 1 {
            (o.total.count.ilog2() as usize + 1).min(8)
        } else {
            0
        };
        for i in 0..count.min(c.max_particles) {
            let a = random() * std::f32::consts::TAU;
            let shard = i % 3 == 0;
            let mut texture = None;
            let mut color = match level {
                3 => [0xff9829, 0xef4444][i % 2],
                4.. => FIRE[i % 3],
                _ => FIRE[i % 6],
            };
            if shard {
                color = if o.folder {
                    [0xffb72f, 0xffe698, 0xe68529][(i / 3) % 3]
                } else {
                    [0xeef7ff, 0x729ee6, 0x3c60a8][(i / 3) % 3]
                };
                if let Some(icon) = &o.icon
                    && !icon.is_empty()
                {
                    for _ in 0..8 {
                        let idx = (random() * icon.len() as f32) as usize % icon.len();
                        let p = icon[idx];
                        if p >> 24 > 180 {
                            color = p & 0xffffff;
                            let width = icon.len().isqrt();
                            if width * width == icon.len()
                                && idx % width + 1 < width
                                && idx + width + 1 < icon.len()
                            {
                                texture =
                                    Some([idx, idx + 1, idx + width, idx + width + 1].map(|j| {
                                        if icon[j] >> 24 > 160 {
                                            icon[j] & 0xffffff
                                        } else {
                                            color
                                        }
                                    }));
                            }
                            break;
                        }
                    }
                }
            }
            let sub = if i % 2 == 1 && chain > 0 {
                1 + (i / 2) % chain
            } else {
                0
            };
            let angle = sub as f32 * 2.4;
            let (delay, offset, reach, span) = if sub == 0 {
                (0., (0., 0.), 1., life)
            } else {
                (
                    sub as f32 * 0.068,
                    (radius * 0.46 * angle.cos(), radius * 0.46 * angle.sin()),
                    0.39,
                    0.36,
                )
            };
            let speed = radius * reach * (0.3 + 0.68 * random());
            stars.push(Particle {
                vx: a.cos() * speed,
                vy: a.sin() * speed * 0.87,
                d: ((if shard {
                    4. + random() * 6.
                } else {
                    2. + random() * 3.
                }) * dpi)
                    .round() as i32,
                color,
                delay,
                offset,
                life: span * (0.65 + random() * 0.35),
                shard,
                texture,
            });
        }
        Self {
            at,
            area,
            start: now,
            life: if chain > 0 {
                life.max(chain as f32 * 0.068 + 0.36)
            } else {
                life
            },
            radius,
            stars,
            level,
            flash: c.flash_enabled && !c.reduced_motion,
            scale: dpi,
        }
    }

    fn age(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.start).as_secs_f32()
    }

    fn draw(&self, c: &mut Canvas, now: Instant) {
        let age = self.age(now);
        let t = age / self.life;
        let Point { x, y } = self.at;
        let radius = self.radius;
        if self.flash && age < 0.09 {
            let a = 1. - age / 0.09;
            for i in 0..7 {
                let d = (radius.min(88.) * (7 - i) as f32 / 9. * a) as i32;
                c.block(x - d / 2, y - i * 2, d, 4 * i + 1, 0xfff3af, a * 0.8);
            }
        }
        let rings = if self.level >= 5 || radius >= 235. {
            3
        } else {
            1
        };
        for (j, &ring_color) in FIRE.iter().take(rings).enumerate() {
            let u = (t - j as f32 * 0.1) * 1.8;
            if !(0.0..1.).contains(&u) {
                continue;
            }
            let r = radius * (1. - (1. - u).powi(3));
            let d = ((1. - u) * 5. * self.scale).ceil() as i32;
            let steps = ((r * 1.5) as usize).clamp(40, 360);
            for i in 0..steps {
                if i % 11 == 0 && j > 0 {
                    continue;
                }
                let a = i as f32 * std::f32::consts::TAU / steps as f32;
                c.dot(
                    x + (a.cos() * r) as i32,
                    y + (a.sin() * r) as i32,
                    d,
                    if self.level == 2 {
                        0xff9829
                    } else {
                        ring_color
                    },
                    1. - u,
                );
            }
        }
        for p in &self.stars {
            let u = (age - p.delay) / p.life;
            if !(0.0..1.).contains(&u) {
                continue;
            }
            let k = 1. - (1. - u).powi(3);
            let opacity = ((1. - u) * 2.).min(1.);
            let px = x + (p.offset.0 + p.vx * k) as i32;
            let py = y + (p.offset.1 + p.vy * k + radius * 0.23 * u * u) as i32;
            let d = ((p.d as f32 * (1. - u * 0.6)) as i32).max(1);
            if p.shard {
                c.dot(px + 1, py + 2, d + 1, 0x44251a, opacity * 0.75);
            } else {
                c.dot(
                    px - (p.vx * 0.05) as i32,
                    py - (p.vy * 0.05) as i32,
                    d,
                    0xef4444,
                    opacity * 0.6,
                );
            }
            if let Some(colors) = p.texture
                && d >= 4
            {
                let half = d / 2;
                for (i, color) in colors.into_iter().enumerate() {
                    c.block(
                        px - half + (i as i32 % 2) * half,
                        py - half + (i as i32 / 2) * half,
                        half,
                        half,
                        color,
                        opacity,
                    );
                }
            } else {
                c.dot(px, py, d, p.color, opacity);
            }
        }
    }
}

#[derive(Default)]
pub struct Scene {
    pulse: Option<(Point, Rect, Instant)>,
    bursts: Vec<Burst>,
    hud: Option<Hud>,
    edge: Option<(Rect, Instant)>,
}

impl Scene {
    pub fn progress(&mut self, at: Point, bounds: Rect, now: Instant) {
        let rect = Rect {
            x: at.x - 36,
            y: at.y - 36,
            w: 72,
            h: 72,
        }
        .clip(bounds);
        if rect.w > 0 && rect.h > 0 {
            let start = self
                .pulse
                .filter(|(p, _, _)| *p == at)
                .map_or(now, |(_, _, t)| t);
            if now.saturating_duration_since(start) >= std::time::Duration::from_millis(700)
                || self.pulse.is_none()
                || self.pulse.is_some_and(|(p, _, _)| p != at)
            {
                self.pulse = Some((at, rect, now));
            }
        }
    }

    // Pause only the steady part of an existing animation. A late heartbeat
    // cannot rewind a fade or resurrect expired text. The lease is bounded
    // so a lost completion message cannot leave a permanent overlay.
    pub fn hold_total(&mut self, now: Instant, lifetime_ms: u64) {
        let Some(hud) = &mut self.hud else { return };
        let until = now + std::time::Duration::from_millis(1600);
        if let Some((_, end)) = &mut hud.hold {
            if now <= *end {
                *end = until;
            }
        } else if hud.elapsed(now).as_millis() < u128::from(lifetime_ms) * 60 / 100 {
            let steady = hud.start
                + std::time::Duration::from_millis(lifetime_ms.div_ceil(3).clamp(150, 650));
            hud.hold = Some((steady.max(now), until));
        }
    }

    pub fn release_total(&mut self, now: Instant) {
        self.pulse = None;
        if let Some(hud) = &mut self.hud
            && let Some((_, end)) = &mut hud.hold
        {
            *end = now.min(*end);
        }
    }

    fn summary(
        &mut self,
        at: Point,
        total: Total,
        screen: (Rect, f32),
        cfg: &Effects,
        now: Instant,
        atlas: &Atlas,
    ) {
        let (bounds, dpi) = screen;
        let mut lines = Vec::new();
        if let Some(s) = total.combo() {
            lines.push(atlas.line(&s, true));
        }
        lines.push(atlas.line(&total.label(cfg.units), false));
        self.hud = Some(Hud {
            lines,
            scale: (2. * dpi).round() as i32,
            at,
            bounds,
            start: now,
            hold: None,
        });
    }

    pub fn add(
        &mut self,
        o: &Origin,
        total: Total,
        screen: (Rect, f32),
        cfg: &Effects,
        now: Instant,
        atlas: Option<&Atlas>,
    ) {
        let (bounds, dpi) = screen;
        self.pulse = None;
        let burst = Burst::new(o, total, bounds, dpi, cfg, now);
        self.bursts.push(burst);
        while self.bursts.len() > cfg.max_active_effects
            || self.bursts.iter().map(|b| b.stars.len()).sum::<usize>() > cfg.max_particles
        {
            self.bursts.remove(0);
        }
        if let Some(atlas) = atlas {
            self.summary(o.at, total, screen, cfg, now, atlas);
            if !cfg.reduced_motion && cfg.flash_enabled && total.count >= 1000 {
                self.edge = Some((bounds, now));
            }
        }
    }

    pub fn regions(&mut self, now: Instant, cfg: &Effects, out: &mut Vec<Rect>) {
        out.clear();
        self.bursts.retain(|b| b.age(now) < b.life);
        self.hud
            .take_if(|h| h.elapsed(now).as_millis() >= cfg.text_lifetime_ms as u128);
        self.edge
            .take_if(|(_, t)| now.saturating_duration_since(*t).as_millis() >= 180);
        if let Some(h) = &self.hud {
            out.push(h.area());
        }
        self.pulse
            .take_if(|(_, _, t)| now.saturating_duration_since(*t).as_millis() >= 700);
        if let Some((_, r, _)) = self.pulse
            && out.len() < cfg.max_surfaces
        {
            out.push(r);
        }
        for b in self.bursts.iter().rev() {
            if b.area.w == 0 || b.area.h == 0 {
                continue;
            }
            if let Some(existing) = out.iter_mut().find(|a| {
                let u = a.combine(b.area);
                u.w <= 1100 && u.h <= 1100 && u.w * u.h <= (a.w * a.h + b.area.w * b.area.h) * 2
            }) {
                *existing = existing.combine(b.area);
            } else if out.len() < cfg.max_surfaces {
                out.push(b.area);
            }
        }
        if let Some((r, _)) = self.edge {
            for a in [
                Rect { h: 5, ..r },
                Rect {
                    y: r.y + r.h - 5,
                    h: 5,
                    ..r
                },
                Rect { w: 5, ..r },
                Rect {
                    x: r.x + r.w - 5,
                    w: 5,
                    ..r
                },
            ] {
                if out.len() < cfg.max_surfaces {
                    out.push(a);
                }
            }
        }
    }

    pub fn draw(&self, canvas: &mut Canvas, now: Instant, cfg: &Effects) {
        canvas.pixels.fill(0);
        if let Some((p, _, start)) = self.pulse {
            let f = now.saturating_duration_since(start).as_secs_f32() / 0.7;
            for i in 0..8 {
                let angle = (i as f32 / 8. + f * 0.25) * std::f32::consts::TAU;
                let radius = (if cfg.reduced_motion { 14. } else { 30. }) * (1. - f * 0.65);
                let x = p.x + (angle.cos() * radius) as i32;
                let y = p.y + (angle.sin() * radius) as i32;
                canvas.dot(x, y, 5, 0x44251a, 1. - f);
                canvas.dot(x, y, 3, FIRE[i % 3], 1. - f);
            }
        }
        if let Some((r, start)) = self.edge {
            let a = 1. - now.saturating_duration_since(start).as_secs_f32() / 0.18;
            for y in [r.y, r.y + r.h - 5] {
                canvas.block(r.x, y, r.w, 5, 0xffce59, a);
            }
            for x in [r.x, r.x + r.w - 5] {
                canvas.block(x, r.y, 5, r.h, 0xffce59, a);
            }
        }
        for b in &self.bursts {
            let area = b.area.clip(canvas.rect);
            if area.w > 0 && area.h > 0 {
                b.draw(canvas, now);
            }
        }
        if let Some(h) = &self.hud {
            h.draw(canvas, now, cfg.text_lifetime_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Batch;
    #[test]
    fn thresholds_and_time() {
        let a = Atlas::new().unwrap();
        let now = Instant::now();
        let cfg = Effects::default();
        for (i, count) in [0, 1, 2, 10, 50, 100, 500, 1000].into_iter().enumerate() {
            assert_eq!(tier(count), i.saturating_sub(1));
            let b = Batch::demo(count, Point { x: -240, y: 20 });
            let mut s = Scene::default();
            let bounds = Rect {
                x: -1920,
                y: 0,
                w: 1920,
                h: 1080,
            };
            s.add(&b.origins[0], b.total, (bounds, 1.5), &cfg, now, Some(&a));
            assert_eq!(
                s.hud.as_ref().unwrap().lines.len(),
                1 + usize::from(count >= 2)
            );
            let rect = s.hud.as_ref().unwrap().area();
            assert_eq!(rect.clip(bounds), rect);
            for fps in [30, 60, 144] {
                let burst = &s.bursts[0];
                let n = (burst.life * fps as f32).ceil() as u64;
                let end = now + std::time::Duration::from_secs_f64(n as f64 / fps as f64);
                assert!((burst.age(end) - burst.life).abs() < 1. / fps as f32 + 0.00001);
            }
            let mut areas = Vec::new();
            s.regions(now + std::time::Duration::from_secs(3), &cfg, &mut areas);
            assert!(areas.is_empty());
        }
    }

    #[test]
    fn premultiplied() {
        let mut p = [0u32; 4];
        let mut c = Canvas {
            pixels: &mut p,
            rect: Rect {
                x: -1,
                y: -1,
                w: 2,
                h: 2,
            },
        };
        c.block(-1, -1, 1, 1, 0xff8833, 0.5);
        assert_eq!(p[0] >> 24, 127);
        assert!(p[0] >> 16 & 255 <= 127);
        assert_eq!(p[1], 0);
    }

    #[test]
    fn reduced_motion_and_budgets() {
        let cfg = Effects {
            max_particles: 64,
            max_active_effects: 2,
            max_surfaces: 1,
            reduced_motion: true,
            ..Default::default()
        };
        let bounds = Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let mut scene = Scene::default();
        let now = Instant::now();
        for i in 0..1000 {
            let b = Batch::demo(1000, Point { x: i, y: 300 });
            scene.add(&b.origins[0], b.total, (bounds, 1.), &cfg, now, None);
        }
        let mut areas = Vec::new();
        scene.regions(now, &cfg, &mut areas);
        assert_eq!(areas.len(), 1);
        assert!(scene.bursts.len() <= 2);
        assert!(scene.bursts.iter().map(|b| b.stars.len()).sum::<usize>() <= 64);
        assert!(scene.bursts.iter().all(|b| !b.flash && b.radius <= 190.));
        assert!(scene.edge.is_none());
    }
}

#[test]
#[ignore = "writes a diagnostic contact sheet in target/"]
fn preview() {
    use crate::core::Batch;
    let atlas = Atlas::new().unwrap();
    let cfg = Effects::default();
    let now = Instant::now();
    let mut out = Vec::new();
    for n in [1, 10, 100, 1000] {
        let b = Batch::demo(n, Point { x: 320, y: 240 });
        let mut s = Scene::default();
        let rect = Rect {
            x: 0,
            y: 0,
            w: 640,
            h: 400,
        };
        s.add(&b.origins[0], b.total, (rect, 1.), &cfg, now, Some(&atlas));
        let mut pixels = vec![0u32; 640 * 400];
        s.draw(
            &mut Canvas {
                pixels: &mut pixels,
                rect,
            },
            now + std::time::Duration::from_millis(205),
            &cfg,
        );
        for p in pixels {
            let a = p >> 24;
            assert!((p & 255) <= a && ((p >> 8) & 255) <= a && ((p >> 16) & 255) <= a);
            let bg = if n == 1 || n == 100 { 240 } else { 35 };
            let shade = (255 - a) * bg / 255;
            out.extend_from_slice(&(0xff000000 | ((p & 0xffffff) + shade * 0x10101)).to_le_bytes());
        }
    }
    std::fs::write("target/preview.bgra", out).unwrap();
}
