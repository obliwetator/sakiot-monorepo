//! The page index of one Ogg/Opus file, and the segments built from it.

use std::io;

use crate::page::{self, MAX_HEADER_LEN, PageHeader};
use crate::{PACKET_SAMPLES, ReadAt, SEGMENT_PACKETS, SEGMENT_SAMPLES, fmp4};

/// The Opus identification header (RFC 7845 §5.1), for channel mapping
/// family 0: mono or stereo, which is all the recorder writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusHead {
    pub channels: u8,
    /// Samples the decoder discards from the start of the stream.
    pub pre_skip: u16,
    /// The sample rate of the audio before it was encoded. Informational.
    pub input_sample_rate: u32,
    /// Gain to apply when decoding, in Q7.8 dB.
    pub output_gain: i16,
}

impl OpusHead {
    fn parse(packet: &[u8]) -> Result<Self, Fault> {
        if packet.len() < 19 || packet[..8] != *b"OpusHead" {
            return Err(Fault::NotOpus);
        }
        // The low nibble is the minor version, which may grow compatibly.
        if packet[8] >> 4 != 0 {
            return Err(Fault::NotOpus);
        }
        let family = packet[18];
        if family != 0 {
            return Err(Fault::MappingFamily(family));
        }
        let channels = packet[9];
        if !(1..=2).contains(&channels) {
            return Err(Fault::Corrupt {
                offset: 0,
                reason: "mapping family 0 with more than two channels",
            });
        }
        Ok(Self {
            channels,
            pre_skip: u16::from_le_bytes([packet[10], packet[11]]),
            input_sample_rate: u32::from_le_bytes([packet[12], packet[13], packet[14], packet[15]]),
            output_gain: i16::from_le_bytes([packet[16], packet[17]]),
        })
    }
}

/// Why an index stopped short of the end of its file.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Fault {
    /// The file is not Opus, such as an old Vorbis recording.
    #[error("the file is not an Opus stream")]
    NotOpus,
    #[error("unsupported Opus channel mapping family {0}")]
    MappingFamily(u8),
    #[error("corrupt Ogg page at byte {offset}: {reason}")]
    Corrupt { offset: u64, reason: &'static str },
}

/// Why a media segment could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SegmentError {
    /// The index does not list that segment, or has no `OpusHead` yet.
    #[error("no such segment")]
    NotListed,
    #[error("reading the recording failed: {0}")]
    Io(#[from] io::Error),
    /// The file no longer matches its index: a page's checksum is wrong, or
    /// the file was replaced.
    #[error("corrupt Ogg page at byte {offset}: {reason}")]
    Corrupt { offset: u64, reason: &'static str },
    #[error("segment too large for an MP4 box")]
    TooLarge,
}

impl From<fmp4::TooLarge> for SegmentError {
    fn from(_: fmp4::TooLarge) -> Self {
        Self::TooLarge
    }
}

/// Where a segment's first packet is: the page that holds it, and how many
/// of that page's audio packets come before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SegmentStart {
    page_offset: u64,
    page_len: u16,
    skip: u8,
}

/// The pages of an Ogg/Opus file, read from their headers alone.
///
/// [`update`](Self::update) reads the pages the file has gained since the
/// last call and stops before a page that is not fully written yet, so the
/// index of a recording in progress can be kept and brought up to date on
/// every request. It never needs the pages' audio.
///
/// It accepts what the recorder writes, and stops with a [`Fault`] at
/// anything else: one logical stream, `OpusHead` and `OpusTags` on pages of
/// their own, packets that never span pages, and granule positions of 960
/// samples per packet. Only the last page may end its last packet early, as
/// an encoder's end trimming does. Empty packets, such as the recorder's
/// end-of-stream marker, carry no audio and are skipped.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OggIndex {
    /// Where the next unread page starts.
    scanned_to: u64,
    pages: u64,
    serial: Option<u32>,
    head: Option<OpusHead>,
    /// Audio packets read so far.
    packets: u64,
    /// Samples the stream holds, as its last page says, once it is seen.
    end_samples: Option<u64>,
    starts: Vec<SegmentStart>,
    fault: Option<Fault>,
}

impl OggIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the pages `source` has gained since the last update.
    ///
    /// An I/O error leaves the index as it was. A page that breaks the rules
    /// above stops the index for good at the last good page, with
    /// [`fault`](Self::fault) saying why.
    pub fn update(&mut self, source: &(impl ReadAt + ?Sized)) -> io::Result<()> {
        if self.ended() || self.fault.is_some() {
            return Ok(());
        }
        let size = source.size()?;
        let mut buffer = [0; MAX_HEADER_LEN];
        loop {
            let available = size.saturating_sub(self.scanned_to);
            let want =
                usize::try_from(available).map_or(MAX_HEADER_LEN, |left| left.min(MAX_HEADER_LEN));
            let bytes = &mut buffer[..want];
            source.read_exact_at(bytes, self.scanned_to)?;
            let header = match PageHeader::parse(bytes) {
                Ok(Some(header)) => header,
                Ok(None) => return Ok(()),
                Err(reason) => return self.stop(reason),
            };
            let len = header.len();
            if self.scanned_to + len as u64 > size {
                // Still being written.
                return Ok(());
            }
            if let Err(fault) = self.accept(source, &header) {
                self.fault = Some(fault);
                return Ok(());
            }
            self.scanned_to += len as u64;
            self.pages += 1;
            if self.ended() {
                return Ok(());
            }
        }
    }

    fn stop(&mut self, reason: &'static str) -> io::Result<()> {
        self.fault = Some(Fault::Corrupt {
            offset: self.scanned_to,
            reason,
        });
        Ok(())
    }

    /// Checks the page at `scanned_to` and adds what it holds.
    fn accept(
        &mut self,
        source: &(impl ReadAt + ?Sized),
        header: &PageHeader,
    ) -> Result<(), Fault> {
        let offset = self.scanned_to;
        let corrupt = move |reason| Fault::Corrupt { offset, reason };
        if *self.serial.get_or_insert(header.serial) != header.serial {
            return Err(corrupt("a second logical stream"));
        }
        if header.flags & page::CONTINUED != 0 {
            return Err(corrupt("a packet continued from the previous page"));
        }
        let packets = header.packets().map_err(corrupt)?;
        let last = header.flags & page::LAST != 0;
        match self.pages {
            0 => {
                if header.flags & page::FIRST == 0 || packets.len() != 1 {
                    return Err(corrupt("the first page does not hold OpusHead alone"));
                }
                let body = self
                    .read_body(source, header)
                    .map_err(|_| corrupt("unreadable OpusHead"))?;
                let head = OpusHead::parse(&body).map_err(|fault| match fault {
                    Fault::Corrupt { reason, .. } => corrupt(reason),
                    other => other,
                })?;
                self.head = Some(head);
                if last {
                    self.end_samples = Some(0);
                }
            }
            1 => {
                let body = self
                    .read_body(source, header)
                    .map_err(|_| corrupt("unreadable OpusTags"))?;
                if packets.len() != 1 || !body.starts_with(b"OpusTags") {
                    return Err(corrupt("the second page does not hold OpusTags alone"));
                }
                if last {
                    self.end_samples = Some(0);
                }
            }
            _ => self.accept_audio(header, &packets, last).map_err(corrupt)?,
        }
        Ok(())
    }

    fn accept_audio(
        &mut self,
        header: &PageHeader,
        packets: &[std::ops::Range<usize>],
        last: bool,
    ) -> Result<(), &'static str> {
        let page_len = u16::try_from(header.len()).map_err(|_| "a page longer than Ogg allows")?;
        let mut starts = Vec::new();
        let mut total = self.packets;
        for (skip, _) in packets
            .iter()
            .filter(|packet| !packet.is_empty())
            .enumerate()
        {
            if total.is_multiple_of(SEGMENT_PACKETS) {
                starts.push(SegmentStart {
                    page_offset: self.scanned_to,
                    page_len,
                    skip: u8::try_from(skip).map_err(|_| "more than 255 packets on a page")?,
                });
            }
            total += 1;
        }
        let full = total * PACKET_SAMPLES;
        let end = match header.granule {
            None if packets.is_empty() => full,
            None => return Err("a page whose packets end without a granule position"),
            Some(granule) if granule == full => full,
            // End trimming: the stream's last packet decodes to fewer samples.
            Some(granule)
                if last && total > 0 && granule > full - PACKET_SAMPLES && granule < full =>
            {
                granule
            }
            Some(_) => return Err("a granule position that is not 960 samples per packet"),
        };
        self.packets = total;
        self.starts.extend(starts);
        if last {
            self.end_samples = Some(end);
        }
        Ok(())
    }

    fn read_body(
        &self,
        source: &(impl ReadAt + ?Sized),
        header: &PageHeader,
    ) -> io::Result<Vec<u8>> {
        let mut body = vec![0; header.len() - header.header_len()];
        source.read_exact_at(&mut body, self.scanned_to + header.header_len() as u64)?;
        Ok(body)
    }

    /// The stream's identification header, once its first page is read.
    pub fn head(&self) -> Option<&OpusHead> {
        self.head.as_ref()
    }

    /// Why the index stopped before the end of its file, if it did.
    pub fn fault(&self) -> Option<&Fault> {
        self.fault.as_ref()
    }

    /// Whether the stream's last page has been read: the recording is
    /// complete.
    pub fn ended(&self) -> bool {
        self.end_samples.is_some()
    }

    /// Audio packets read so far.
    pub fn packets(&self) -> u64 {
        self.packets
    }

    /// Samples the audio read so far decodes to, before pre-skip.
    fn samples(&self) -> u64 {
        self.end_samples.unwrap_or(self.packets * PACKET_SAMPLES)
    }

    /// Segments to list. While the recording grows, only full 2 s segments
    /// are; once it is `complete` (its last page read, or its recorder known
    /// to have stopped), so is the shorter one at its end.
    pub fn segment_count(&self, complete: bool) -> u64 {
        let full = self.packets / SEGMENT_PACKETS;
        if (complete || self.ended()) && !self.packets.is_multiple_of(SEGMENT_PACKETS) {
            full + 1
        } else {
            full
        }
    }

    /// Samples in segment `k`, which must be listed.
    pub fn segment_samples(&self, k: u64) -> u64 {
        self.samples()
            .saturating_sub(k * SEGMENT_SAMPLES)
            .min(SEGMENT_SAMPLES)
    }

    /// The fMP4 initialization segment, once the stream's `OpusHead` is read.
    pub fn init_segment(&self) -> Result<Vec<u8>, SegmentError> {
        let head = self.head.as_ref().ok_or(SegmentError::NotListed)?;
        Ok(fmp4::init_segment(head)?)
    }

    /// Media segment `k`: its packets, read from `source` and checked against
    /// their pages' checksums, in one fMP4 fragment.
    pub fn media_segment(
        &self,
        source: &(impl ReadAt + ?Sized),
        k: u64,
        complete: bool,
    ) -> Result<Vec<u8>, SegmentError> {
        if k >= self.segment_count(complete) {
            return Err(SegmentError::NotListed);
        }
        let index = usize::try_from(k).map_err(|_| SegmentError::NotListed)?;
        let start = *self.starts.get(index).ok_or(SegmentError::NotListed)?;
        let end = match self.starts.get(index + 1) {
            Some(next) if next.skip > 0 => next.page_offset + u64::from(next.page_len),
            Some(next) => next.page_offset,
            None => self.scanned_to,
        };
        let len = usize::try_from(end - start.page_offset).map_err(|_| SegmentError::TooLarge)?;
        let mut bytes = vec![0; len];
        source.read_exact_at(&mut bytes, start.page_offset)?;

        let first = k * SEGMENT_PACKETS;
        let wanted = usize::try_from((self.packets - first).min(SEGMENT_PACKETS))
            .map_err(|_| SegmentError::TooLarge)?;
        let packets = segment_packets(&bytes, start, wanted)?;

        let mut durations = vec![PACKET_SAMPLES; packets.len()];
        if first + wanted as u64 == self.packets
            && let Some(last) = durations.last_mut()
        {
            // The stream's last packet may be trimmed.
            *last = self.samples() - (self.packets - 1) * PACKET_SAMPLES;
        }
        let durations = durations
            .into_iter()
            .map(u32::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| SegmentError::TooLarge)?;
        let sequence = u32::try_from(k + 1).map_err(|_| SegmentError::TooLarge)?;
        Ok(fmp4::media_segment(
            sequence,
            first * PACKET_SAMPLES,
            &packets,
            &durations,
        )?)
    }
}

/// The `wanted` audio packets of a segment, from the bytes of the pages that
/// hold them, which start at `start`'s page.
fn segment_packets(
    bytes: &[u8],
    start: SegmentStart,
    wanted: usize,
) -> Result<Vec<&[u8]>, SegmentError> {
    let mut packets = Vec::with_capacity(wanted);
    let mut offset = 0;
    let mut skip = usize::from(start.skip);
    while packets.len() < wanted {
        let corrupt = |reason| SegmentError::Corrupt {
            offset: start.page_offset + offset as u64,
            reason,
        };
        let rest = bytes.get(offset..).unwrap_or_default();
        let header = PageHeader::parse(rest)
            .map_err(corrupt)?
            .ok_or_else(|| corrupt("the page ends early"))?;
        let page = rest
            .get(..header.len())
            .ok_or_else(|| corrupt("the page ends early"))?;
        if page::page_checksum(page) != header.checksum {
            return Err(corrupt("the page's checksum does not match"));
        }
        let body = &page[header.header_len()..];
        for packet in header.packets().map_err(corrupt)? {
            if packet.is_empty() {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if packets.len() < wanted {
                packets.push(&body[packet]);
            }
        }
        offset += header.len();
    }
    Ok(packets)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ogg::PacketWriteEndInfo::{EndPage, EndStream, NormalPacket};

    const SERIAL: u32 = 1;

    /// How a test recording ends.
    #[derive(Clone, Copy)]
    pub(crate) enum Ending {
        /// Still recording: the last packet closes its page, nothing more.
        Open,
        /// Finished the way the recorder finishes: an empty end-of-stream
        /// packet.
        Finished,
        /// Finished the way libopus finishes: the last packet is on the
        /// end-of-stream page, whose granule ends it this many samples early.
        Trimmed(u64),
    }

    /// An Ogg/Opus file laid out the way the recorder writes one: header
    /// pages, then pages of up to 25 packets that also close at 4,096 bytes,
    /// and granule positions of 960 per packet.
    pub(crate) fn recording(packets: &[Vec<u8>], ending: Ending) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut writer = ogg::PacketWriter::new(&mut bytes);
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 2, 0, 0]);
        head.extend_from_slice(&48_000_u32.to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        writer.write_packet(head, SERIAL, EndPage, 0).unwrap();
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&6_u32.to_le_bytes());
        tags.extend_from_slice(b"sakiot");
        tags.extend_from_slice(&0_u32.to_le_bytes());
        writer.write_packet(tags, SERIAL, EndPage, 0).unwrap();
        let mut in_page = 0;
        let mut page_bytes = 0;
        for (index, packet) in packets.iter().enumerate() {
            in_page += 1;
            page_bytes += packet.len();
            let last = index + 1 == packets.len();
            let mut granule = (index as u64 + 1) * PACKET_SAMPLES;
            let end = match ending {
                Ending::Trimmed(samples) if last => {
                    granule -= samples;
                    EndStream
                }
                Ending::Open if last => EndPage,
                _ if in_page >= 25 || page_bytes >= 4_096 => {
                    in_page = 0;
                    page_bytes = 0;
                    EndPage
                }
                _ => NormalPacket,
            };
            writer
                .write_packet(packet.clone(), SERIAL, end, granule)
                .unwrap();
        }
        if matches!(ending, Ending::Finished) {
            let granule = packets.len() as u64 * PACKET_SAMPLES;
            writer
                .write_packet(Vec::new(), SERIAL, EndStream, granule)
                .unwrap();
        }
        drop(writer);
        bytes
    }

    /// Distinct packets of the given sizes, so a test can tell them apart.
    pub(crate) fn packets(sizes: impl IntoIterator<Item = usize>) -> Vec<Vec<u8>> {
        sizes
            .into_iter()
            .enumerate()
            .map(|(index, size)| (0..size).map(|byte| (index + byte) as u8).collect())
            .collect()
    }

    fn indexed(bytes: &[u8]) -> OggIndex {
        let mut index = OggIndex::new();
        index.update(bytes).unwrap();
        index
    }

    /// The packets a media segment carries, read back from its `trun` and
    /// `mdat`.
    pub(crate) fn fragment_packets(segment: &[u8]) -> (Vec<Vec<u8>>, Vec<u32>) {
        let (sizes, durations, payload) = crate::fmp4::tests::parse_fragment(segment);
        let mut offset = 0;
        let packets = sizes
            .iter()
            .map(|&size| {
                let packet = payload[offset..offset + size as usize].to_vec();
                offset += size as usize;
                packet
            })
            .collect();
        (packets, durations)
    }

    #[test]
    fn indexes_a_finished_recording() {
        let audio = packets((0..250).map(|index| 40 + index % 30));
        let index = indexed(&recording(&audio, Ending::Finished));
        assert_eq!(index.fault(), None);
        assert_eq!(
            index.head(),
            Some(&OpusHead {
                channels: 2,
                pre_skip: 0,
                input_sample_rate: 48_000,
                output_gain: 0,
            })
        );
        assert!(index.ended());
        assert_eq!(index.packets(), 250);
        assert_eq!(index.segment_count(false), 3);
        assert_eq!(index.segment_samples(1), SEGMENT_SAMPLES);
        assert_eq!(index.segment_samples(2), 50 * PACKET_SAMPLES);
    }

    #[test]
    fn a_growing_file_indexes_only_complete_pages() {
        let audio = packets((0..230).map(|index| 50 + index % 7));
        let file = recording(&audio, Ending::Finished);
        let whole = indexed(&file);
        let mut growing = OggIndex::new();
        let mut last_packets = 0;
        for cut in (0..=file.len()).step_by(97).chain([file.len()]) {
            growing.update(&file[..cut]).unwrap();
            assert_eq!(growing.fault(), None, "cut at {cut}");
            assert!(growing.packets() >= last_packets);
            last_packets = growing.packets();
            // Every page it read is complete: a fresh index of the same
            // prefix agrees.
            assert_eq!(growing, indexed(&file[..cut]), "cut at {cut}");
        }
        assert_eq!(growing, whole);
    }

    #[test]
    fn segments_carry_their_packets_even_when_they_start_mid_page() {
        // Large packets close pages at 4,096 bytes, after 12 packets, so
        // segment boundaries fall inside pages.
        let audio = packets((0..330).map(|index| 300 + index % 40));
        let file = recording(&audio, Ending::Open);
        let index = indexed(&file);
        assert!(index.starts.iter().any(|start| start.skip > 0));
        assert_eq!(index.segment_count(false), 3);
        for k in 0..3 {
            let segment = index.media_segment(file.as_slice(), k, false).unwrap();
            let (got, durations) = fragment_packets(&segment);
            let first = k as usize * 100;
            assert_eq!(got, audio[first..first + 100].to_vec(), "segment {k}");
            assert!(durations.iter().all(|&duration| duration == 960));
        }
        // The 30 packets past the last full segment wait for more.
        assert!(matches!(
            index.media_segment(file.as_slice(), 3, false),
            Err(SegmentError::NotListed)
        ));
        let complete = index.media_segment(file.as_slice(), 3, true).unwrap();
        assert_eq!(fragment_packets(&complete).0, audio[300..].to_vec());
    }

    #[test]
    fn segments_are_the_same_bytes_every_time() {
        let audio = packets((0..200).map(|index| 20 + index % 50));
        let file = recording(&audio, Ending::Finished);
        let first = indexed(&file)
            .media_segment(file.as_slice(), 1, false)
            .unwrap();
        let second = indexed(&file)
            .media_segment(file.as_slice(), 1, false)
            .unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn an_old_vorbis_recording_is_not_opus() {
        let mut bytes = Vec::new();
        let mut writer = ogg::PacketWriter::new(&mut bytes);
        writer
            .write_packet(b"\x01vorbis\0\0\0\0\x02".to_vec(), SERIAL, EndPage, 0)
            .unwrap();
        drop(writer);
        let index = indexed(&bytes);
        assert_eq!(index.fault(), Some(&Fault::NotOpus));
        assert!(index.init_segment().is_err());
    }

    #[test]
    fn a_granule_position_off_the_packet_count_stops_the_index() {
        let audio = packets([30; 30]);
        let mut file = recording(&audio, Ending::Open);
        // The first audio page starts after the two header pages; its granule
        // is at bytes 6..14 of its header.
        let first_audio = {
            let mut index = OggIndex::new();
            index.update(&file[..]).unwrap();
            index.starts[0].page_offset as usize
        };
        file[first_audio + 6] ^= 1;
        let index = indexed(&file);
        assert!(
            matches!(index.fault(), Some(Fault::Corrupt { offset, .. }) if *offset == first_audio as u64)
        );
        assert_eq!(index.packets(), 0);
    }

    #[test]
    fn a_damaged_page_fails_its_segment() {
        let audio = packets([60; 100]);
        let mut file = recording(&audio, Ending::Finished);
        let index = indexed(&file);
        // Flip a byte of audio: the headers still index, the checksum fails.
        let last = file.len() - 40;
        file[last] ^= 0xff;
        assert!(matches!(
            index.media_segment(file.as_slice(), 0, false),
            Err(SegmentError::Corrupt { .. })
        ));
    }

    #[test]
    fn a_trimmed_last_packet_shortens_the_last_segment() {
        let audio = packets([40; 120]);
        let trimmed = recording(&audio, Ending::Trimmed(648));
        let index = indexed(&trimmed);
        assert_eq!(index.fault(), None);
        assert!(index.ended());
        assert_eq!(index.segment_samples(1), 20 * PACKET_SAMPLES - 648);
        let segment = index.media_segment(trimmed.as_slice(), 1, false).unwrap();
        let durations = fragment_packets(&segment).1;
        assert_eq!(durations[..19], [960; 19]);
        assert_eq!(durations[19], 960 - 648);
    }

    #[test]
    fn before_any_audio_there_is_nothing_to_list() {
        let file = recording(&[], Ending::Open);
        let index = indexed(&file);
        assert!(index.head().is_some());
        assert_eq!(index.segment_count(true), 0);
        assert!(!index.ended());
    }
}
