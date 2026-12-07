//! Sakiot patch (vendor/README.md): counts of the DAVE-encrypted voice packets
//! the receiver drops before decoding, across every driver in the process.
//!
//! Upstream drops them silently, so audio lost this way looked like a user
//! who stopped talking. A few are normal while a user joins or the DAVE
//! session changes; a steady stream means a speaker is being lost.

use std::sync::atomic::{AtomicU64, Ordering};

/// Why a received DAVE-encrypted packet was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DaveDropReason {
    /// No user is known for the packet's SSRC, so it cannot be decrypted.
    UnmappedSsrc,
    /// DAVE is negotiated, but its session is missing or not ready.
    SessionNotReady,
    /// The session has no decryption key for the user yet.
    NoDecryptor,
    /// Decryption failed for any other reason.
    DecryptFailed,
}

static DROPPED: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

impl DaveDropReason {
    /// Every reason, for exporting the counts.
    pub const ALL: [Self; 4] = [
        Self::UnmappedSsrc,
        Self::SessionNotReady,
        Self::NoDecryptor,
        Self::DecryptFailed,
    ];

    /// A short name for a metric label.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnmappedSsrc => "unmapped_ssrc",
            Self::SessionNotReady => "session_not_ready",
            Self::NoDecryptor => "no_decryptor",
            Self::DecryptFailed => "decrypt_failed",
        }
    }

    /// Packets dropped for this reason since the process started.
    #[must_use]
    pub fn count(self) -> u64 {
        DROPPED[self as usize].load(Ordering::Relaxed)
    }

    pub(crate) fn record(self) {
        DROPPED[self as usize].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_reason_counts_on_its_own() {
        // Nothing else in the unit tests drops a DAVE packet, so the counts
        // change only here.
        for reason in DaveDropReason::ALL {
            let before = DaveDropReason::ALL.map(DaveDropReason::count);
            reason.record();
            let after = DaveDropReason::ALL.map(DaveDropReason::count);
            for (i, other) in DaveDropReason::ALL.into_iter().enumerate() {
                let expected = before[i] + u64::from(other == reason);
                assert_eq!(
                    after[i],
                    expected,
                    "{} after recording {}",
                    other.as_str(),
                    reason.as_str()
                );
            }
        }
    }
}
