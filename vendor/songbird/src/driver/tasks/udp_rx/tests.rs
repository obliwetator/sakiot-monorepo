// Sakiot regression tests. Use synthetic packets after transport processing.
use super::*;
use crate::driver::DecodeConfig;

fn packet(seq: u16, extension: bool, tail: usize) -> StoredPacket {
    // Exercise both the fixed header and one additional 32-bit CSRC.
    let csrc = seq % 3 == 0;
    let flags = if extension { 0x90 } else { 0x80 };
    let mut bytes = vec![flags | u8::from(csrc), 0x78];
    bytes.extend(seq.to_be_bytes());
    // Advance timestamps continuously when this fixture wraps 65535 -> 0.
    bytes.extend((u32::from(seq.wrapping_add(2)) * MONO_FRAME_SIZE as u32).to_be_bytes());
    bytes.extend([0; 4]); // SSRC
    if csrc {
        bytes.extend([0; 4]);
    }
    if extension {
        bytes.extend([0xbe, 0xde, 0, 1, 0x10, 0x55, 0, 0]);
    }
    bytes.extend(SILENT_FRAME);
    bytes.resize(bytes.len() + tail, 0xaa);
    let raw = InternalRtpPacket {
        packet: bytes.into(),
        payload_offset: if extension { 8 } else { 0 },
        payload_end_pad: tail,
    };
    StoredPacket {
        data: (&raw).into(),
        decrypted: true,
    }
}

#[test]
fn voice_tick_preserves_payload_bounds_across_sequence_wrap() {
    for mode in [DecodeMode::Decrypt, DecodeMode::Decode(DecodeConfig::default())] {
        let cfg = Config::default().decode_mode(mode);
        let frames: Vec<_> = [0, 12, 13, 14, 4]
            .into_iter()
            .enumerate()
            .map(|(i, extra)| packet((i as u16).wrapping_sub(2), i % 2 == 0, 20 + extra))
            .collect();
        let mut state = SsrcState::new(&frames[0].data.rtp(), &cfg);
        for pkt in &frames {
            state.store_packet(pkt.clone(), &cfg);
        }
        for expected in frames {
            let tick = state.get_voice_tick(&cfg).unwrap().unwrap();
            let actual = tick.packet.unwrap();
            assert_eq!(actual, expected.data);
            assert_eq!(actual.audio_payload().unwrap(), SILENT_FRAME);
            assert_eq!(
                tick.decoded_voice.as_ref().map(Vec::len),
                mode.should_decode().then_some(STEREO_FRAME_SIZE)
            );
        }
    }
}

#[test]
fn invalid_padding_and_extension_bounds_cannot_reach_the_decoder() {
    // Two extension bytes, three audio bytes, two padding bytes and a trailer.
    let mut payload = [1, 2, 0xf8, 0xff, 0xfe, 0, 2, 9];
    assert_eq!(validated_tail(&payload, 2, 1, true), Some(3));
    assert_eq!(validated_tail(&payload, 2, 1, false), Some(1));
    for n in [0, 6, 255] {
        payload[6] = n;
        assert_eq!(validated_tail(&payload, 2, 1, true), None);
    }
    assert_eq!(validated_tail(&payload, 7, 1, true), None);
    assert_eq!(validated_tail(&payload, 8, 1, false), None);
    assert_eq!(validated_tail(&payload, 0, 9, true), None);
    let mut pkt = packet(0, true, 12).data;
    pkt.payload_end_pad = 16;
    assert!(pkt.audio_payload().is_none());
    pkt.payload_end_pad = usize::MAX;
    assert!(pkt.audio_payload().is_none());
}

#[test]
fn ingress_tracks_forward_gaps_without_counting_wrap_or_reordering_twice() {
    use ReceiveEvent::{IngressGap, ReorderedOrDuplicate};
    let first = packet(65534, false, 20);
    let mut state = SsrcState::new(&first.data.rtp(), &Config::default());
    let gaps = IngressGap.count();
    let old = ReorderedOrDuplicate.count();
    for seq in [65535, 0, 2, 1, 2, 3, 42] {
        state.observe_sequence(Wrapping(seq));
    }
    assert_eq!(IngressGap.count() - gaps, 1 + 38);
    assert_eq!(ReorderedOrDuplicate.count() - old, 2);
}

#[test]
fn playout_distinguishes_reordering_loss_resync_and_refill() {
    use ReceiveEvent::{Late, Missed, Refill, RefillTick, ResetSkipped};
    let cfg = Config::default();
    let mut b = PlayoutBuffer::new(10, Wrapping(0));
    let stats = [Late, Missed, Refill, RefillTick, ResetSkipped];
    let before = stats.map(ReceiveEvent::count);
    let delta = || {
        let now = stats.map(ReceiveEvent::count);
        std::array::from_fn::<_, 5, _>(|i| now[i] - before[i])
    };
    let frame = |seq| packet(seq, false, 20);
    for seq in [0, 2, 1, 3] {
        b.store_packet(frame(seq), &cfg);
        assert_eq!(b.fetch_packet(&cfg), PacketLookup::Filling);
    }
    b.store_packet(frame(4), &cfg);
    for seq in 0..5 {
        assert_eq!(b.fetch_packet(&cfg), PacketLookup::Packet(frame(seq)));
    }
    for _ in 0..100 {
        assert_eq!(b.fetch_packet(&cfg), PacketLookup::Filling);
    }
    assert_eq!(delta(), [0; 5]);

    // A slow but otherwise intact sender incurs four quiet ticks, no loss.
    for seq in 5..9 {
        b.store_packet(frame(seq), &cfg);
        assert_eq!(b.fetch_packet(&cfg), PacketLookup::Filling);
    }
    b.store_packet(frame(9), &cfg);
    for seq in 5..10 {
        assert_eq!(b.fetch_packet(&cfg), PacketLookup::Packet(frame(seq)));
    }
    assert_eq!(delta(), [0, 0, 1, 4, 0]);

    // A packet arrives after its slot. Then 38 positions are skipped as
    // playout resynchronises, without emitting 38 individual missed ticks.
    for seq in [10, 12, 13, 14] {
        b.store_packet(frame(seq), &cfg);
    }
    assert_eq!(b.fetch_packet(&cfg), PacketLookup::Packet(frame(10)));
    assert_eq!(b.fetch_packet(&cfg), PacketLookup::MissedPacket);
    b.store_packet(frame(11), &cfg);
    for seq in 12..15 {
        assert_eq!(b.fetch_packet(&cfg), PacketLookup::Packet(frame(seq)));
    }
    b.store_packet(frame(53), &cfg);
    assert_eq!(delta(), [1, 1, 1, 4, 38]);
}
