use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use serenity::model::id::{ChannelId, GuildId};
use sqlx::{Pool, Postgres};
use tokio::sync::{mpsc, watch};
use tracing::warn;

use super::{RecorderActor, RecorderEnv};
use crate::events::voice_receiver::recordings::{RecorderStats, Recordings};

/// Commands waiting for the actor, nearly all of them voice ticks. Its
/// database calls run on its own loop, so a stalled one holds up every tick,
/// and a tick that does not fit is lost audio. This holds about 41 s of ticks,
/// longer than a call can wait for a connection (`ACQUIRE_TIMEOUT`). Waiting
/// ticks cost a few hundred bytes per speaker, and are written only after the
/// stalled check has answered, so a stall never records against a stale policy.
pub(super) const COMMAND_CAPACITY: usize = 2048;
const CONTROL_SEND_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub(in crate::events::voice_receiver) struct RecorderHandle {
    tx: mpsc::Sender<RecorderCommand>,
    stats: Arc<RecorderStats>,
    metrics: Arc<crate::BotMetrics>,
    guild_metrics: Arc<crate::GuildRecordingMetrics>,
    channel_metrics: Arc<crate::GuildRecordingMetrics>,
    current_channel_id: Arc<AtomicU64>,
    actor_id: Arc<()>,
    stopping: Arc<AtomicBool>,
    /// Ticks the bounded queue refused since the last delivery; the next
    /// delivered tick replays them as silence to keep the recording aligned.
    dropped_ticks: Arc<AtomicU32>,
    shutdown_tx: watch::Sender<Option<i64>>,
    terminated_rx: watch::Receiver<bool>,
}

impl RecorderHandle {
    pub(in crate::events::voice_receiver) async fn new(
        pool: Pool<Postgres>,
        env: RecorderEnv,
        guild_id: GuildId,
        channel_id: ChannelId,
        metrics: Arc<crate::BotMetrics>,
        registry: Option<Arc<super::super::RecordingCoordinatorRegistry>>,
    ) -> Self {
        let guild_metrics = metrics.guild_metrics(guild_id.get());
        let channel_metrics = metrics.channel_metrics(guild_id.get(), channel_id.get());
        let runtime = env
            .data
            .read()
            .await
            .get::<crate::runtime::RuntimeStateKey>()
            .cloned();
        let recording_owner_instance_id = runtime
            .as_ref()
            .map(|runtime| runtime.config().instance_id.clone())
            .unwrap_or_else(|| format!("{}-{}", crate::config::SERVICE_NAME, std::process::id()));
        let stats = Arc::new(RecorderStats::default());
        let current_channel_id = Arc::new(AtomicU64::new(channel_id.get()));
        let actor_id = Arc::new(());
        let stopping = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel(COMMAND_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(None);
        let (terminated_tx, terminated_rx) = watch::channel(false);
        let actor = RecorderActor {
            pool,
            env,
            guild_id,
            channel_id,
            metrics: metrics.clone(),
            guild_metrics: guild_metrics.clone(),
            channel_metrics: channel_metrics.clone(),
            runtime,
            recording_owner_instance_id,
            recorder_id: uuid::Uuid::new_v4().to_string(),
            unfinalized: Vec::new(),
            stats: stats.clone(),
            recordings: Recordings::new(stats.clone()),
            link: super::Link::default(),
            current_channel_id: current_channel_id.clone(),
            stopping: Arc::clone(&stopping),
            has_afk_channel: false,
            pending_cap_seconds: crate::database::logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
            policy: super::RecordingPolicy::new(stats.clone()),
            opted_out: super::OptedOutSpeakers::default(),
            registry,
            actor_id: Arc::clone(&actor_id),
        };
        tokio::spawn(actor.run(rx, shutdown_rx, terminated_tx));

        Self {
            tx,
            stats,
            metrics,
            guild_metrics,
            channel_metrics,
            current_channel_id,
            actor_id,
            stopping,
            dropped_ticks: Arc::new(AtomicU32::new(0)),
            shutdown_tx,
            terminated_rx,
        }
    }

    pub(in crate::events::voice_receiver) fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(in crate::events::voice_receiver) fn same_actor(&self, actor_id: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.actor_id, actor_id)
    }

    pub(in crate::events::voice_receiver) fn actor_id(&self) -> Arc<()> {
        Arc::clone(&self.actor_id)
    }

    /// Requests actor shutdown through an unbounded watch signal. Terminal
    /// delivery must not compete with the bounded packet/control queue.
    pub(in crate::events::voice_receiver) fn request_shutdown(&self, at_ms: i64) {
        self.stopping.store(true, Ordering::Release);
        self.guild_metrics
            .recorder_queue_depth
            .store(0, Ordering::Relaxed);
        self.shutdown_tx.send_replace(Some(at_ms));
    }

    /// Waits until cleanup completed, or until the actor task disappeared.
    /// A dropped sender means the task panicked; registry cleanup can still
    /// remove its dead handle and permit a fresh actor.
    pub(in crate::events::voice_receiver) async fn wait_terminated(&self) {
        let mut terminated_rx = self.terminated_rx.clone();
        if *terminated_rx.borrow() {
            return;
        }
        let _ = terminated_rx.wait_for(|terminated| *terminated).await;
    }

    pub(in crate::events::voice_receiver) fn stats(&self) -> &RecorderStats {
        &self.stats
    }

    pub(in crate::events::voice_receiver) fn current_channel_id(&self) -> ChannelId {
        ChannelId::new(self.current_channel_id.load(Ordering::Relaxed).max(1))
    }

    pub(in crate::events::voice_receiver) async fn send_control(&self, command: RecorderCommand) {
        match tokio::time::timeout(CONTROL_SEND_TIMEOUT, self.tx.send(command)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => warn!("recorder actor closed before control event was delivered"),
            Err(_) => {
                warn!(
                    timeout_ms = CONTROL_SEND_TIMEOUT.as_millis() as u64,
                    "recorder control event timed out"
                );
            }
        }
    }

    /// The songbird event handler's share of a voice tick, and the RTP bytes
    /// it carried.
    pub(in crate::events::voice_receiver) fn observe_tick_receive(
        &self,
        elapsed: std::time::Duration,
        rtp_bytes: u64,
    ) {
        self.metrics
            .track_voice_tick("receive", elapsed.as_secs_f64());
        self.metrics.track_voice_rtp_bytes(rtp_bytes);
    }

    pub(in crate::events::voice_receiver) fn try_send_tick(
        &self,
        at_ms: i64,
        packets: Vec<VoicePacket>,
    ) {
        let packet_count = packets.len();
        // Ticks dropped since the last delivery. The recorder advances every
        // active user by exactly one frame per tick, so a dropped tick has to
        // be replayed as silence or every later frame shifts earlier than its
        // wall-clock timestamp.
        let owed = self.dropped_ticks.swap(0, Ordering::Relaxed);
        // The whole debt belongs before this packet. The actor chunks the
        // writes and yields between chunks without moving silence past audio.
        match self.tx.try_send(RecorderCommand::VoiceTick {
            at_ms,
            packets,
            silence_ticks: owed,
        }) {
            Ok(()) => self.guild_metrics.recorder_queue_depth.store(
                (COMMAND_CAPACITY - self.tx.capacity()) as u32,
                Ordering::Relaxed,
            ),
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Put the whole debt back, plus this tick, for the next
                // delivery.
                self.dropped_ticks
                    .fetch_add(owed.saturating_add(1), Ordering::Relaxed);
                let drop_count =
                    voice_tick_drop_count(self.stats.active_user_count(), packet_count);
                self.metrics.track_audio_packets_dropped(
                    &self.guild_metrics,
                    &self.channel_metrics,
                    drop_count,
                );
                warn!(
                    drop_count,
                    outstanding_ticks = owed,
                    "recorder voice tick dropped because actor queue is full"
                );
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                warn!("recorder actor closed before voice tick was delivered");
            }
        }
    }
}

#[derive(Debug)]
pub(in crate::events::voice_receiver) struct VoicePacket {
    pub(in crate::events::voice_receiver) ssrc: u32,
    pub(in crate::events::voice_receiver) opus: Vec<u8>,
    /// Peak of the audio songbird decoded from `opus`, for the waveform.
    pub(in crate::events::voice_receiver) peak: sakiot_peaks::FramePeak,
}

#[derive(Debug)]
pub(in crate::events::voice_receiver) enum RecorderCommand {
    SpeakingState {
        user_id: Option<u64>,
        ssrc: u32,
    },
    VoiceTick {
        at_ms: i64,
        packets: Vec<VoicePacket>,
        /// Dropped ticks this delivery compensates for, written as silence.
        silence_ticks: u32,
    },
    ClientDisconnect {
        user_id: u64,
        at_ms: i64,
    },
    DriverDisconnected {
        should_count_disconnect: bool,
        recoverable: bool,
        finalize_empty_channel: bool,
        at_ms: i64,
    },
    DriverConnected {
        reconnect: bool,
        channel_id: ChannelId,
        at_ms: i64,
    },
    BeginHandoff {
        from_channel_id: ChannelId,
        to_channel_id: Option<ChannelId>,
        has_afk_channel: bool,
        pending_cap_seconds: i64,
    },
    CancelHandoff,
    CompleteHandoff {
        channel_id: ChannelId,
        connected_at_ms: i64,
        has_afk_channel: bool,
        pending_cap_seconds: i64,
    },
    UserVoiceTransition {
        user_id: u64,
        old_channel_id: Option<ChannelId>,
        new_channel_id: Option<ChannelId>,
        afk_channel_id: Option<ChannelId>,
        at_ms: i64,
    },
}

fn voice_tick_drop_count(active_user_count: usize, packet_count: usize) -> u64 {
    active_user_count.max(packet_count).max(1) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovered_packet_carries_all_dropped_ticks_before_its_audio() {
        let (tx, mut rx) = mpsc::channel(1);
        let (shutdown_tx, _) = watch::channel(None);
        let (_, terminated_rx) = watch::channel(false);
        let metrics = Arc::new(crate::BotMetrics::default());
        let handle = RecorderHandle {
            tx,
            stats: Arc::new(RecorderStats::default()),
            guild_metrics: metrics.guild_metrics(1),
            channel_metrics: metrics.channel_metrics(1, 1),
            metrics,
            current_channel_id: Arc::new(AtomicU64::new(1)),
            actor_id: Arc::new(()),
            stopping: Arc::new(AtomicBool::new(false)),
            dropped_ticks: Arc::new(AtomicU32::new(0)),
            shutdown_tx,
            terminated_rx,
        };
        handle.try_send_tick(0, vec![]);
        for tick in 1..=300 {
            handle.try_send_tick(tick * 20, vec![]);
        }
        rx.recv().await.unwrap();
        handle.try_send_tick(
            6_020,
            vec![VoicePacket {
                ssrc: 1,
                opus: vec![42],
                peak: sakiot_peaks::FramePeak::SILENT,
            }],
        );
        let RecorderCommand::VoiceTick {
            at_ms,
            packets,
            silence_ticks,
        } = rx.recv().await.unwrap()
        else {
            panic!("expected recovered voice tick");
        };
        assert_eq!(at_ms, 6_020);
        assert_eq!(silence_ticks, 300);
        assert_eq!(handle.dropped_ticks.load(Ordering::Relaxed), 0);
        assert_eq!(
            super::super::lifecycle::tick_writes(Some(&packets[0]), silence_ticks),
            vec![
                super::super::lifecycle::TickWrite::Silence(300),
                super::super::lifecycle::TickWrite::Packet(&[42], sakiot_peaks::FramePeak::SILENT),
            ],
        );
    }

    #[test]
    fn voice_tick_drop_count_uses_largest_available_signal() {
        assert_eq!(voice_tick_drop_count(0, 0), 1);
        assert_eq!(voice_tick_drop_count(3, 0), 3);
        assert_eq!(voice_tick_drop_count(1, 4), 4);
    }
}
