//! Just enough Ogg to replay a finished Opus file as if it were being
//! recorded: where each page starts and ends and the audio time it closes at.
//! Pages are copied byte for byte, so the growing file is always a valid
//! prefix of the source, as the recorder's files are.

use std::io;

const CAPTURE: &[u8; 4] = b"OggS";
const HEADER_LEN: usize = 27;
const OPUS_RATE: i64 = 48_000;
/// The Ogg header pages (OpusHead, OpusTags) at the start of every source.
pub(super) const HEADER_PAGES: usize = 2;
/// Samples in each 20 ms packet of the sources.
const PACKET_SAMPLES: u64 = 960;

/// One page of the source file.
#[derive(Debug, Clone, Copy)]
pub(super) struct Page {
    pub offset: u64,
    pub len: u64,
    /// The audio time at the end of this page in milliseconds, or 0 for the
    /// two header pages.
    pub end_ms: i64,
}

/// The pages of a whole Ogg/Opus file. The first two are the identification
/// and comment headers.
pub(super) fn index(data: &[u8]) -> io::Result<Vec<Page>> {
    let mut pages = Vec::new();
    let mut pre_skip = 0_i64;
    let mut offset = 0_usize;
    while offset < data.len() {
        let header = data
            .get(offset..offset + HEADER_LEN)
            .ok_or_else(|| invalid("truncated page header"))?;
        if &header[..4] != CAPTURE {
            return Err(invalid("missing OggS capture pattern"));
        }
        let mut granule = [0_u8; 8];
        granule.copy_from_slice(&header[6..14]);
        let granule = i64::from_le_bytes(granule);
        let segments = usize::from(header[26]);
        let table = data
            .get(offset + HEADER_LEN..offset + HEADER_LEN + segments)
            .ok_or_else(|| invalid("truncated segment table"))?;
        let body: usize = table.iter().map(|&lace| usize::from(lace)).sum();
        let len = HEADER_LEN + segments + body;
        if offset + len > data.len() {
            return Err(invalid("truncated page body"));
        }
        if pages.is_empty() {
            // OpusHead: the pre-skip is a little-endian u16 at byte 10.
            let head = &data[offset + HEADER_LEN + segments..offset + len];
            if head.len() < 12 || &head[..8] != b"OpusHead" {
                return Err(invalid("first page is not OpusHead"));
            }
            pre_skip = i64::from(u16::from_le_bytes([head[10], head[11]]));
        }
        let end_ms = if pages.len() < 2 || granule < 0 {
            0
        } else {
            (granule - pre_skip).max(0) * 1000 / OPUS_RATE
        };
        pages.push(Page {
            offset: offset as u64,
            len: len as u64,
            end_ms,
        });
        offset += len;
    }
    if pages.len() < 3 {
        return Err(invalid("no audio pages"));
    }
    Ok(pages)
}

/// Rewrites the granule position of every audio page in `data` to 960
/// samples per packet so far, as the recorder writes them, and each page's
/// checksum to match.
///
/// ffmpeg's concat demuxer, which repeats a base file to make the long
/// sources, gets them wrong: they start 312 samples (the pre-skip) ahead of
/// the packets and fall a packet further behind at every join. Live HLS
/// (`sakiot-hls`) reads that as a damaged file and serves nothing past its
/// first audio page.
pub(super) fn renumber_granules(data: &mut [u8]) -> io::Result<()> {
    let mut offset = 0_usize;
    let mut page = 0_usize;
    let mut packets = 0_u64;
    while offset < data.len() {
        let header = data
            .get(offset..offset + HEADER_LEN)
            .ok_or_else(|| invalid("truncated page header"))?;
        if &header[..4] != CAPTURE {
            return Err(invalid("missing OggS capture pattern"));
        }
        let segments = usize::from(header[26]);
        let table = data
            .get(offset + HEADER_LEN..offset + HEADER_LEN + segments)
            .ok_or_else(|| invalid("truncated segment table"))?;
        let body: usize = table.iter().map(|&lace| usize::from(lace)).sum();
        // A lacing value under 255 ends a packet.
        let ended = table.iter().filter(|&&lace| lace < 255).count() as u64;
        let len = HEADER_LEN + segments + body;
        let bytes = data
            .get_mut(offset..offset + len)
            .ok_or_else(|| invalid("truncated page body"))?;
        if page >= HEADER_PAGES {
            packets += ended;
            // -1 on a page where no packet ends.
            let granule = if ended == 0 {
                u64::MAX
            } else {
                packets * PACKET_SAMPLES
            };
            bytes[6..14].copy_from_slice(&granule.to_le_bytes());
            let checksum = sakiot_hls::page_checksum(bytes);
            bytes[22..26].copy_from_slice(&checksum.to_le_bytes());
        }
        offset += len;
        page += 1;
    }
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use ogg::PacketWriteEndInfo::{EndPage, EndStream, NormalPacket};

    use super::*;

    /// An Opus file of `packets` packets in 25-packet pages whose granule
    /// positions are off the way ffmpeg's concat demuxer leaves them: 312
    /// ahead at first, and a packet further behind every `join` packets.
    fn concatenated(packets: u64, join: u64) -> Vec<u8> {
        let mut writer = ogg::PacketWriter::new(Vec::new());
        let mut head = b"OpusHead\x01\x02\x38\x01".to_vec();
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        writer.write_packet(head, 1, EndPage, 0).unwrap();
        let tags = b"OpusTags\x06\0\0\0ffmpeg\0\0\0\0".to_vec();
        writer.write_packet(tags, 1, EndPage, 0).unwrap();
        for n in 1..=packets {
            let end = if n == packets {
                EndStream
            } else if n % 25 == 0 {
                EndPage
            } else {
                NormalPacket
            };
            let granule = (n * PACKET_SAMPLES + 312).saturating_sub(n / join * 960);
            writer
                .write_packet(vec![0xfc, 0xff, 0xfe], 1, end, granule)
                .unwrap();
        }
        writer.into_inner()
    }

    #[test]
    fn renumbered_sources_are_what_live_hls_reads() {
        let mut data = concatenated(1_000, 300);
        let mut index = sakiot_hls::OggIndex::new();
        index.update(data.as_slice()).unwrap();
        assert!(index.fault().is_some(), "ffmpeg's granules are refused");

        renumber_granules(&mut data).unwrap();
        let mut index = sakiot_hls::OggIndex::new();
        index.update(data.as_slice()).unwrap();
        assert_eq!(index.fault(), None);
        assert_eq!(index.packets(), 1_000);
        assert!(index.ended());
        // Every page's checksum holds: building a segment checks them.
        for k in 0..index.segment_count(true) {
            index.media_segment(data.as_slice(), k, true).unwrap();
        }
        // The pages still time the simulator's writes.
        let pages = super::index(&data).unwrap();
        assert_eq!(pages.len(), HEADER_PAGES + 40);
        assert_eq!(pages[HEADER_PAGES].end_ms, (25 * 960 - 312) * 1000 / 48_000);
    }
}
