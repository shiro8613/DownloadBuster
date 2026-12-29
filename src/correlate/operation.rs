use std::time::{Duration, Instant};

pub(super) const TAIL: Duration = Duration::from_millis(900);
const GAP: Duration = Duration::from_secs(12);
const DIALOG_FRESHNESS: Duration = Duration::from_secs(2);
const PULSE_DELAY: Duration = Duration::from_millis(650);

// Only explicit deletion text is evidence for a new directory probe.
// A generic progress dialog can hold the selection but cannot start a probe.
enum Phase {
    AwaitingDialog,
    Visible { deletion_seen: Option<Instant> },
    Draining { deletion_seen: Option<Instant> },
}

pub(super) struct Operation {
    pub group: Instant,
    until: Instant,
    last_hit: Option<Instant>,
    phase: Phase,
}

impl Operation {
    pub fn new(group: Instant, now: Instant) -> Self {
        Self {
            group,
            until: now + GAP,
            last_hit: None,
            phase: Phase::AwaitingDialog,
        }
    }

    pub fn pins(&self, group: Instant, now: Instant) -> bool {
        self.group == group && now < self.until
    }

    pub fn awaiting_dialog(&self) -> bool {
        matches!(self.phase, Phase::AwaitingDialog)
    }

    pub fn draining(&self) -> bool {
        matches!(self.phase, Phase::Draining { .. })
    }

    pub fn observe(&mut self, now: Instant, deleting: bool) {
        self.phase = Phase::Visible {
            deletion_seen: deleting.then_some(now),
        };
        self.until = now + GAP;
    }

    pub fn should_pulse(&self, now: Instant) -> bool {
        self.last_hit.map_or_else(
            || self.deletion_seen().is_some(),
            |hit| now.saturating_duration_since(hit) >= PULSE_DELAY,
        )
    }

    fn deletion_seen(&self) -> Option<Instant> {
        match self.phase {
            Phase::AwaitingDialog => None,
            Phase::Visible { deletion_seen } | Phase::Draining { deletion_seen } => deletion_seen,
        }
    }

    pub fn close(&mut self, now: Instant) {
        self.phase = Phase::Draining {
            deletion_seen: self.deletion_seen(),
        };
        self.until = now + TAIL;
    }

    pub fn allows_probe(&self, now: Instant, in_progress: bool) -> bool {
        self.deletion_seen().is_some_and(|seen| {
            in_progress || now.saturating_duration_since(seen) < DIALOG_FRESHNESS
        })
    }

    pub fn extend_drain(&mut self, now: Instant, window: Duration) {
        if self.draining() {
            self.until = self.until.max(now + window + Duration::from_millis(150));
        }
    }

    pub fn record_hit(&mut self, now: Instant) {
        self.last_hit = Some(now);
        if !self.draining() {
            self.until = now + GAP;
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        now >= self.until
    }

    pub fn summary(self) -> Option<Instant> {
        (self.draining() && self.last_hit.is_some()).then_some(self.group)
    }
}
