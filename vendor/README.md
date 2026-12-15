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

To see the whole patch, diff this directory against the registry copy:

```sh
diff -ru ~/.cargo/registry/src/*/songbird-0.6.0 vendor/songbird
```

**Dropping it.** Upstream's `current` and `next` branches still had the bug on
2026-11-27, and 0.6.1 is no different. Once a release fixes it, delete this
directory and the `[patch.crates-io]` entry, and upgrade. The drop counter
goes with it (remove `register_dave_drops` in `fbi-agent/src/metrics/otel.rs`)
unless upstream has a way to count drops by then, or the counter alone is
judged worth a vendored copy.
`scripts/check-upstream-pins.sh` flags each songbird release. Before then,
moving to a newer songbird means vendoring that release again and reapplying
the patch.
