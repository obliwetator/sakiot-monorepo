//! The crate's output against ffmpeg's HLS muxer for the same Ogg file.
//!
//! `fixtures/tone.ogg` is 5.3 s of a stereo tone from libopus; the other
//! fixtures are what `web-server`'s ffmpeg live pipeline, which this crate
//! replaced, wrote for it (see `fixtures/README.md`). Byte equality, less
//! ffmpeg's `udta`, `styp` and `sidx`, means players get exactly what they got
//! from ffmpeg.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::PathBuf;

use sakiot_hls::{OggIndex, playlist};

fn fixture(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The top-level boxes of `bytes`, as (type, whole box).
fn boxes(bytes: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut found = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        let size = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        found.push((
            bytes[offset + 4..offset + 8].try_into().unwrap(),
            &bytes[offset..offset + size],
        ));
        offset += size;
    }
    found
}

/// ffmpeg's init segment without the `udta` box in its `moov`.
fn ffmpeg_init() -> Vec<u8> {
    let init = fixture("init.mp4");
    let mut out = Vec::new();
    for (kind, bytes) in boxes(&init) {
        if &kind != b"moov" {
            out.extend_from_slice(bytes);
            continue;
        }
        let children: Vec<u8> = boxes(&bytes[8..])
            .into_iter()
            .filter(|(child, _)| child != b"udta")
            .flat_map(|(_, child)| child.to_vec())
            .collect();
        out.extend_from_slice(&(children.len() as u32 + 8).to_be_bytes());
        out.extend_from_slice(b"moov");
        out.extend_from_slice(&children);
    }
    out
}

/// ffmpeg's media segment `k` without its `styp` and `sidx`.
fn ffmpeg_segment(k: u64) -> Vec<u8> {
    let segment = fixture(&format!("seg_{k:05}.m4s"));
    boxes(&segment)
        .into_iter()
        .filter(|(kind, _)| kind != b"styp" && kind != b"sidx")
        .flat_map(|(_, bytes)| bytes.to_vec())
        .collect()
}

fn tone_index() -> (Vec<u8>, OggIndex) {
    let ogg = fixture("tone.ogg");
    let mut index = OggIndex::new();
    index.update(ogg.as_slice()).unwrap();
    assert_eq!(index.fault(), None);
    assert!(index.ended());
    (ogg, index)
}

#[test]
fn the_init_segment_matches_ffmpegs() {
    let (_, index) = tone_index();
    assert_eq!(index.init_segment().unwrap(), ffmpeg_init());
}

#[test]
fn media_segments_match_ffmpegs() {
    let (ogg, index) = tone_index();
    assert_eq!(index.segment_count(true), 3);
    for k in 0..3 {
        let ours = index.media_segment(ogg.as_slice(), k, true).unwrap();
        assert!(
            ours == ffmpeg_segment(k),
            "segment {k} differs from ffmpeg's"
        );
    }
}

#[test]
fn segment_durations_match_ffmpegs_playlist() {
    let (_, index) = tone_index();
    let durations = |text: &str| -> Vec<String> {
        text.lines()
            .filter_map(|line| line.strip_prefix("#EXTINF:"))
            .map(str::to_owned)
            .collect()
    };
    let ffmpeg = String::from_utf8(fixture("playlist.m3u8")).unwrap();
    assert_eq!(
        durations(&playlist(&index, true, false)),
        durations(&ffmpeg)
    );
}

/// Decodes `input` to 16-bit PCM with ffmpeg.
fn decode(input: &std::path::Path) -> Vec<u8> {
    let output = std::process::Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-f", "s16le", "-"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

/// Decoding the init segment and every media segment, concatenated, gives
/// the same audio as decoding the recording itself.
///
/// It needs a recording the bot wrote, in `SAKIOT_HLS_PARITY_OGG`;
/// recordings are never committed. The bot writes no pre-skip and never trims
/// its last packet. A file with either, such as `tone.ogg` from libopus,
/// decodes longer from MP4 than from Ogg, because ffmpeg's MP4 demuxer keeps
/// the samples its Ogg demuxer drops. ffmpeg's own HLS output of `tone.ogg`
/// is 648 samples longer too, so that difference says nothing about this
/// crate.
#[test]
#[ignore = "needs ffmpeg and a bot recording in SAKIOT_HLS_PARITY_OGG"]
fn decodes_like_the_recording() {
    let path = PathBuf::from(
        std::env::var_os("SAKIOT_HLS_PARITY_OGG")
            .unwrap_or_else(|| panic!("set SAKIOT_HLS_PARITY_OGG to a recording")),
    );
    let file = std::fs::File::open(&path).unwrap();
    let mut index = OggIndex::new();
    index.update(&file).unwrap();
    assert_eq!(index.fault(), None);
    assert_eq!(index.head().unwrap().pre_skip, 0, "not a bot recording");

    let stream = tempfile::Builder::new().suffix(".mp4").tempfile().unwrap();
    let mut bytes = index.init_segment().unwrap();
    for k in 0..index.segment_count(true) {
        bytes.extend(index.media_segment(&file, k, true).unwrap());
    }
    std::fs::write(stream.path(), &bytes).unwrap();

    let ours = decode(stream.path());
    let reference = decode(&path);
    assert_eq!(ours.len(), reference.len(), "decoded lengths differ");
    assert!(ours == reference, "decoded audio differs");
}
