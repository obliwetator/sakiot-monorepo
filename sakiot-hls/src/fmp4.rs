//! Fragmented MP4 (ISO/IEC 14496-12) carrying Opus, as "Encapsulation of
//! Opus in ISO Base Media File Format" lays it out: one track, a 48 kHz
//! timescale, and one sample per Opus packet.
//!
//! The boxes and their field values are the ones ffmpeg's HLS muxer writes,
//! less its `udta` metadata and its per-segment `styp` and `sidx`, which hls.js
//! and Safari do not need.

use crate::{OpusHead, PACKET_SAMPLES, SAMPLE_RATE};

/// A box would not fit its 32-bit size field.
#[derive(Debug)]
pub(crate) struct TooLarge;

/// A box: its size, its type, then `body`.
fn boxed(kind: &[u8; 4], body: &[u8]) -> Result<Vec<u8>, TooLarge> {
    let size = u32::try_from(body.len() + 8).map_err(|_| TooLarge)?;
    let mut bytes = Vec::with_capacity(body.len() + 8);
    bytes.extend_from_slice(&size.to_be_bytes());
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(body);
    Ok(bytes)
}

/// A full box: a box whose body starts with a version and 24 bits of flags.
fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Result<Vec<u8>, TooLarge> {
    let mut bytes = Vec::with_capacity(body.len() + 4);
    bytes.push(version);
    bytes.extend_from_slice(&flags.to_be_bytes()[1..]);
    bytes.extend_from_slice(body);
    boxed(kind, &bytes)
}

/// The identity transform every `mvhd` and `tkhd` carries.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn be32(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

/// The initialization segment: `ftyp` and a `moov` for one Opus track whose
/// samples all arrive in fragments.
pub(crate) fn init_segment(head: &OpusHead) -> Result<Vec<u8>, TooLarge> {
    let ftyp = boxed(
        b"ftyp",
        &[b"iso5".as_slice(), &512_u32.to_be_bytes(), b"iso5iso6mp41"].concat(),
    )?;

    let mvhd = full(
        b"mvhd",
        0,
        0,
        &[
            // Creation and modification time, timescale (ms), duration.
            be32(&[0, 0, 1_000, 0]),
            // Rate 1.0, volume 1.0, then reserved.
            be32(&[0x0001_0000]),
            vec![0x01, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            be32(&MATRIX),
            vec![0; 24],
            // Next track ID.
            be32(&[2]),
        ]
        .concat(),
    )?;

    // Flags: enabled, in movie.
    let tkhd = full(
        b"tkhd",
        0,
        3,
        &[
            // Creation and modification time, track ID, reserved, duration.
            be32(&[0, 0, 1, 0, 0]),
            vec![0; 8],
            // Layer 0, alternate group 1, volume 1.0, reserved.
            vec![0, 0, 0, 1, 0x01, 0x00, 0, 0],
            be32(&MATRIX),
            // Width, height.
            be32(&[0, 0]),
        ]
        .concat(),
    )?;

    // One edit, covering the whole track from its start at normal rate.
    let elst = full(b"elst", 0, 0, &be32(&[1, 0, 0, 0x0001_0000]))?;
    let edts = boxed(b"edts", &elst)?;

    let mdhd = full(
        b"mdhd",
        0,
        0,
        &[
            be32(&[0, 0, SAMPLE_RATE, 0]),
            // Language "und", pre-defined.
            vec![0x55, 0xc4, 0, 0],
        ]
        .concat(),
    )?;
    let hdlr = full(
        b"hdlr",
        0,
        0,
        &[
            be32(&[0]).as_slice(),
            b"soun",
            &be32(&[0, 0, 0]),
            b"SoundHandler\0",
        ]
        .concat(),
    )?;

    let smhd = full(b"smhd", 0, 0, &[0, 0, 0, 0])?;
    // One data reference: this file (flag 1).
    let url = full(b"url ", 0, 1, &[])?;
    let dref = full(b"dref", 0, 0, &[be32(&[1]), url].concat())?;
    let dinf = boxed(b"dinf", &dref)?;

    let dops = boxed(
        b"dOps",
        &[
            // Version, output channel count.
            vec![0, head.channels],
            head.pre_skip.to_be_bytes().to_vec(),
            head.input_sample_rate.to_be_bytes().to_vec(),
            head.output_gain.to_be_bytes().to_vec(),
            // Channel mapping family 0: mono or stereo, no mapping table.
            vec![0],
        ]
        .concat(),
    )?;
    let opus = boxed(
        b"Opus",
        &[
            // Reserved, data reference index 1.
            vec![0, 0, 0, 0, 0, 0, 0, 1],
            // Version, revision, vendor.
            vec![0; 8],
            // Channel count, sample size 16, pre-defined, reserved.
            vec![0, head.channels, 0, 16, 0, 0, 0, 0],
            // Sample rate in 16.16 fixed point.
            be32(&[SAMPLE_RATE << 16]),
            dops,
        ]
        .concat(),
    )?;
    let stsd = full(b"stsd", 0, 0, &[be32(&[1]), opus].concat())?;
    // Empty sample tables: every sample is in a fragment.
    let stts = full(b"stts", 0, 0, &be32(&[0]))?;
    let stsc = full(b"stsc", 0, 0, &be32(&[0]))?;
    let stsz = full(b"stsz", 0, 0, &be32(&[0, 0]))?;
    let stco = full(b"stco", 0, 0, &be32(&[0]))?;
    let stbl = boxed(b"stbl", &[stsd, stts, stsc, stsz, stco].concat())?;

    let minf = boxed(b"minf", &[smhd, dinf, stbl].concat())?;
    let mdia = boxed(b"mdia", &[mdhd, hdlr, minf].concat())?;
    let trak = boxed(b"trak", &[tkhd, edts, mdia].concat())?;

    // Track 1, sample description 1, no other defaults.
    let trex = full(b"trex", 0, 0, &be32(&[1, 1, 0, 0, 0]))?;
    let mvex = boxed(b"mvex", &trex)?;

    let moov = boxed(b"moov", &[mvhd, trak, mvex].concat())?;
    Ok([ftyp, moov].concat())
}

/// `tfhd` flags: no base offset (data offsets count from the `moof`), and
/// default duration, size and flags.
const TFHD_FLAGS: u32 = 0x02_0038;
/// `trun` flags: a data offset and each sample's size, and each sample's
/// duration when they are not all the default.
const TRUN_DATA_OFFSET: u32 = 0x00_0001;
const TRUN_DURATIONS: u32 = 0x00_0100;
const TRUN_SIZES: u32 = 0x00_0200;
/// Default sample flags: every Opus packet decodes on its own.
const SAMPLE_DEPENDS_ON_NOTHING: u32 = 0x0200_0000;

/// One media segment: a `moof` describing `packets`, then an `mdat` holding
/// them. `base_time` is the decode time of the first packet in samples;
/// `durations` are each packet's.
pub(crate) fn media_segment(
    sequence: u32,
    base_time: u64,
    packets: &[&[u8]],
    durations: &[u32],
) -> Result<Vec<u8>, TooLarge> {
    let sizes = packets
        .iter()
        .map(|packet| u32::try_from(packet.len()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| TooLarge)?;
    let first_size = sizes.first().copied().unwrap_or_default();
    let all_default = durations
        .iter()
        .all(|&duration| u64::from(duration) == PACKET_SAMPLES);
    let count = u32::try_from(packets.len()).map_err(|_| TooLarge)?;

    let moof = |data_offset: u32| -> Result<Vec<u8>, TooLarge> {
        let mfhd = full(b"mfhd", 0, 0, &be32(&[sequence]))?;
        let tfhd = full(
            b"tfhd",
            0,
            TFHD_FLAGS,
            &be32(&[
                1,
                PACKET_SAMPLES as u32,
                first_size,
                SAMPLE_DEPENDS_ON_NOTHING,
            ]),
        )?;
        let tfdt = full(b"tfdt", 1, 0, &base_time.to_be_bytes())?;
        let mut run = be32(&[count, data_offset]);
        for (&size, &duration) in sizes.iter().zip(durations) {
            if !all_default {
                run.extend_from_slice(&duration.to_be_bytes());
            }
            run.extend_from_slice(&size.to_be_bytes());
        }
        let flags = TRUN_DATA_OFFSET | TRUN_SIZES | if all_default { 0 } else { TRUN_DURATIONS };
        let trun = full(b"trun", 0, flags, &run)?;
        let traf = boxed(b"traf", &[tfhd, tfdt, trun].concat())?;
        boxed(b"moof", &[mfhd, traf].concat())
    };
    // The data offset counts from the start of the `moof` to the first
    // packet, past the `mdat` header; the `moof`'s size does not depend on it.
    let moof_len = moof(0)?.len();
    let data_offset = u32::try_from(moof_len + 8).map_err(|_| TooLarge)?;
    let mdat = boxed(b"mdat", &packets.concat())?;
    Ok([moof(data_offset)?, mdat].concat())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The boxes at the top level of `bytes`, as (type, whole box).
    pub(crate) fn top_level(bytes: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut boxes = Vec::new();
        let mut offset = 0;
        while offset < bytes.len() {
            let size = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
            let kind = bytes[offset + 4..offset + 8].try_into().unwrap();
            boxes.push((kind, &bytes[offset..offset + size]));
            offset += size;
        }
        boxes
    }

    /// The child boxes of a container box.
    fn children(container: &[u8]) -> Vec<([u8; 4], &[u8])> {
        top_level(&container[8..])
    }

    fn child<'a>(container: &'a [u8], kind: &[u8; 4]) -> &'a [u8] {
        children(container)
            .into_iter()
            .find(|(found, _)| found == kind)
            .map(|(_, bytes)| bytes)
            .unwrap_or_else(|| panic!("no {} box", String::from_utf8_lossy(kind)))
    }

    /// A media segment's sample sizes and durations, and its `mdat` payload,
    /// checked for a data offset that points at that payload.
    pub(crate) fn parse_fragment(segment: &[u8]) -> (Vec<u32>, Vec<u32>, Vec<u8>) {
        let boxes = top_level(segment);
        let (moof_kind, moof) = boxes[0];
        let (mdat_kind, mdat) = boxes[1];
        assert_eq!(&moof_kind, b"moof");
        assert_eq!(&mdat_kind, b"mdat");
        let traf = child(moof, b"traf");
        let tfhd = child(traf, b"tfhd");
        let default_duration = u32::from_be_bytes(tfhd[16..20].try_into().unwrap());
        let trun = child(traf, b"trun");
        let flags = u32::from_be_bytes(trun[8..12].try_into().unwrap()) & 0x00ff_ffff;
        let count = u32::from_be_bytes(trun[12..16].try_into().unwrap()) as usize;
        let data_offset = u32::from_be_bytes(trun[16..20].try_into().unwrap()) as usize;
        assert_eq!(
            data_offset,
            moof.len() + 8,
            "data offset points past the mdat header"
        );
        let with_durations = flags & TRUN_DURATIONS != 0;
        let stride = if with_durations { 8 } else { 4 };
        let mut sizes = Vec::new();
        let mut durations = Vec::new();
        for sample in 0..count {
            let at = 20 + sample * stride;
            let word = |offset: usize| {
                u32::from_be_bytes(trun[at + offset..at + offset + 4].try_into().unwrap())
            };
            if with_durations {
                durations.push(word(0));
                sizes.push(word(4));
            } else {
                durations.push(default_duration);
                sizes.push(word(0));
            }
        }
        (sizes, durations, mdat[8..].to_vec())
    }

    fn head() -> OpusHead {
        OpusHead {
            channels: 2,
            pre_skip: 312,
            input_sample_rate: 48_000,
            output_gain: 0,
        }
    }

    #[test]
    fn the_init_segment_describes_one_opus_track() {
        let init = init_segment(&head()).unwrap();
        let boxes = top_level(&init);
        let kinds: Vec<_> = boxes.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, [*b"ftyp", *b"moov"]);
        let moov = boxes[1].1;
        let trak = child(moov, b"trak");
        let mdia = child(trak, b"mdia");
        let mdhd = child(mdia, b"mdhd");
        assert_eq!(u32::from_be_bytes(mdhd[20..24].try_into().unwrap()), 48_000);
        let stsd = child(child(child(mdia, b"minf"), b"stbl"), b"stsd");
        let opus = &stsd[16..];
        assert_eq!(&opus[4..8], b"Opus");
        let dops = &opus[36..];
        assert_eq!(&dops[4..8], b"dOps");
        // Version 0, two channels, pre-skip 312 and 48 kHz, big-endian.
        assert_eq!(&dops[8..19], &[0, 2, 0x01, 0x38, 0, 0, 0xbb, 0x80, 0, 0, 0]);
    }

    #[test]
    fn a_media_segment_carries_its_packets_after_the_moof() {
        let packets: [&[u8]; 3] = [b"abc", b"de", b"fghij"];
        let segment = media_segment(4, 3 * 96_000, &packets, &[960, 960, 960]).unwrap();
        let (sizes, durations, payload) = parse_fragment(&segment);
        assert_eq!(sizes, [3, 2, 5]);
        assert_eq!(durations, [960, 960, 960]);
        assert_eq!(payload, b"abcdefghij");
        let moof = top_level(&segment)[0].1;
        let mfhd = child(moof, b"mfhd");
        assert_eq!(u32::from_be_bytes(mfhd[12..16].try_into().unwrap()), 4);
        let tfdt = child(child(moof, b"traf"), b"tfdt");
        assert_eq!(tfdt[8], 1, "64-bit decode time");
        assert_eq!(
            u64::from_be_bytes(tfdt[12..20].try_into().unwrap()),
            3 * 96_000
        );
    }

    #[test]
    fn a_short_packet_gets_its_own_duration() {
        let packets: [&[u8]; 2] = [b"a", b"b"];
        let segment = media_segment(1, 0, &packets, &[960, 312]).unwrap();
        assert_eq!(parse_fragment(&segment).1, [960, 312]);
    }
}
