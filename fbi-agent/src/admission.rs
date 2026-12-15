//! Admission is separate from ownership. A drainer still serves leased calls.
use std::time::Duration;
use tokio::time::Instant;

pub const WARMUP: Duration = Duration::from_secs(120);
const FRESH: Duration = Duration::from_secs(25);

#[derive(Debug, Default)]
pub struct Admission {
    pub gateway: bool,
    pub cache: bool,
    pub grpc: bool,
    pub leader: bool,
    pub activated: bool,
    pub epoch: u64,
    last_check: Option<Instant>,
    since: Option<Instant>,
    open: bool,
}

impl Admission {
    pub fn reset(&mut self) {
        self.open = false;
        self.since = None;
        self.leader = false;
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub fn ready(&self, now: Instant) -> bool {
        self.open
            && self
                .last_check
                .is_some_and(|last| now.duration_since(last) < FRESH)
    }

    // A failed database lookup never gets here. A long stall invalidates the
    // entire continuous interval, even when the next query succeeds.
    pub fn check(&mut self, now: Instant, incumbent: bool, media: bool) -> bool {
        if self
            .last_check
            .is_some_and(|last| now.duration_since(last) >= FRESH)
        {
            self.reset();
        }
        self.last_check = Some(now);
        if !(self.gateway && self.cache && self.grpc && media) {
            self.reset();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        self.activated || !incumbent || now.duration_since(since) >= WARMUP
    }

    pub fn committed(&mut self, epoch: u64, eligible: bool, leader: bool) -> bool {
        if self.epoch != epoch {
            return false;
        }
        let changed = eligible && (!self.open || leader && !self.leader);
        self.open = eligible;
        self.activated |= eligible;
        self.leader = eligible && leader;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> Admission {
        Admission {
            gateway: true,
            cache: true,
            grpc: true,
            ..Default::default()
        }
    }

    #[test]
    fn cold_start_needs_every_check_and_a_committed_heartbeat() {
        let mut a = connected();
        let now = Instant::now();
        a.cache = false;
        assert!(!a.check(now, false, true));
        a.cache = true;
        assert!(!a.check(now, false, false));
        assert!(a.check(now, false, true));
        assert!(!a.ready(now));
        a.committed(a.epoch, true, true);
        assert!(a.ready(now));
        assert!(!a.ready(now + FRESH));
    }

    #[test]
    fn disconnect_at_119_resets_the_full_interval_and_fences_pending_commit() {
        let mut a = connected();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        for s in 0..120 {
            assert!(!a.check(at(s), true, true));
        }
        a.reset();
        for s in 120..240 {
            assert!(!a.check(at(s), true, true));
        }
        assert!(a.check(at(240), true, true));
        let epoch = a.epoch;
        a.reset();
        assert!(!a.committed(epoch, true, true));
        assert!(!a.ready(at(240)));
        assert!(!a.check(at(241), true, true));
        assert!(!a.check(at(400), true, true));
        assert!(a.check(at(401), false, true));
    }
}
