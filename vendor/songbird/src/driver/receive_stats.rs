//! Sakiot patch (vendor/README.md). Fixed process-wide counters only.
//! The receiver retains no packet contents or speaker IDs for diagnostics.

use std::sync::atomic::{AtomicU64, Ordering};

/// Receive pipeline observations across all voice connections in this process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ReceiveEvent {
    /// RTP packets at ingress, before DAVE or playout.
    Received,
    /// Sequence numbers skipped on arrival. Reordering can fill these later.
    IngressGap,
    /// Packets at or behind the highest sequence already observed.
    ReorderedOrDuplicate,
    /// Packets delivered to VoiceTick after playout and optional decoding.
    Delivered,
    /// Empty slots encountered during normal playout.
    Missed,
    /// Sequence positions bypassed when playout resynchronised.
    ResetSkipped,
    /// Packets discarded because playout had advanced past their slot.
    Late,
    /// Nonempty buffer refills which delayed playout after a drain.
    Refill,
    /// Ticks spent waiting for more packets during those refills.
    RefillTick,
}

static COUNTS: [AtomicU64; ReceiveEvent::ALL.len()] =
    [const { AtomicU64::new(0) }; ReceiveEvent::ALL.len()];

impl ReceiveEvent {
    /// All event kinds and their stable metric label values.
    pub const ALL: [(Self, &'static str); 9] = [
        (Self::Received, "received"),
        (Self::IngressGap, "ingress_gap"),
        (Self::ReorderedOrDuplicate, "reordered_or_duplicate"),
        (Self::Delivered, "delivered"),
        (Self::Missed, "missed"),
        (Self::ResetSkipped, "reset_skipped"),
        (Self::Late, "late"),
        (Self::Refill, "refill"),
        (Self::RefillTick, "refill_tick"),
    ];

    /// Cumulative count since process startup.
    #[must_use]
    pub fn count(self) -> u64 {
        COUNTS[self as usize].load(Ordering::Relaxed)
    }

    pub(crate) fn add(self, amount: u64) {
        COUNTS[self as usize].fetch_add(amount, Ordering::Relaxed);
    }
}
