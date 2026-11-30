//! Writes the live HLS fixture the frontend's e2e tests play
//! (`sakiot-stage/e2e/live-hls`): two minutes of silence, recorded the way the
//! bot records and served the way `web-server` serves a recording in
//! progress.
//!
//! ```sh
//! cargo run -p sakiot-hls --example e2e_fixture -- sakiot-stage/e2e/live-hls
//! ```
//!
//! It writes:
//!
//! - `init.mp4`;
//! - `media.m4s`, every media segment in order, each one `moof` and `mdat`;
//! - `playlist.m3u8`, the full live playlist;
//! - `playlist-delta.m3u8`, its delta update (`_HLS_skip=YES`).

use std::error::Error;
use std::path::PathBuf;

use ogg::PacketWriteEndInfo::{EndPage, NormalPacket};
use sakiot_hls::{OggIndex, PACKET_SAMPLES, playlist};

/// Two minutes of 20 ms packets.
const PACKETS: u64 = 6_000;
/// The recorder closes a page every 25 packets.
const PAGE_PACKETS: u64 = 25;
/// A 20 ms stereo Opus frame of silence: CELT, fullband, one frame.
const SILENCE: [u8; 3] = [0xfc, 0xff, 0xfe];

/// The recording, still open: no end-of-stream page yet.
fn recording() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut writer = ogg::PacketWriter::new(Vec::new());
    let mut head = b"OpusHead\x01\x02\0\0".to_vec();
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    writer.write_packet(head, 1, EndPage, 0)?;
    writer.write_packet(b"OpusTags\x06\0\0\0sakiot\0\0\0\0".to_vec(), 1, EndPage, 0)?;
    for n in 1..=PACKETS {
        let end = if n % PAGE_PACKETS == 0 {
            EndPage
        } else {
            NormalPacket
        };
        writer.write_packet(SILENCE.to_vec(), 1, end, n * PACKET_SAMPLES)?;
    }
    Ok(writer.into_inner())
}

fn main() -> Result<(), Box<dyn Error>> {
    let out = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("usage: e2e_fixture <output directory>")?,
    );
    let ogg = recording()?;
    let mut index = OggIndex::new();
    index.update(ogg.as_slice())?;
    if let Some(fault) = index.fault() {
        return Err(format!("the recording does not index: {fault:?}").into());
    }

    let mut media = Vec::new();
    for k in 0..index.segment_count(false) {
        media.extend(index.media_segment(ogg.as_slice(), k, false)?);
    }
    std::fs::write(out.join("init.mp4"), index.init_segment()?)?;
    std::fs::write(out.join("media.m4s"), media)?;
    std::fs::write(out.join("playlist.m3u8"), playlist(&index, false, false))?;
    std::fs::write(
        out.join("playlist-delta.m3u8"),
        playlist(&index, false, true),
    )?;
    Ok(())
}
