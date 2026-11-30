//! Just enough Ogg (RFC 3533) to find a page's packets: its header, its
//! lacing table and its checksum.

use std::ops::Range;

/// Every page starts with this capture pattern.
const CAPTURE: [u8; 4] = *b"OggS";
/// The fixed part of a page header, before the lacing table.
pub(crate) const HEADER_LEN: usize = 27;
/// A header with the longest possible lacing table.
pub(crate) const MAX_HEADER_LEN: usize = HEADER_LEN + 255;
/// Where the checksum sits in the header.
const CHECKSUM: Range<usize> = 22..26;

/// The page continues a packet from the previous page.
pub(crate) const CONTINUED: u8 = 0x01;
/// The first page of the stream.
pub(crate) const FIRST: u8 = 0x02;
/// The last page of the stream.
pub(crate) const LAST: u8 = 0x04;

/// A page whose header and lacing table have been read.
#[derive(Debug)]
pub(crate) struct PageHeader {
    pub flags: u8,
    /// Samples decoded by the end of the last packet that ends on this page,
    /// or `None` when no packet does.
    pub granule: Option<u64>,
    pub serial: u32,
    pub checksum: u32,
    lacing: Vec<u8>,
}

impl PageHeader {
    /// Parses the header at the start of `bytes`. `Ok(None)` means `bytes`
    /// ends before the lacing table does: the page is still being written.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Option<Self>, &'static str> {
        let Some(fixed) = bytes.get(..HEADER_LEN) else {
            return Ok(None);
        };
        if fixed[..4] != CAPTURE {
            return Err("no Ogg capture pattern");
        }
        if fixed[4] != 0 {
            return Err("unknown Ogg version");
        }
        let le_u32 = |at: usize| {
            u32::from_le_bytes([fixed[at], fixed[at + 1], fixed[at + 2], fixed[at + 3]])
        };
        let mut granule = [0; 8];
        granule.copy_from_slice(&fixed[6..14]);
        let granule = u64::from_le_bytes(granule);
        let segments = usize::from(fixed[26]);
        let Some(lacing) = bytes.get(HEADER_LEN..HEADER_LEN + segments) else {
            return Ok(None);
        };
        Ok(Some(Self {
            flags: fixed[5],
            // All ones: no packet ends on this page.
            granule: (granule != u64::MAX).then_some(granule),
            serial: le_u32(14),
            checksum: le_u32(22),
            lacing: lacing.to_vec(),
        }))
    }

    /// Bytes of header and lacing table.
    pub(crate) fn header_len(&self) -> usize {
        HEADER_LEN + self.lacing.len()
    }

    /// Bytes of the whole page.
    pub(crate) fn len(&self) -> usize {
        self.header_len()
            + self
                .lacing
                .iter()
                .map(|&lace| usize::from(lace))
                .sum::<usize>()
    }

    /// Where each packet sits in the page's body. Fails if the last packet
    /// continues on the next page, which a recording never does.
    pub(crate) fn packets(&self) -> Result<Vec<Range<usize>>, &'static str> {
        if self.lacing.last() == Some(&255) {
            return Err("a packet continues on the next page");
        }
        let mut packets = Vec::new();
        let mut start = 0;
        let mut end = 0;
        for &lace in &self.lacing {
            end += usize::from(lace);
            if lace < 255 {
                packets.push(start..end);
                start = end;
            }
        }
        Ok(packets)
    }
}

/// The checksum of a whole Ogg page, computed as if its checksum field (bytes
/// 22 to 25) were zero: the value that field must hold.
pub fn page_checksum(page: &[u8]) -> u32 {
    let (before, rest) = page.split_at(CHECKSUM.start.min(page.len()));
    let after = rest.get(CHECKSUM.len()..).unwrap_or_default();
    let crc = crc_update(0, before);
    let crc = crc_update(crc, &[0; 4]);
    crc_update(crc, after)
}

/// Ogg's CRC-32: polynomial 0x04c11db7, unreflected, no initial or final xor.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 0x8000_0000 != 0 {
                (value << 1) ^ 0x04c1_1db7
            } else {
                value << 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
};

fn crc_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc = (crc << 8) ^ CRC_TABLE[usize::from((crc >> 24) as u8 ^ byte)];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page written by the `ogg` crate, whose checksum it computes itself.
    fn written_page() -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut writer = ogg::PacketWriter::new(&mut bytes);
        writer
            .write_packet(vec![1, 2, 3], 7, ogg::PacketWriteEndInfo::NormalPacket, 960)
            .unwrap();
        writer
            .write_packet(vec![0; 300], 7, ogg::PacketWriteEndInfo::EndPage, 1920)
            .unwrap();
        drop(writer);
        bytes
    }

    #[test]
    fn parses_a_page_and_finds_its_packets() {
        let page = written_page();
        let header = PageHeader::parse(&page).unwrap().unwrap();
        assert_eq!(header.serial, 7);
        assert_eq!(header.granule, Some(1920));
        assert_eq!(header.len(), page.len());
        // 3 bytes, then 300 bytes laced as 255 + 45.
        assert_eq!(header.packets().unwrap(), vec![0..3, 3..303]);
    }

    #[test]
    fn its_checksum_matches_the_ogg_crate() {
        let page = written_page();
        let header = PageHeader::parse(&page).unwrap().unwrap();
        assert_eq!(page_checksum(&page), header.checksum);
        let mut damaged = page.clone();
        let last = damaged.len() - 1;
        damaged[last] ^= 1;
        assert_ne!(page_checksum(&damaged), header.checksum);
    }

    #[test]
    fn a_page_cut_short_is_still_being_written() {
        let page = written_page();
        assert!(
            PageHeader::parse(&page[..HEADER_LEN - 1])
                .unwrap()
                .is_none()
        );
        // The fixed header is there, the lacing table is not.
        assert!(PageHeader::parse(&page[..HEADER_LEN]).unwrap().is_none());
    }

    #[test]
    fn rejects_what_is_not_an_ogg_page() {
        let mut page = written_page();
        page[0] = b'X';
        assert!(PageHeader::parse(&page).is_err());
    }
}
