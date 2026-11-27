#![allow(missing_docs)]

use super::Interconnect;
use crate::driver::DecodeConfig;
use dashmap::{mapref::entry::Entry, DashMap, DashSet};
use serenity_voice_model::id::UserId;

pub enum UdpRxMessage {
    SetConfig(DecodeConfig),
    ReplaceInterconnect(Interconnect),
}

/// Which user sends on which SSRC. The WS task learns it from Speaking and
/// ClientDisconnect; the UDP receive task needs it to decrypt DAVE frames,
/// and drops every encrypted frame from an SSRC it cannot attribute.
///
/// A departure is not applied at once: the receive task retires it on its
/// next cleanup pass, so the jitter buffer can still decode the user's last
/// packets. Each pending departure names the SSRC the user held when they
/// left, and only that SSRC is retired. A user who rejoins and speaks before
/// the pass keeps the mapping of their new SSRC. Retiring by user id would
/// remove it, and the user's audio would be dropped for the rest of the call,
/// since Discord does not send Speaking for that SSRC again.
///
/// Every method that touches more than one map locks them in the same order
/// (`user_ssrc_map`, then `disconnected_users`, then `ssrc_user_map`), holding
/// the user's `user_ssrc_map` entry throughout, so a Speaking update and a
/// cleanup pass for the same user cannot interleave.
#[derive(Debug, Default)]
pub struct SsrcTracker {
    /// Departures awaiting the cleanup pass: each user with the SSRC they left.
    disconnected_users: DashSet<(UserId, u32)>,
    user_ssrc_map: DashMap<UserId, u32>,
    ssrc_user_map: DashMap<u32, UserId>,
}

impl SsrcTracker {
    /// The user sending on `ssrc`, if a Speaking update has named one.
    pub fn user_for_ssrc(&self, ssrc: u32) -> Option<UserId> {
        self.ssrc_user_map.get(&ssrc).map(|user| *user)
    }

    /// Records a Speaking update: `user` sends on `ssrc`.
    ///
    /// A departure still pending for this same SSRC is cancelled, since the
    /// user is evidently back on it. A departure for an older SSRC stays
    /// pending, and retiring it leaves this mapping alone.
    pub fn map_speaker(&self, user: UserId, ssrc: u32) {
        let mut current = self.user_ssrc_map.entry(user).or_insert(ssrc);
        self.disconnected_users.remove(&(user, ssrc));
        *current = ssrc;
        self.ssrc_user_map.insert(ssrc, user);
    }

    /// Records a ClientDisconnect: queues the SSRC `user` held for the
    /// cleanup pass. A user who never spoke has no SSRC to retire.
    pub fn mark_disconnected(&self, user: UserId) {
        if let Entry::Occupied(current) = self.user_ssrc_map.entry(user) {
            self.disconnected_users.insert((user, *current.get()));
        }
    }

    /// The next departure awaiting the cleanup pass. No lock is held once it
    /// returns, so the caller can go on to [`Self::retire_departure`].
    pub fn next_departure(&self) -> Option<(UserId, u32)> {
        self.disconnected_users.iter().next().map(|pair| *pair)
    }

    /// Retires a departure from [`Self::next_departure`]: forgets `ssrc` for
    /// `user`, unless the user has since moved to another SSRC or come back on
    /// this one. Returns whether the departure still applied, in which case
    /// the decoder state for `ssrc` should wind down.
    pub fn retire_departure(&self, user: UserId, ssrc: u32) -> bool {
        let current = self.user_ssrc_map.entry(user);
        if self.disconnected_users.remove(&(user, ssrc)).is_none() {
            return false;
        }
        // Still under the user's entry, so a Speaking update cannot re-map
        // `ssrc` in between and have that fresh mapping removed here.
        self.ssrc_user_map
            .remove_if(&ssrc, |_, owner| *owner == user);
        if let Entry::Occupied(current) = current {
            if *current.get() == ssrc {
                current.remove();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: UserId = UserId(1);
    const OTHER: UserId = UserId(2);

    /// Runs the receive task's cleanup pass, returning the SSRCs it retired.
    fn cleanup(tracker: &SsrcTracker) -> Vec<u32> {
        let mut retired = Vec::new();
        while let Some((user, ssrc)) = tracker.next_departure() {
            if tracker.retire_departure(user, ssrc) {
                retired.push(ssrc);
            }
        }
        retired.sort_unstable();
        retired
    }

    #[test]
    fn a_departure_forgets_the_ssrc_at_the_next_cleanup() {
        let tracker = SsrcTracker::default();
        tracker.map_speaker(USER, 100);
        tracker.mark_disconnected(USER);

        // Until the pass runs, in-flight packets can still be attributed.
        assert_eq!(tracker.user_for_ssrc(100), Some(USER));
        assert_eq!(cleanup(&tracker), vec![100]);
        assert_eq!(tracker.user_for_ssrc(100), None);
        assert!(tracker.user_ssrc_map.get(&USER).is_none());
    }

    #[test]
    fn rejoining_before_the_cleanup_keeps_the_new_ssrc() {
        let tracker = SsrcTracker::default();
        tracker.map_speaker(USER, 100);
        tracker.mark_disconnected(USER);
        tracker.map_speaker(USER, 200);

        assert_eq!(cleanup(&tracker), vec![100]);
        assert_eq!(tracker.user_for_ssrc(200), Some(USER));
        assert_eq!(tracker.user_for_ssrc(100), None);
        assert_eq!(tracker.user_ssrc_map.get(&USER).map(|s| *s), Some(200));
    }

    #[test]
    fn rejoining_on_the_same_ssrc_cancels_the_departure() {
        let tracker = SsrcTracker::default();
        tracker.map_speaker(USER, 100);
        tracker.mark_disconnected(USER);
        tracker.map_speaker(USER, 100);

        assert_eq!(cleanup(&tracker), Vec::<u32>::new());
        assert_eq!(tracker.user_for_ssrc(100), Some(USER));
    }

    #[test]
    fn several_quick_rejoins_retire_every_old_ssrc() {
        let tracker = SsrcTracker::default();
        tracker.map_speaker(USER, 100);
        tracker.mark_disconnected(USER);
        tracker.map_speaker(USER, 200);
        tracker.mark_disconnected(USER);
        tracker.map_speaker(USER, 300);

        assert_eq!(cleanup(&tracker), vec![100, 200]);
        assert_eq!(tracker.user_for_ssrc(300), Some(USER));
        assert_eq!(tracker.user_for_ssrc(100), None);
        assert_eq!(tracker.user_for_ssrc(200), None);
    }

    #[test]
    fn a_user_who_never_spoke_leaves_nothing_to_retire() {
        let tracker = SsrcTracker::default();
        tracker.mark_disconnected(USER);
        assert_eq!(tracker.next_departure(), None);
    }

    #[test]
    fn a_departure_never_forgets_an_ssrc_another_user_took_over() {
        let tracker = SsrcTracker::default();
        tracker.map_speaker(USER, 100);
        tracker.mark_disconnected(USER);
        tracker.map_speaker(OTHER, 100);

        assert_eq!(cleanup(&tracker), vec![100]);
        assert_eq!(tracker.user_for_ssrc(100), Some(OTHER));
    }
}
