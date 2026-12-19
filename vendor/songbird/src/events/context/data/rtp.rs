use discortp::rtp::RtpPacket;

use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
/// Opus audio packet, received from another stream
///
/// `payload_offset` contains the true payload location within the raw packet's `payload()`,
/// if extensions or raw packet data are required.
pub struct RtpData {
    /// Raw RTP packet data.
    ///
    /// Includes the SSRC (i.e., sender) of this packet.
    pub packet: Bytes,
    /// Byte index into the packet body (after headers) for where the payload begins.
    pub payload_offset: usize,
    /// Number of bytes at the end of the packet to discard.
    pub payload_end_pad: usize,
}

impl RtpData {
    /// Payload after the RTP header, extensions and trailing padding have been
    /// excluded. In Decrypt and Decode modes this is the Opus frame. In Pass
    /// mode the packet has not been decrypted and the contents are opaque.
    pub fn audio_payload(&self) -> Option<&[u8]> {
        // CSRC count is in 32-bit words. discortp 0.6's payload() advances
        // by that many bytes instead, leaving part of the header in the audio.
        let csrc_count = RtpPacket::new(&self.packet)?.get_csrc_count();
        let header_len = RtpPacket::minimum_packet_size() + 4 * usize::from(csrc_count);
        let payload = self.packet.get(header_len..)?;
        let end = payload.len().checked_sub(self.payload_end_pad)?;
        payload.get(self.payload_offset..end)
    }

    /// Create a zero-copy view of the inner RTP packet.
    ///
    /// This allows easy access to packet header fields, taking them from the underlying
    /// `Bytes` as needed while handling endianness etc.
    pub fn rtp(&'_ self) -> RtpPacket<'_> {
        RtpPacket::new(&self.packet)
            .expect("FATAL: leaked illegally small RTP packet from UDP Rx task.")
    }
}
