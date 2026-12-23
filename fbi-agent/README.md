# fbi-agent

The Discord bot: the only component that talks to Discord. It joins voice
channels and records them, handles slash commands, keeps the guild cache and
member/presence projections in PostgreSQL, and serves the `Jammer` and `Admin`
gRPC services. How it fits with the other components is in
[architecture](../docs/architecture.md).

Recording is on by default. A member stops it for themselves in one server
with `/recording opt-out` (or the web app's account menu) and resumes with
`/recording opt-in`; open recordings close within a second and earlier ones are
kept. Each member is told once per server, the first time they are recorded
there (see "Recording controls" in [architecture](../docs/architecture.md)).

Every `/recording` subcommand takes an optional `server`, offered from the
servers the member shares with the bot, so the command also works in a direct
message. Left empty it means the server it was typed in. A change aimed at any
other server asks for confirmation first. `private`, `shared` and `status` also
offer servers the member has left, where recordings of them remain.

## Configuration

`DISCORD_TOKEN` and `APPLICATION_ID` name the Discord application the agent
runs as (`src/config.rs`). Each environment's file sets its own: production
the RELEASE bot, staging and local development the DEBUG bot. The default
gRPC address is `[::1]:50052`; `GRPC_ADDR` overrides it. The agent refuses to
start without `FBI_AGENT_REGISTRY_SECRET`, in every build; `cargo dev`
generates one for local development.

## Releases and draining

Deployed bots run as pods. Kubernetes starts the new one, which takes no work
until it is [admitted](#bot-admission), and then sends the old one SIGTERM. The
old one takes no new calls and exits when its last call ends, after 23 h 30 min
at most. A pod that crashes restarts in place and takes its own call over.

### Under systemd

Only the [fallback](../ops/SYSTEMD_FALLBACK.md) still runs this way. Each release
runs as its own unit, `sakiot-fbi-agent@<release_id>.service`
(`sakiot-staging-fbi-agent@...` on staging), from its own directory:

```text
/srv/sakiot/releases/<release_id>/fbi-agent/fbi_agent
/srv/sakiot/releases/<release_id>/fbi-agent/service.env
```

The deploy engine writes `service.env` with `BOT_ROLE`, `BOT_INSTANCE_ID`,
`RELEASE_ID`, a unique loopback `GRPC_ADDR`, `SAKIOT_DATA_DIR`, and
`DRAIN_TIMEOUT_SECONDS=0`, which makes a draining instance wait as long as its
voice connections last.

The systemd deploy engine requests a drain of the incumbent and starts the
replacement. It checks `Admin.GetDrainStatus` up to 30 times at one-second
intervals. The replacement reports unavailable until admitted. On failure the
engine stops the failed replacement and cancels the old drain. The previous
unit resumes admission on its next successful heartbeat. The units use
`Restart=on-failure` and `TimeoutStopSec=infinity`. Only the newest active
release is enabled on boot.

## Bot admission

The pods set `BOT_RUNTIME=k3s`. It defaults to `systemd`, which local
development and the fallback use.

- In `k3s` mode supply the downward API values `POD_UID`, `POD_NAME` and
  `POD_IP`, the release identifier `RELEASE_ID`, the bot image source revision
  `IMAGE_REVISION`, the shared root `SAKIOT_DATA_DIR` with
  `voice_recordings/` mounted and writable, and `FBI_AGENT_REGISTRY_SECRET`. Set `GRPC_ADDR` to
  the pod IP or the matching wildcard with a fixed port. The bot advertises
  the pod IP. Every process gets a new ID combining pod UID and a random UUID.
  A process that starts in a pod first stops the pod's crashed ones, so it can
  take over their calls at once. A bot in another pod still has to wait for
  their leases to expire.
- Readiness requires a connected Discord Gateway, initialized guild cache,
  bound gRPC server, writable recording storage and a committed heartbeat.
  An eligible incumbent adds 120 continuous healthy seconds for a new pod.
  A failed check resets that interval. A successful lookup showing no
  incumbent allows immediate activation. The initial pod heartbeat loop
  has a 600-second startup deadline. Systemd skips the 120-second wait.
- Probe the empty service name on `grpc.health.v1.Health`. The probe is open
  for Kubernetes. Admin and Jammer still require the internal secret in
  deployed builds. Draining and warming instances report `NOT_SERVING`.
- On SIGTERM, new claims close first. The bot waits for in-flight joins and
  owned calls, then flushes recordings. A pod cannot cancel its drain.
  `DRAIN_TIMEOUT_SECONDS` defaults to 84600 in pods and accepts 1 through
  84600. Give pods 86400 seconds of termination grace. Systemd accepts
  zero for an unlimited drain.
- Every ten seconds the bot renews confirmed calls and joins in progress
  for up to 45 seconds. Leases expire after 120 seconds. The local recorder
  stops writing after 110 seconds without confirmation. Reconciliation runs
  on activation and every minute. Recovery can leave a gap in the audio.
- Web jams and guild interactions follow live lease ownership, including
  drains. A unique Discord interaction ID claim precedes each response.
  A crash after claiming can lose the action. A new user interaction can
  retry it. The leader prunes claims older than one day.
- The oldest eligible instance registers global commands, updates shared
  guild caches and performs shared cleanup. Election runs on each heartbeat.
  Legacy active rows with a null admission flag remain eligible except for
  the web load-test simulator (`loadtest-agent-<port>`). Its heartbeat keeps
  fixtures live without delaying bot startup or competing for leadership.
- The member and voice presence projections follow ownership instead: an
  instance keeps writing the guilds it claimed in `guild_projection_state`,
  even while draining, until the new release claims them from a complete
  snapshot. A draining instance never claims, and a cancelled drain refreshes
  and reclaims every guild (`src/projections.rs`).

## Recording continuity after a restart

If a recorder exits mid-call, each participant's first new writer can append
to their original session. The link, stamps and time offsets stay valid. The
dashboard shows **Recording interrupted by restart** over the gap. Playback,
downloads and mixes keep the elapsed time as silence. Audio sent while no
recorder was listening cannot be recovered.

Apply the additive `20261220000000` migration before deploying the bot.
Each new fragment stores a SHA-256 digest of the guild, participant and
Discord voice session ID. The raw voice session ID stays in the bot. Older
fragments have no digest and cannot establish continuity across a restart.

The bot checks the current voice lease, channel exclusions and user opt-out
before opening a fragment. Restart recovery requires the latest interrupted
session, the same guild, participant, channel and voice connection, a readable
local Ogg tail, and a positive gap of at most five minutes. The window allows
for lease expiry and startup. A different connection or insufficient evidence
keeps visits separate. Normal handoffs use their existing pending-session
rules. Deleted sessions stay closed. While the previous writer still looks
live, which lasts two minutes after a crash, recording continues in the open
session at once and without a measured gap.

The last complete Ogg page supplies the end of the recovered audio even if
the writer died mid-page. The new fragment starts at its own timestamp. One
`restart` gap and one `recording_restart` timeline event commit with it.
The bot does not rewrite the original Ogg file.
