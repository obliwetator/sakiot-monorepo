//! HLS for an Ogg/Opus recording, including one that is still being written.
//!
//! The recorder writes each speaker's audio as Ogg/Opus, one 20 ms
//! (960-sample) packet at a time, and flushes every page as it completes. This
//! crate serves such a file as HLS without decoding or re-encoding it:
//!
//! - an [`OggIndex`] reads only the page headers and grows with the file;
//! - [`playlist`] lists the 2 s segments the index covers;
//! - [`OggIndex::init_segment`] and [`OggIndex::media_segment`] build the fMP4
//!   initialization segment and each media segment, copying the Opus packets
//!   out of the file unchanged.
//!
//! A segment depends only on pages, which never change once written, so it is
//! the same bytes every time it is built and can be cached as immutable.
//!
//! The boxes match what ffmpeg's HLS muxer writes for the same input
//! (`tests/ffmpeg_golden.rs`), less the parts players do not need.

use std::io;

mod fmp4;
mod index;
mod page;
mod playlist;

pub use index::{Fault, OggIndex, OpusHead, SegmentError};
pub use page::page_checksum;
pub use playlist::{MediaName, playlist};

/// Opus timestamps count samples at 48 kHz, whatever the input rate was.
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples in one packet: 20 ms, one Discord voice frame.
pub const PACKET_SAMPLES: u64 = 960;
/// Packets in one media segment.
pub const SEGMENT_PACKETS: u64 = 100;
/// Samples in one full media segment: 2 s.
pub const SEGMENT_SAMPLES: u64 = PACKET_SAMPLES * SEGMENT_PACKETS;
/// The playlist's target duration: every segment is at most this long.
pub const TARGET_DURATION_SECONDS: u64 = 2;
/// How much of a live playlist's end a delta update still lists in full. The
/// HLS spec requires at least six target durations.
pub const CAN_SKIP_UNTIL_SECONDS: u64 = 24;

/// Random-access reads from a source that may grow between calls, as a file
/// the recorder is still writing does.
pub trait ReadAt {
    /// Bytes in the source now.
    fn size(&self) -> io::Result<u64>;
    /// Fills `buf` from `offset`, failing if the source ends first.
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;
}

impl ReadAt for [u8] {
    fn size(&self) -> io::Result<u64> {
        u64::try_from(self.len()).map_err(io::Error::other)
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let start = usize::try_from(offset).map_err(io::Error::other)?;
        let bytes = start
            .checked_add(buf.len())
            .and_then(|end| self.get(start..end))
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        buf.copy_from_slice(bytes);
        Ok(())
    }
}

#[cfg(unix)]
impl ReadAt for std::fs::File {
    fn size(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }

    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(self, buf, offset)
    }
}
