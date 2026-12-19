# Patched upstream crates

Crates here replace their crates.io release through `[patch.crates-io]` in the
root `Cargo.toml`. Each one is that release's published source, unchanged apart
from the patch described below, so the diff against upstream stays readable.
For that reason they are excluded from the workspace: the workspace lints,
clippy, rustfmt and the pre-commit formatter skip them.

## songbird 0.6.0

The published crate, plus its `LICENSE.md` (ISC), which the crate omits, taken
from upstream commit `3f77b5fa` (`.cargo_vcs_info.json`).

**Voice handover.** `Songbird::forget_local` drops only the matching call
from the local manager after a lease loss. Sending a Discord disconnect here
would also disconnect the new owner. Comparing the call pointers protects
a subsequent local reconnect.

**Bug.** When a user left the bot's voice channel and came back, then spoke
again within 5 seconds, songbird silently dropped all of that user's audio for
the rest of the call. It cleans up a departure on a 5-second tick, retiring the
SSRC the user held *at that moment*, which for a quick rejoin is their new
one. With DAVE (Discord's end-to-end encryption), an encrypted frame from an
SSRC with no user is dropped, and Discord sends no second Speaking event for
that SSRC. The recorder kept writing a fragment of silence. This happened in
production on 2026-11-27, in recording session 932.

**Patch.** `SsrcTracker` (`src/driver/tasks/message/udp_rx.rs`) records each
departure together with the SSRC the user held when they left, and retires
only that SSRC. A Speaking event on that same SSRC cancels the pending
departure. All the bookkeeping now lives in `SsrcTracker`'s methods, called
from `src/driver/tasks/ws.rs` and `src/driver/tasks/udp_rx/mod.rs`. The tests
sit beside it. `vendor/` is outside the workspace, so `cargo nextest run` never
reaches them; CI's `songbird-patch` job runs them whenever the Rust suite runs:

```sh
scripts/test-vendored-songbird.sh
```

It builds a copy with songbird's own `Cargo.lock`, because the published crate
ships no test media and one unrelated unit test embeds `resources/loop.wav` at
compile time; the copy gets an empty stand-in for it.

**Second patch: counting dropped packets.** Upstream drops a DAVE-encrypted
packet it cannot decrypt without a trace, which is how the bug above lost six
hours unnoticed. `src/driver/dave_drops.rs` counts each drop by reason
(`DaveDropReason`, exported from `songbird::driver`), and
`src/driver/tasks/udp_rx/mod.rs` records one at each early return. The bot
exports the counts as `voice_dave_packets_dropped{reason}`. A few drops while a
user joins or the DAVE session changes are normal; a steady `unmapped_ssrc`
rate means a speaker is being lost.

### Opus payload bounds

[Songbird issue 315](https://github.com/serenity-rs/songbird/issues/315) and
[PR 322](https://github.com/serenity-rs/songbird/pull/322) cover the upstream
bug. The UDP receiver already knows the payload bounds after transport
processing and DAVE. Songbird 0.6.0 lost them in the playout buffer and
recomputed a fixed trailer length. Both the decoder and the recorder could
consume bytes after the Opus frame.

Our patch keeps the same `RtpData` bounds for raw events and `VoiceTick`.
`payload_offset` skips the extension and `payload_end_pad` counts bytes to
remove from the end. Both the decoder and the bot's `extract_opus_payload`
use `RtpData::audio_payload()`. It accounts for four bytes per CSRC in
the RTP header. The receiver rejects invalid padding and transport failures.
The decoder handles missing slots once per tick. The old second calculation
could request 65,535 extra concealment frames at sequence wrap.

### Receive diagnostics

The bot exports `voice_receive_events_total{event="…"}` through OpenTelemetry.
The counts are process-wide, with a fixed set of events. Compare increases
for the same recording instance and time window. The staging helper
`ops/k8s/staging/observe.sh metrics SECONDS` includes these counters.

| Event | What it counts |
| --- | --- |
| `received` | RTP packets passing the header check, before decryption |
| `ingress_gap` | Sequence numbers jumped over on arrival, tracked per source from its first accepted packet |
| `reordered_or_duplicate` | Arrivals at or behind the highest observed sequence, accounting for wrap |
| `missed` | Empty sequence slots reached during ordinary playout |
| `reset_skipped` | Sequence positions skipped by a buffer reset, including any buffered positions discarded |
| `late` | Packets discarded after playout passed their slot |
| `refill`, `refill_tick` | Refills that delayed playback after a drain, and 20 ms ticks spent waiting with packets buffered. Excludes initial buffering and empty idle time |
| `delivered` | Packets reaching VoiceTick after playout and optional decoding |

These observations overlap. A reordered packet can close an ingress gap
before playout. A speaker resuming after a pause can cause a normal refill.
Check DAVE drops and recorder queue drops separately. Only matching a known
source to the finalized track measures missing source frames end to end.

### Staging baseline, 2026-12-19

One continuous speaker looped `ops/sakiot-speakers/speech.ogg` during two
bot deployments and one web deployment. The same recorder ran throughout.
These measurements predate the patch and come from the generated track.

| Measurement | Result |
| --- | --- |
| Duration | 1,906.393 s, 95,319 consecutive 20 ms Ogg packets |
| Missing source frames | 41 of 92,538 (0.0443%, 820 ms), three single frames and one burst of 38 |
| Largest gap | 760 ms of missing audio in 860 ms of silence, starting at 732.46 s between rollouts |
| Trailing bytes | 92,496 of 92,497 matched frames had 12–14 extra bytes |
| Silence | 2,822 frames (56.44 s), including 61 loop seams of 40 ms each |
| Periodic pauses | 619 of 620 pauses lasting 80 ms had consecutive source frames on either side |

The WSL speaker clock lagged by about 54 s over the call. Replaying a
two-minute clock sample through Songbird reproduced 36 four-tick refills
with zero skipped frames. The server-clock control had none. The cause of
the 41 missing frames is unknown. No skips coincided with the handoffs or
web restart. This single run establishes a comparison point only.

For a repeat, verify sender pacing, record a no-deploy control, then repeat
with rollouts. Match the 1,501 Opus frames in source order modulo the loop
length. Count skipped source positions separately from inserted silence and
compare the entire matched payload byte for byte. Record the longest burst,
the missing fraction, the sender clock and the per-event counters.

The local post-patch check replayed all 1,501 source frames through the
buffer with synthetic RTP headers, extensions and varying trailer lengths.
Every Opus payload matched the source and every PCM sample matched a
separate decode of the source. This offline check excludes Discord and the
network. CI runs the smaller regression cases in `src/driver/tasks/udp_rx/tests.rs`.

### Reviewing a Songbird upgrade

To see the whole patch, diff this directory against the registry copy:

```sh
diff -ru ~/.cargo/registry/src/*/songbird-0.6.0 vendor/songbird
```

`scripts/check-upstream-pins.sh` flags new releases. Review each change
independently before removing the vendor override.

1. Verify local handover and quick rejoin. Version 0.6.1 still had the
   quick-rejoin bug.
2. Compare the release with PR 322. Check how it defines the payload end,
   whether it already skips extensions and whether decoding and recording
   agree across sequence wrap. Adapt the recorder if the accessor changes.
3. Check equivalents for `DaveDropReason` and `ReceiveEvent` and update
   their registrations in `fbi-agent/src/metrics/otel.rs` together.
4. Reapply any remaining patches and run `scripts/test-vendored-songbird.sh`.
   Compare a fresh synthetic recording with the baseline above. Remove
   `[patch.crates-io]` and the vendor copy once all local dependencies on
   the patches have been addressed.
