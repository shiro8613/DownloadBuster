#![forbid(unsafe_code)]

use crate::config::Units;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Total {
    pub count: u64,
    pub bytes: u128,
    pub unknown: u64,
}

impl Total {
    pub fn add(&mut self, t: Self) {
        self.count = self.count.saturating_add(t.count);
        self.bytes = self.bytes.saturating_add(t.bytes);
        self.unknown = self.unknown.saturating_add(t.unknown);
    }

    pub fn file(bytes: Option<u64>) -> Self {
        Self {
            count: 1,
            bytes: bytes.unwrap_or_default() as u128,
            unknown: bytes.is_none() as u64,
        }
    }

    pub fn label(self, units: Units) -> String {
        if self.unknown > 0 && self.bytes == 0 {
            return "容量不明 撃破！".into();
        }
        format!(
            "{}{} 撃破！",
            size(self.bytes, units),
            if self.unknown > 0 { " 以上" } else { "" }
        )
    }

    pub fn combo(self) -> Option<String> {
        if self.count < 2 {
            return None;
        }
        let s = self.count.to_string();
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() {
            if i > 0 && (s.len() - i).is_multiple_of(3) {
                out.push(',');
            }
            out.push(c);
        }
        Some(out + " COMBO!")
    }
}

pub fn size(bytes: u128, units: Units) -> String {
    let (base, names) = match units {
        Units::Si => (1000u128, ["B", "KB", "MB", "GB", "TB", "PB", "EB"]),
        Units::Iec => (1024, ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]),
    };
    let mut d = 1;
    let mut i = 0;
    while i < 6 && bytes / d >= base {
        d *= base;
        i += 1;
    }
    let mut n = bytes / d;
    let mut frac = (bytes % d * 100 + d / 2) / d;
    if frac == 100 {
        frac = 0;
        n += 1;
    }
    if n == base && i < 6 {
        n = 1;
        i += 1;
    }
    let suffix = if frac == 0 {
        String::new()
    } else {
        format!(".{frac:02}").trim_end_matches('0').to_owned()
    };
    format!("{n}{suffix} {}", names[i])
}

#[derive(Default)]
pub struct Combo {
    last: Option<Instant>,
    total: Total,
    operation: Option<Instant>,
}

impl Combo {
    pub fn push(
        &mut self,
        now: Instant,
        timeout: Duration,
        t: Total,
        operation: Option<Instant>,
    ) -> Total {
        if t.count == 0 {
            return t;
        }
        let continuing = operation.is_some() && operation == self.operation;
        if !continuing
            && self
                .last
                .is_none_or(|last| now.saturating_duration_since(last) >= timeout)
        {
            self.total = Total::default();
        }
        self.last = Some(now);
        self.operation = operation;
        self.total.add(t);
        self.total
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Default, Debug)]
pub struct Origin {
    pub at: Point,
    pub folder: bool,
    pub total: Total,
    pub icon: Option<Arc<Vec<u32>>>,
}

#[derive(Default, Debug)]
pub struct Batch {
    pub total: Total,
    pub origins: Vec<Origin>,
    pub operation: Option<Instant>,
}

impl Batch {
    pub fn append(&mut self, o: Origin) {
        self.total.add(o.total);
        // Subtree notifications and offscreen rows can share one real origin.
        if let Some(existing) = self
            .origins
            .iter_mut()
            .find(|a| a.at == o.at && a.folder == o.folder)
        {
            existing.total.add(o.total);
            return;
        }
        if self.origins.len() == 32 {
            self.origins.remove(0);
        }
        self.origins.push(o);
    }

    pub fn demo(count: u64, at: Point) -> Self {
        let bytes = match count {
            0 => 0,
            1 => 24_500_000,
            10 => 140_000_000,
            100 => 1_280_000_000,
            _ => 12_000_000_000,
        };
        let total = Total {
            count,
            bytes,
            unknown: 0,
        };
        Self {
            total,
            operation: None,
            origins: vec![Origin {
                at,
                total,
                folder: count != 1,
                icon: None,
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes() {
        for (n, s) in [
            (0, "0 B"),
            (42, "42 B"),
            (999, "999 B"),
            (1000, "1 KB"),
            (24500, "24.5 KB"),
            (999994, "999.99 KB"),
            (999995, "1 MB"),
            (24_500_000, "24.5 MB"),
            (1_280_000_000, "1.28 GB"),
            (1_304_500_000, "1.3 GB"),
            (1_000_000_000_000, "1 TB"),
            (u64::MAX as u128, "18.45 EB"),
            (u128::MAX, "340282366920938463463.37 EB"),
        ] {
            assert_eq!(size(n, Units::Si), s);
        }
        assert_eq!(size(1536, Units::Iec), "1.5 KiB");
    }

    #[test]
    fn labels() {
        let mut t = Total::file(None);
        assert_eq!(t.label(Units::Si), "容量不明 撃破！");
        assert!(t.combo().is_none());
        t.add(Total::file(Some(24500)));
        assert_eq!(t.label(Units::Si), "24.5 KB 以上 撃破！");
        t.count = 1_000_001;
        assert_eq!(t.combo().as_deref(), Some("1,000,001 COMBO!"));
        t.bytes = u128::MAX;
        t.count = u64::MAX;
        t.add(Total::file(Some(1)));
        assert_eq!(t.bytes, u128::MAX);
        assert_eq!(t.count, u64::MAX);
    }

    #[test]
    fn exact_timeout_and_empty() {
        let mut c = Combo::default();
        let now = Instant::now();
        let d = Duration::from_millis(2200);
        let mut hit = |ms, t| c.push(now + Duration::from_millis(ms), d, t, None);
        let one = Total::file(Some(1));
        assert_eq!(hit(0, one).count, 1);
        assert_eq!(hit(2199, one).count, 2);
        assert_eq!(hit(3300, Total::default()).count, 0);
        assert!(hit(4399, one).combo().is_none());
    }
}
