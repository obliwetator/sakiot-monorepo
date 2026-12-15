//! Recorder actor: owns per-channel recording state and processes commands
//! sent from the voice receiver event handlers.
//!
//! Split by concern:
//! - [`handle`]: the cloneable handle, command types, and queue accounting
//! - [`lifecycle`]: opening, writing, heartbeating, and finalizing recordings
//! - [`link`]: the voice connection state machine (handoffs, reconnect windows)
//! - [`policy`]: channel-exclusion suspension and the speakers to reopen
//! - [`opt_out`]: speakers skipped because they opted out of recording
//! - [`recovery`]: pause/resume, disconnect recovery, deadlines, stale reaping
//! - [`packets`]: RTP payload extraction and disconnect command mapping
//! - [`env`]: the narrow Discord client surface the actor depends on

mod env;
mod handle;
mod lifecycle;
mod link;
mod opt_out;
mod packets;
mod policy;
mod recovery;

#[cfg(test)]
mod tests;

pub(super) use env::RecorderEnv;
pub(super) use handle::{RecorderCommand, RecorderHandle, VoicePacket};
pub(super) use packets::{disconnect_command, extract_opus_payload};

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64},
    },
    time::Duration,
};

use serenity::model::id::{ChannelId, GuildId};
use sqlx::{Pool, Postgres};
use tokio::sync::{mpsc, watch};

use link::{Link, PlannedHandoff};
use opt_out::OptedOutSpeakers;
use policy::RecordingPolicy;

use super::{
    recordings::{RecorderStats, Recordings},
    state::VoiceEventType,
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const REAPER_INTERVAL: Duration = Duration::from_secs(60);
const DEADLINE_INTERVAL: Duration = Duration::from_secs(1);

fn timestamp(at_ms: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp_millis(at_ms).unwrap_or_else(chrono::Utc::now)
}

struct RecorderActor {
    pool: Pool<Postgres>,
    env: RecorderEnv,
    guild_id: GuildId,
    channel_id: ChannelId,
    metrics: Arc<crate::BotMetrics>,
    guild_metrics: Arc<crate::GuildRecordingMetrics>,
    channel_metrics: Arc<crate::GuildRecordingMetrics>,
    runtime: Option<Arc<crate::runtime::RuntimeState>>,
    recording_owner_instance_id: String,
    /// This actor's row in `recorder_heartbeats`. Every file it creates
    /// carries it, and a file is live only while this row is fresh, so a
    /// restarted process (same instance id, new actors) never keeps the old
    /// process's files alive.
    recorder_id: String,
    /// Recordings whose row failed to finalize. Retried on every heartbeat:
    /// otherwise a recording stays live while this actor runs and is later
    /// reaped without its length.
    unfinalized: Vec<lifecycle::Unfinalized>,
    stats: Arc<RecorderStats>,
    recordings: Recordings,
    link: Link,
    current_channel_id: Arc<AtomicU64>,
    /// Shared with [`RecorderHandle`]: set as soon as this actor commits to
    /// exiting, so `get_or_create` waits for termination instead of handing the
    /// dying actor to a reconnect.
    stopping: Arc<AtomicBool>,
    has_afk_channel: bool,
    pending_cap_seconds: i64,
    policy: RecordingPolicy,
    opted_out: OptedOutSpeakers,
    /// Registry entry for this guild; the actor removes itself on exit so a
    /// later reconnect starts with fresh state. `None` for unregistered actors.
    registry: Option<Arc<super::RecordingCoordinatorRegistry>>,
    /// Stable identity prevents an exiting actor from removing a newer
    /// registry generation after a panic/recovery race.
    actor_id: Arc<()>,
}

impl RecorderActor {
    fn lease_valid(&self) -> bool {
        self.runtime
            .as_ref()
            .is_none_or(|rt| rt.lease_fresh(self.guild_id))
    }

    async fn run(
        mut self,
        mut rx: mpsc::Receiver<RecorderCommand>,
        mut shutdown_rx: watch::Receiver<Option<i64>>,
        terminated_tx: watch::Sender<bool>,
    ) {
        let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
        let mut reaper = tokio::time::interval(REAPER_INTERVAL);
        let mut deadlines = tokio::time::interval(DEADLINE_INTERVAL);

        let mut release_after_timeout = false;
        while self.lease_valid() {
            tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    let at_ms = if changed.is_ok() {
                        (*shutdown_rx.borrow()).unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
                    } else {
                        chrono::Utc::now().timestamp_millis()
                    };
                    if self.lease_valid() { self.handle_voice_session_ended(at_ms).await; }
                    break;
                }
                command = rx.recv() => {
                    let Some(command) = command else {
                        self.handle_voice_session_ended(chrono::Utc::now().timestamp_millis())
                            .await;
                        break;
                    };
                    self.handle_command(command).await;
                }
                _ = heartbeat.tick() => {
                    self.retry_unfinalized().await;
                    self.heartbeat_recorder().await;
                }
                _ = reaper.tick() => {
                    self.reap_stale_users().await;
                }
                _ = deadlines.tick() => {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    if let Some(at_ms) = self.handle_deadlines(now_ms).await {
                        release_after_timeout = true;
                        if self.lease_valid() { self.handle_voice_session_ended(at_ms).await; }
                        break;
                    }
                }
            }
        }

        self.stopping
            .store(true, std::sync::atomic::Ordering::Release);
        if self.lease_valid() {
            self.finalize_all_active_recordings(VoiceEventType::WriterClose, chrono::Utc::now())
                .await;
            self.retry_unfinalized().await;
        }
        if release_after_timeout
            && let Some(runtime) = &self.runtime
            && let Err(err) =
                crate::deployment::release_voice_session(&self.pool, runtime, self.guild_id).await
        {
            tracing::warn!(error=%err,"could not release expired voice session");
        }
        self.end_recorder().await;
        self.recordings.clear();
        self.remove_from_registry().await;
        terminated_tx.send_replace(true);
    }

    async fn handle_command(&mut self, command: RecorderCommand) {
        match command {
            RecorderCommand::SpeakingState { user_id, ssrc } => {
                self.handle_speaking_state_update(user_id, ssrc).await;
            }
            RecorderCommand::VoiceTick {
                at_ms,
                packets,
                silence_ticks,
            } => {
                let started = std::time::Instant::now();
                self.handle_voice_tick(at_ms, packets, silence_ticks).await;
                self.metrics
                    .track_voice_tick("record", started.elapsed().as_secs_f64());
            }
            RecorderCommand::ClientDisconnect { user_id, at_ms } => {
                self.handle_client_disconnect(user_id, at_ms).await;
            }
            RecorderCommand::DriverDisconnected {
                should_count_disconnect,
                recoverable,
                finalize_empty_channel,
                at_ms,
            } => {
                self.handle_driver_disconnect(
                    should_count_disconnect,
                    recoverable,
                    finalize_empty_channel,
                    at_ms,
                )
                .await;
            }
            RecorderCommand::DriverConnected {
                reconnect,
                channel_id,
                at_ms,
            } => {
                self.handle_driver_connected(reconnect, channel_id, at_ms)
                    .await;
            }
            RecorderCommand::BeginHandoff {
                from_channel_id,
                to_channel_id,
                has_afk_channel,
                pending_cap_seconds,
            } => {
                self.has_afk_channel = has_afk_channel;
                self.pending_cap_seconds = pending_cap_seconds;
                self.link.begin_handoff(PlannedHandoff {
                    from_channel_id,
                    to_channel_id,
                });
            }
            RecorderCommand::CancelHandoff => {
                self.link.cancel_handoff();
            }
            RecorderCommand::CompleteHandoff {
                channel_id,
                connected_at_ms,
                has_afk_channel,
                pending_cap_seconds,
            } => {
                self.has_afk_channel = has_afk_channel;
                self.pending_cap_seconds = pending_cap_seconds;
                self.complete_handoff(channel_id, connected_at_ms).await;
            }
            RecorderCommand::UserVoiceTransition {
                user_id,
                old_channel_id,
                new_channel_id,
                afk_channel_id,
                at_ms,
            } => {
                self.handle_user_voice_transition(
                    user_id,
                    old_channel_id,
                    new_channel_id,
                    afk_channel_id,
                    at_ms,
                )
                .await;
            }
        }
    }
}
