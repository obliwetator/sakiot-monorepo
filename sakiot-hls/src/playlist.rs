//! The media playlist (RFC 8216bis) for an [`OggIndex`], and the names of the
//! files it lists.

use std::fmt::Write;

use crate::{CAN_SKIP_UNTIL_SECONDS, OggIndex, SAMPLE_RATE, TARGET_DURATION_SECONDS};

/// The files a playlist refers to, by the names it gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaName {
    /// `init.mp4`.
    Init,
    /// `seg_{k}.m4s`.
    Segment(u64),
}

impl MediaName {
    /// Recognizes `init.mp4` and `seg_{k}.m4s`, `k` in decimal digits only.
    pub fn parse(name: &str) -> Option<Self> {
        if name == "init.mp4" {
            return Some(Self::Init);
        }
        let digits = name.strip_prefix("seg_")?.strip_suffix(".m4s")?;
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok().map(Self::Segment)
    }
}

impl std::fmt::Display for MediaName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Init => f.write_str("init.mp4"),
            Self::Segment(k) => write!(f, "seg_{k}.m4s"),
        }
    }
}

/// The playlist for `index`.
///
/// - While the recording grows it is a live EVENT playlist of the full
///   segments so far, which offers delta updates. With `delta` (the client
///   sent `_HLS_skip=YES`), the segments older than the last
///   [`CAN_SKIP_UNTIL_SECONDS`] are replaced by `EXT-X-SKIP`.
/// - Once `complete` (or once the index has read the last page), it lists
///   every segment and ends with `EXT-X-ENDLIST`.
pub fn playlist(index: &OggIndex, complete: bool, delta: bool) -> String {
    let complete = complete || index.ended();
    let count = index.segment_count(complete);
    let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:9\n");
    // Writing to a `String` cannot fail.
    let _ = writeln!(text, "#EXT-X-TARGETDURATION:{TARGET_DURATION_SECONDS}");
    text.push_str(
        "#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-INDEPENDENT-SEGMENTS\n",
    );
    if !complete {
        let _ = writeln!(
            text,
            "#EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL={CAN_SKIP_UNTIL_SECONDS}"
        );
    }
    let _ = writeln!(text, "#EXT-X-MAP:URI=\"{}\"", MediaName::Init);
    let kept = CAN_SKIP_UNTIL_SECONDS / TARGET_DURATION_SECONDS;
    let skipped = if delta && !complete {
        count.saturating_sub(kept)
    } else {
        0
    };
    if skipped > 0 {
        let _ = writeln!(text, "#EXT-X-SKIP:SKIPPED-SEGMENTS={skipped}");
    }
    for k in skipped..count {
        let _ = writeln!(
            text,
            "#EXTINF:{},\n{}",
            seconds(index.segment_samples(k)),
            MediaName::Segment(k)
        );
    }
    if complete {
        text.push_str("#EXT-X-ENDLIST\n");
    }
    text
}

/// `samples` at 48 kHz in seconds, to the microsecond, as ffmpeg writes
/// segment durations.
fn seconds(samples: u64) -> String {
    let micros = samples * 1_000_000 / u64::from(SAMPLE_RATE);
    format!("{}.{:06}", micros / 1_000_000, micros % 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::tests::{Ending, packets, recording};

    fn index_of(count: usize, ending: Ending) -> OggIndex {
        let file = recording(&packets(std::iter::repeat_n(30, count)), ending);
        let mut index = OggIndex::new();
        index.update(file.as_slice()).unwrap();
        index
    }

    #[test]
    fn a_live_playlist_lists_full_segments_and_offers_delta_updates() {
        let index = index_of(250, Ending::Open);
        assert_eq!(
            playlist(&index, false, false),
            "#EXTM3U\n\
             #EXT-X-VERSION:9\n\
             #EXT-X-TARGETDURATION:2\n\
             #EXT-X-MEDIA-SEQUENCE:0\n\
             #EXT-X-PLAYLIST-TYPE:EVENT\n\
             #EXT-X-INDEPENDENT-SEGMENTS\n\
             #EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=24\n\
             #EXT-X-MAP:URI=\"init.mp4\"\n\
             #EXTINF:2.000000,\nseg_0.m4s\n\
             #EXTINF:2.000000,\nseg_1.m4s\n"
        );
    }

    #[test]
    fn a_complete_playlist_ends_with_the_short_segment() {
        let index = index_of(250, Ending::Open);
        let text = playlist(&index, true, true);
        assert!(text.ends_with("#EXTINF:1.000000,\nseg_2.m4s\n#EXT-X-ENDLIST\n"));
        assert!(!text.contains("SERVER-CONTROL"));
        assert!(
            !text.contains("EXT-X-SKIP"),
            "a complete playlist is never a delta"
        );
        // The recorder's last page completes it on its own.
        assert_eq!(
            playlist(&index_of(250, Ending::Finished), false, false),
            text
        );
    }

    #[test]
    fn a_delta_update_skips_all_but_the_last_24_seconds() {
        let index = index_of(1_500, Ending::Open);
        let text = playlist(&index, false, true);
        assert!(text.contains("#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-SKIP:SKIPPED-SEGMENTS=3\n#EXTINF:2.000000,\nseg_3.m4s\n"));
        assert_eq!(text.matches("#EXTINF").count(), 12);
        // Too short to skip anything.
        assert!(!playlist(&index_of(500, Ending::Open), false, true).contains("EXT-X-SKIP"));
    }

    #[test]
    fn before_the_first_segment_the_playlist_is_live_and_empty() {
        let text = playlist(&index_of(40, Ending::Open), false, false);
        assert!(text.contains("CAN-SKIP-UNTIL"));
        assert!(!text.contains("#EXTINF"));
        assert!(!text.contains("ENDLIST"));
    }

    #[test]
    fn media_names_round_trip_and_reject_anything_else() {
        assert_eq!(MediaName::parse("init.mp4"), Some(MediaName::Init));
        assert_eq!(MediaName::parse("seg_42.m4s"), Some(MediaName::Segment(42)));
        // ffmpeg's zero-padded names still parse.
        assert_eq!(
            MediaName::parse("seg_00007.m4s"),
            Some(MediaName::Segment(7))
        );
        for name in [
            "seg_.m4s",
            "seg_+1.m4s",
            "seg_-1.m4s",
            "seg_1.mp4",
            "../seg_1.m4s",
            "seg_99999999999999999999.m4s",
        ] {
            assert_eq!(MediaName::parse(name), None, "{name}");
        }
        assert_eq!(MediaName::Segment(9).to_string(), "seg_9.m4s");
    }

    #[test]
    fn durations_are_exact_to_the_microsecond() {
        assert_eq!(seconds(96_000), "2.000000");
        assert_eq!(seconds(62_712), "1.306500");
        assert_eq!(seconds(960), "0.020000");
    }
}
