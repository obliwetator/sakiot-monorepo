//! Run-level regression tests for [`RecorderActor`].
//!
//! These drive the real run loop against a [`RecorderEnv`] built from an empty
//! cache and a dummy HTTP client, so they need neither a live Discord gateway
//! nor a database: queries go to an already-closed pool and fail immediately. They exist because the actor used to be untestable, which is
//! why a teardown that awaited its own termination shipped unnoticed. Where a
//! test needs state the handle cannot reach, such as an open writer, it seeds a
//! [`detached_actor`] and calls the handler directly.

use std::io::BufWriter;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use serenity::{
    model::id::{ChannelId, GuildId},
    prelude::{RwLock, TypeMap},
};
use sqlx::postgres::{PgPool, PgPoolOptions};
use tokio::sync::{mpsc, watch};

use super::handle::COMMAND_CAPACITY;
use super::{RecorderActor, RecorderCommand, RecorderEnv, RecorderHandle};
use crate::events::ogg_opus_writer::OggOpusWriter;
use crate::events::recording_writer::RecordingWriter;
use crate::events::voice::coordinator::{VoiceCoordinatorRegistry, VoiceCoordinatorRegistryKey};
use crate::events::voice_receiver::{
    RecordingCoordinatorRegistry, RecordingCoordinatorRegistryKey,
    recordings::{RecorderStats, Recordings},
    state::{UserRecording, VoiceEventType},
};

const GUILD_BASE: u64 = 9_000_000_000_000_000;
const TERMINATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Never connected; only [`closed_pool`] hands it out.
fn lazy_pool() -> PgPool {
    PgPoolOptions::new()
        .connect_lazy("postgres://postgres:password@127.0.0.1:54320/sakiot_rouvas")
        .expect("lazy pool construction does not connect")
}

/// A pool that is already closed, so every query fails immediately and
/// deterministically. Departure bookkeeping (pausing sessions, recording voice
/// events) and the policy check both query the database; an open lazy pool
/// would instead retry an unreachable server past every test deadline, and
/// against a reachable one the tests would depend on its state.
async fn closed_pool() -> PgPool {
    let pool = lazy_pool();
    pool.close().await;
    pool
}

/// Polls until `predicate` holds so tests do not race the actor's command loop.
async fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + TERMINATION_TIMEOUT;
    while !predicate() {
        assert!(
            std::time::Instant::now() < deadline,
            "condition was not reached before the deadline"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Spawns a *registered* actor. Registration matters: teardown reaches the
/// actor through the registry, so an unregistered actor cannot reproduce the
/// self-await this suite exists to guard.
async fn spawn_with_pool(
    data: &Arc<RwLock<TypeMap>>,
    metrics: Arc<crate::BotMetrics>,
    guild: u64,
    channel: u64,
    pool: PgPool,
) -> RecorderHandle {
    let registry = Arc::new(RecordingCoordinatorRegistry::default());
    {
        let mut data_write = data.write().await;
        data_write.insert::<RecordingCoordinatorRegistryKey>(Arc::clone(&registry));
    }

    registry
        .get_or_create(
            pool,
            RecorderEnv::for_test(Arc::clone(data)),
            GuildId::new(guild),
            ChannelId::new(channel),
            metrics,
        )
        .await
}

async fn spawn(
    data: &Arc<RwLock<TypeMap>>,
    metrics: Arc<crate::BotMetrics>,
    guild: u64,
) -> RecorderHandle {
    spawn_with_pool(data, metrics, guild, 1, closed_pool().await).await
}

/// An actor for channel 1 that is never spawned, so a test can seed its state
/// and call its handlers directly.
fn detached_actor(guild: u64, metrics: Arc<crate::BotMetrics>, pool: PgPool) -> RecorderActor {
    let stats = Arc::new(RecorderStats::default());
    let guild_metrics = metrics.guild_metrics(guild);
    let channel_metrics = metrics.channel_metrics(guild, 1);
    RecorderActor {
        pool,
        env: RecorderEnv::for_test(Arc::new(RwLock::new(TypeMap::new()))),
        guild_id: GuildId::new(guild),
        channel_id: ChannelId::new(1),
        metrics,
        guild_metrics,
        channel_metrics,
        runtime: None,
        recording_owner_instance_id: "test-instance".to_string(),
        recorder_id: "test-recorder".to_string(),
        unfinalized: Vec::new(),
        stats: Arc::clone(&stats),
        recordings: Recordings::new(Arc::clone(&stats)),
        link: super::Link::default(),
        current_channel_id: Arc::new(AtomicU64::new(1)),
        stopping: Arc::new(AtomicBool::new(false)),
        has_afk_channel: false,
        pending_cap_seconds: crate::database::logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
        policy: super::RecordingPolicy::new(stats),
        opted_out: super::OptedOutSpeakers::default(),
        registry: None,
        actor_id: Arc::new(()),
    }
}

/// A recoverable disconnect whose 60 s deadline is already in the past, so the
/// next one-second deadline tick tears the session down.
async fn backdated_recoverable_disconnect(handle: &RecorderHandle) {
    let at_ms = chrono::Utc::now().timestamp_millis() - 600_000;
    handle
        .send_control(RecorderCommand::DriverDisconnected {
            should_count_disconnect: true,
            recoverable: true,
            finalize_empty_channel: false,
            at_ms,
        })
        .await;
}

#[tokio::test]
async fn recoverable_disconnect_timeout_terminates_the_actor() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let metrics = Arc::new(crate::BotMetrics::default());
    let handle = spawn(&data, Arc::clone(&metrics), GUILD_BASE + 1).await;

    backdated_recoverable_disconnect(&handle).await;

    tokio::time::timeout(TERMINATION_TIMEOUT, handle.wait_terminated())
        .await
        .expect("the actor must terminate after a recoverable disconnect times out");

    assert!(handle.is_stopping());
    assert_eq!(metrics.recovery_teardowns.load(Ordering::Relaxed), 1);
    assert_eq!(
        metrics
            .recovery_teardown_manager_missing
            .load(Ordering::Relaxed),
        1,
        "an absent Songbird manager must be counted, not silently ignored"
    );
}

#[tokio::test]
async fn teardown_with_an_empty_songbird_manager_also_terminates() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    {
        let mut data_write = data.write().await;
        data_write.insert::<songbird::SongbirdKey>(songbird::Songbird::serenity());
    }
    let metrics = Arc::new(crate::BotMetrics::default());
    let handle = spawn(&data, Arc::clone(&metrics), GUILD_BASE + 2).await;

    backdated_recoverable_disconnect(&handle).await;

    tokio::time::timeout(TERMINATION_TIMEOUT, handle.wait_terminated())
        .await
        .expect("the actor must terminate when the manager holds no call");

    assert_eq!(metrics.recovery_teardowns.load(Ordering::Relaxed), 1);
    assert_eq!(
        metrics
            .recovery_teardown_manager_missing
            .load(Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn reconnect_after_shutdown_gets_a_fresh_actor() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let metrics = Arc::new(crate::BotMetrics::default());
    let registry = Arc::new(RecordingCoordinatorRegistry::default());
    let guild = GuildId::new(GUILD_BASE + 3);

    let first = registry
        .get_or_create(
            closed_pool().await,
            RecorderEnv::for_test(Arc::clone(&data)),
            guild,
            ChannelId::new(1),
            Arc::clone(&metrics),
        )
        .await;
    let first_id = first.actor_id();

    first.request_shutdown(0);
    tokio::time::timeout(TERMINATION_TIMEOUT, first.wait_terminated())
        .await
        .expect("the actor must terminate on shutdown");

    let second = registry
        .get_or_create(
            closed_pool().await,
            RecorderEnv::for_test(Arc::clone(&data)),
            guild,
            ChannelId::new(1),
            metrics,
        )
        .await;

    assert!(
        !second.same_actor(&first_id),
        "a reconnect must not be handed the terminated actor"
    );
}

/// The deadlock's worst symptom was not just a stuck actor: teardown holds the
/// guild's operation mutex, so every later voice operation for that guild
/// blocked behind it forever.
#[tokio::test]
async fn actor_exit_releases_the_guild_operation_lock() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let coordinators = Arc::new(VoiceCoordinatorRegistry::default());
    {
        let mut data_write = data.write().await;
        data_write.insert::<VoiceCoordinatorRegistryKey>(Arc::clone(&coordinators));
    }
    let metrics = Arc::new(crate::BotMetrics::default());
    let guild = GUILD_BASE + 4;
    let handle = spawn(&data, metrics, guild).await;

    backdated_recoverable_disconnect(&handle).await;

    tokio::time::timeout(TERMINATION_TIMEOUT, handle.wait_terminated())
        .await
        .expect("the actor must terminate after a recoverable disconnect times out");

    let coordinator = coordinators.guild(GuildId::new(guild));
    let _guard = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        coordinator.operation.lock(),
    )
    .await
    .expect("teardown must release the per-guild operation lock when the actor exits");
}

/// A policy check that cannot reach the database must fail closed for privacy
/// *without* killing the recorder actor: terminating it left the guild's
/// Songbird receiver attached to a dead handle, so recording could not resume
/// until the call was torn down and rejoined from scratch.
#[tokio::test]
async fn policy_check_failure_suspends_recording_without_killing_the_actor() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let metrics = Arc::new(crate::BotMetrics::default());
    let handle = spawn_with_pool(
        &data,
        Arc::clone(&metrics),
        GUILD_BASE + 5,
        1,
        closed_pool().await,
    )
    .await;

    handle.try_send_tick(chrono::Utc::now().timestamp_millis(), vec![]);

    wait_until(|| handle.stats().policy_suspended()).await;
    assert_eq!(
        metrics.recording_policy_suspensions.load(Ordering::Relaxed),
        1
    );
    assert!(
        !handle.is_stopping(),
        "a policy violation must not stop the actor"
    );
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(200),
            handle.wait_terminated()
        )
        .await
        .is_err(),
        "the actor must stay alive after a failed policy check"
    );
}

#[tokio::test]
async fn policy_suspension_is_idempotent_and_the_actor_still_terminates() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let metrics = Arc::new(crate::BotMetrics::default());
    let handle = spawn_with_pool(
        &data,
        Arc::clone(&metrics),
        GUILD_BASE + 6,
        1,
        closed_pool().await,
    )
    .await;

    let now = chrono::Utc::now().timestamp_millis();
    handle.try_send_tick(now, vec![]);
    wait_until(|| handle.stats().policy_suspended()).await;

    handle.try_send_tick(now + 2_000, vec![]);
    handle.try_send_tick(now + 4_000, vec![]);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        metrics.recording_policy_suspensions.load(Ordering::Relaxed),
        1,
        "an already-suspended actor must not count a second suspension"
    );

    handle.request_shutdown(now + 5_000);
    tokio::time::timeout(TERMINATION_TIMEOUT, handle.wait_terminated())
        .await
        .expect("a suspended actor must still terminate on shutdown");
}

/// An externally moved bot produces no planned handoff. The driver's own
/// connect event is the only authoritative source for the channel it is in,
/// and the recorder's policy checks and fragment metadata depend on it.
#[tokio::test]
async fn driver_connect_repoints_the_recorder_to_the_actual_channel() {
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let metrics = Arc::new(crate::BotMetrics::default());
    let handle = spawn_with_pool(&data, metrics, GUILD_BASE + 7, 1, closed_pool().await).await;

    assert_eq!(handle.current_channel_id(), ChannelId::new(1));
    handle
        .send_control(RecorderCommand::DriverConnected {
            reconnect: false,
            channel_id: ChannelId::new(99),
            at_ms: chrono::Utc::now().timestamp_millis(),
        })
        .await;

    wait_until(|| handle.current_channel_id() == ChannelId::new(99)).await;
}

/// End-to-end policy round trip against a real database: an excluded channel
/// suspends recording while the actor stays alive, and removing the exclusion
/// resumes it in the same call.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn excluded_channel_suspends_and_reenabling_resumes_without_terminating(pool: PgPool) {
    let guild = GUILD_BASE + 8;
    let channel = 4_242_u64;
    sqlx::query(
        "INSERT INTO guild_recording_policy (guild_id, excluded_channel_ids) VALUES ($1, ARRAY[$2::bigint])",
    )
    .bind(guild as i64)
    .bind(channel as i64)
    .execute(&pool)
    .await
    .expect("policy seed");

    let data = Arc::new(RwLock::new(TypeMap::new()));
    let metrics = Arc::new(crate::BotMetrics::default());
    let handle = spawn_with_pool(&data, metrics, guild, channel, pool.clone()).await;

    let now = chrono::Utc::now().timestamp_millis();
    handle.try_send_tick(now, vec![]);
    wait_until(|| handle.stats().policy_suspended()).await;
    assert!(!handle.is_stopping());

    sqlx::query("DELETE FROM guild_recording_policy WHERE guild_id = $1")
        .bind(guild as i64)
        .execute(&pool)
        .await
        .expect("policy removal");

    handle.try_send_tick(now + 2_000, vec![]);
    wait_until(|| !handle.stats().policy_suspended()).await;
    assert!(!handle.is_stopping());

    handle.request_shutdown(now + 3_000);
    tokio::time::timeout(TERMINATION_TIMEOUT, handle.wait_terminated())
        .await
        .expect("the actor must terminate after the policy round trip");
}

/// A writer whose write fails is closed once instead of being retried on every
/// tick. Retrying logged an error per speaker every 20 ms while the heartbeat
/// kept the recording's row looking healthy.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_failed_write_closes_the_writer_instead_of_retrying_every_tick() {
    const GUILD: u64 = GUILD_BASE + 9;
    const USER: u64 = 42;
    const SSRC: u32 = 7;
    let metrics = Arc::new(crate::BotMetrics::default());
    let mut actor = detached_actor(GUILD, Arc::clone(&metrics), closed_pool().await);

    // /dev/full accepts the open and fails every write with ENOSPC. The
    // BufWriter absorbs the Ogg headers, so the failure surfaces mid-tick.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let writer = without_peaks(OggOpusWriter::new(BufWriter::new(file), SSRC, 0).unwrap());
    actor.recordings.insert_active(
        USER,
        SSRC,
        UserRecording {
            writer,
            audio_file_id: 1,
            recording_session_id: 1,
            file_name: "dev-full".to_string(),
            start_time: chrono::Utc::now(),
            user_id: USER,
            ssrc: SSRC,
        },
    );
    metrics.track_recording_started(&actor.guild_metrics, &actor.channel_metrics, GUILD, 1, USER);

    // Claim this second's policy check: against the closed pool it would fail
    // closed and suspend recording before any write happened.
    let at_ms = chrono::Utc::now().timestamp_millis();
    assert!(actor.policy.check_due(at_ms));

    // 200 s of silence debt overflows the BufWriter within this one tick.
    actor.handle_voice_tick(at_ms, Vec::new(), 10_000).await;

    assert!(
        !actor.recordings.has_active_ssrc(SSRC),
        "the failed writer must be closed"
    );
    assert_eq!(metrics.recordings_finished.load(Ordering::Relaxed), 1);
    assert_eq!(metrics.active_recordings.load(Ordering::Relaxed), 0);

    actor.handle_voice_tick(at_ms + 20, Vec::new(), 0).await;
    assert_eq!(
        metrics.recordings_finished.load(Ordering::Relaxed),
        1,
        "the writer must be finalized exactly once"
    );
}

/// An opted-out speaker gets no writer, but is remembered with their SSRC so a
/// writer can reopen the moment they opt back in.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn an_opted_out_speaker_gets_no_writer(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 10;
    let mut actor = detached_actor(GUILD, Arc::new(crate::BotMetrics::default()), pool.clone());
    crate::database::opt_outs::set_opted_out(&pool, GUILD as i64, 42, true)
        .await
        .unwrap();

    actor
        .open_user_recording(42, 7, &serenity::model::guild::Member::default())
        .await;

    assert!(!actor.recordings.has_active_ssrc(7));
    assert_eq!(actor.opted_out.user_ids(), vec![42]);
}

/// Opting out mid-session closes the open writer and pauses the user's
/// logical session within one policy check; opting back in forgets them so a
/// writer reopens (here the user is not in the cached channel, so none does).
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn opting_out_mid_session_closes_the_writer(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 11;
    const USER: u64 = 42;
    const SSRC: u32 = 7;
    sqlx::query(
        "INSERT INTO bot_instances (instance_id, role, state, heartbeat_at, started_at)
         VALUES ('test-instance', 'active', 'active', now(), now())",
    )
    .execute(&pool)
    .await
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut actor = detached_actor(GUILD, Arc::new(crate::BotMetrics::default()), pool.clone());
    let handle = crate::database::recordings::create_recording_for_test(
        &pool,
        GUILD as i64,
        1,
        USER as i64,
        chrono::Utc::now(),
        crate::database::recordings::RecordingOwner {
            instance_id: "test-instance",
            recorder_id: "test-recorder",
            voice_session_hash: None,
        },
        root.path(),
    )
    .await
    .unwrap();
    let file = std::fs::File::create(format!("{}.ogg", handle.path)).unwrap();
    actor.recordings.insert_active(
        USER,
        SSRC,
        UserRecording {
            writer: without_peaks(OggOpusWriter::new(BufWriter::new(file), SSRC, 0).unwrap()),
            audio_file_id: handle.audio_file_id,
            recording_session_id: handle.recording_session_id,
            file_name: handle.file_name,
            start_time: handle.start_time,
            user_id: USER,
            ssrc: SSRC,
        },
    );

    crate::database::opt_outs::set_opted_out(&pool, GUILD as i64, USER as i64, true)
        .await
        .unwrap();
    let at_ms = chrono::Utc::now().timestamp_millis();
    actor.refresh_recording_policy(at_ms).await;

    assert!(!actor.recordings.has_active_ssrc(SSRC));
    assert_eq!(actor.opted_out.user_ids(), vec![USER]);
    let closed: bool =
        sqlx::query_scalar("SELECT end_ts IS NOT NULL FROM audio_files WHERE id = $1")
            .bind(handle.audio_file_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(closed, "the fragment must be finalized");
    let pending_reason: Option<String> =
        sqlx::query_scalar("SELECT pending_reason FROM recording_sessions WHERE id = $1")
            .bind(handle.recording_session_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(pending_reason.as_deref(), Some("opted_out"));

    crate::database::opt_outs::set_opted_out(&pool, GUILD as i64, USER as i64, false)
        .await
        .unwrap();
    actor.refresh_recording_policy(at_ms + 1_000).await;
    assert!(actor.opted_out.user_ids().is_empty());
}

/// Opens a tracked recording for `user` in a real row and file, as
/// `open_user_recording` would.
async fn open_tracked_recording(
    pool: &PgPool,
    actor: &mut RecorderActor,
    guild: u64,
    user: u64,
    ssrc: u32,
    root: &std::path::Path,
) -> crate::database::recordings::RecordingHandle {
    sqlx::query(
        "INSERT INTO bot_instances (instance_id, role, state, heartbeat_at, started_at)
         VALUES ('test-instance', 'active', 'active', now(), now())
         ON CONFLICT (instance_id) DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    let handle = crate::database::recordings::create_recording_for_test(
        pool,
        guild as i64,
        1,
        user as i64,
        chrono::Utc::now(),
        crate::database::recordings::RecordingOwner {
            instance_id: "test-instance",
            recorder_id: "test-recorder",
            voice_session_hash: None,
        },
        root,
    )
    .await
    .unwrap();
    let file = std::fs::File::create(format!("{}.ogg", handle.path)).unwrap();
    actor.recordings.insert_active(
        user,
        ssrc,
        UserRecording {
            writer: without_peaks(OggOpusWriter::new(BufWriter::new(file), ssrc, 0).unwrap()),
            audio_file_id: handle.audio_file_id,
            recording_session_id: handle.recording_session_id,
            file_name: handle.file_name.clone(),
            start_time: handle.start_time,
            user_id: user,
            ssrc,
        },
    );
    handle
}

/// Songbird sends no disconnect when the new voice connection replaces the old
/// one before Discord closes it. The switch itself must then close the old
/// channel's recordings, or whoever stayed behind gets a minute of silence.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_switch_without_a_driver_disconnect_closes_the_old_channels_recordings(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 19;
    const LEFT_BEHIND: u32 = 7;
    const IN_NEW_CHANNEL: u32 = 8;
    let root = tempfile::tempdir().unwrap();
    let metrics = Arc::new(crate::BotMetrics::default());
    let mut actor = detached_actor(GUILD, Arc::clone(&metrics), pool.clone());
    let left_behind =
        open_tracked_recording(&pool, &mut actor, GUILD, 45, LEFT_BEHIND, root.path()).await;
    let switched_at = left_behind.start_time.timestamp_millis() + 5_000;

    actor
        .handle_command(RecorderCommand::BeginHandoff {
            from_channel_id: ChannelId::new(1),
            to_channel_id: Some(ChannelId::new(2)),
            has_afk_channel: false,
            pending_cap_seconds: crate::database::logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
        })
        .await;
    actor
        .handle_command(RecorderCommand::DriverConnected {
            reconnect: false,
            channel_id: ChannelId::new(2),
            at_ms: switched_at,
        })
        .await;

    assert!(!actor.recordings.has_active_ssrc(LEFT_BEHIND));
    let duration_ms: Option<i64> =
        sqlx::query_scalar("SELECT end_ts - start_ts FROM audio_files WHERE id = $1")
            .bind(left_behind.audio_file_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(duration_ms, Some(5_000), "the file must end at the switch");
    let (reason, from, to): (Option<String>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT pending_reason, pending_from_channel_id, pending_to_channel_id
         FROM recording_sessions WHERE id = $1",
    )
    .bind(left_behind.recording_session_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (reason.as_deref(), from, to),
        (Some("handoff"), Some(1), Some(2))
    );

    // The bot announces the same switch again once its join returns. By then
    // people in the new channel may be recording, and those must stay open.
    open_tracked_recording(&pool, &mut actor, GUILD, 46, IN_NEW_CHANNEL, root.path()).await;
    actor
        .handle_command(RecorderCommand::CompleteHandoff {
            channel_id: ChannelId::new(2),
            connected_at_ms: switched_at + 50,
            has_afk_channel: false,
            pending_cap_seconds: crate::database::logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
        })
        .await;
    assert!(actor.recordings.has_active_ssrc(IN_NEW_CHANNEL));
}

/// A recording whose row fails to finalize is retried, so it ends with its
/// real length instead of staying live until a reaper closes it without one.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_failed_finalize_is_retried_with_the_recordings_length(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 12;
    const SSRC: u32 = 7;
    let root = tempfile::tempdir().unwrap();
    let mut actor = detached_actor(GUILD, Arc::new(crate::BotMetrics::default()), pool.clone());
    let handle = open_tracked_recording(&pool, &mut actor, GUILD, 42, SSRC, root.path()).await;
    let recording = actor.recordings.remove_active_by_ssrc(SSRC).unwrap();
    let close_time = handle.start_time + chrono::Duration::milliseconds(4_321);

    actor.pool = closed_pool().await;
    actor
        .finalize_recording(SSRC, recording, VoiceEventType::WriterClose, close_time)
        .await;
    assert_eq!(actor.unfinalized.len(), 1, "the failed finalize is kept");
    let open: bool = sqlx::query_scalar("SELECT end_ts IS NULL FROM audio_files WHERE id = $1")
        .bind(handle.audio_file_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(open);

    actor.pool = pool.clone();
    actor.retry_unfinalized().await;
    assert!(actor.unfinalized.is_empty());
    let duration_ms: Option<i64> =
        sqlx::query_scalar("SELECT end_ts - start_ts FROM audio_files WHERE id = $1")
            .bind(handle.audio_file_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(duration_ms, Some(4_321));
}

/// A retry for a row someone else already closed (a reaper, or the instance
/// stopping) is dropped instead of retried forever.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_finalize_retry_stops_once_the_row_is_closed(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 13;
    const SSRC: u32 = 8;
    let root = tempfile::tempdir().unwrap();
    let mut actor = detached_actor(GUILD, Arc::new(crate::BotMetrics::default()), pool.clone());
    let handle = open_tracked_recording(&pool, &mut actor, GUILD, 43, SSRC, root.path()).await;
    let recording = actor.recordings.remove_active_by_ssrc(SSRC).unwrap();

    actor.pool = closed_pool().await;
    actor
        .finalize_recording(
            SSRC,
            recording,
            VoiceEventType::WriterClose,
            chrono::Utc::now(),
        )
        .await;
    assert_eq!(actor.unfinalized.len(), 1);

    sqlx::query("UPDATE audio_files SET end_ts = start_ts, reaped = TRUE WHERE id = $1")
        .bind(handle.audio_file_id)
        .execute(&pool)
        .await
        .unwrap();
    actor.pool = pool.clone();
    actor.retry_unfinalized().await;
    assert!(actor.unfinalized.is_empty());
}

/// An exiting actor removes its heartbeat row, so nothing it wrote stays live.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn an_exiting_actor_ends_its_recorder_heartbeat(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 14;
    let root = tempfile::tempdir().unwrap();
    let mut actor = detached_actor(GUILD, Arc::new(crate::BotMetrics::default()), pool.clone());
    open_tracked_recording(&pool, &mut actor, GUILD, 44, 9, root.path()).await;
    actor.heartbeat_recorder().await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM recorder_heartbeats")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);

    actor.end_recorder().await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM recorder_heartbeats")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

/// A writer with no peaks file, for tests about the audio alone.
fn without_peaks(
    audio: OggOpusWriter<BufWriter<std::fs::File>>,
) -> RecordingWriter<BufWriter<std::fs::File>> {
    RecordingWriter::new(
        audio,
        std::path::PathBuf::from("/nonexistent/unused.peaks"),
        Err(std::io::Error::other("no peaks in this test")),
    )
}

/// A recording whose audio and peaks go to `audio` and `peaks`.
fn recording_writing_to(
    audio: &std::path::Path,
    peaks: &std::path::Path,
    user: u64,
    ssrc: u32,
) -> UserRecording {
    let audio = OggOpusWriter::new(
        BufWriter::new(std::fs::File::create(audio).unwrap()),
        ssrc,
        0,
    )
    .unwrap();
    UserRecording {
        writer: RecordingWriter::new(
            audio,
            peaks.to_path_buf(),
            std::fs::File::create(peaks).map(BufWriter::new),
        ),
        audio_file_id: 1,
        recording_session_id: 1,
        file_name: "peaks-test".to_string(),
        start_time: chrono::Utc::now(),
        user_id: user,
        ssrc,
    }
}

fn audio_packet_count(path: &std::path::Path) -> usize {
    let mut reader = ogg::PacketReader::new(std::fs::File::open(path).unwrap());
    let mut count = 0;
    while let Some(packet) = reader.read_packet().unwrap() {
        if !packet.data.is_empty()
            && !packet.data.starts_with(b"OpusHead")
            && !packet.data.starts_with(b"OpusTags")
        {
            count += 1;
        }
    }
    count
}

/// Every frame of audio, a packet or the silence of a quiet or dropped tick,
/// has its peak at the same position in the peaks file.
#[tokio::test]
async fn peaks_stay_in_step_with_the_audio_through_packets_and_silence() {
    const GUILD: u64 = GUILD_BASE + 15;
    const USER: u64 = 42;
    const SSRC: u32 = 7;
    let dir = tempfile::tempdir().unwrap();
    let (audio, peaks) = (dir.path().join("a.ogg"), dir.path().join("a.peaks"));
    let metrics = Arc::new(crate::BotMetrics::default());
    let mut actor = detached_actor(GUILD, Arc::clone(&metrics), closed_pool().await);
    actor
        .recordings
        .insert_active(USER, SSRC, recording_writing_to(&audio, &peaks, USER, SSRC));
    // Claim this second's policy check, which would fail closed against the
    // closed pool. Every tick reuses the timestamp so none is due again.
    let at_ms = chrono::Utc::now().timestamp_millis();
    assert!(actor.policy.check_due(at_ms));

    let loud = sakiot_peaks::FramePeak { min: -100, max: 90 };
    let packet = || {
        vec![super::VoicePacket {
            ssrc: SSRC,
            opus: vec![1, 2, 3],
            peak: loud,
        }]
    };
    actor.handle_voice_tick(at_ms, packet(), 0).await;
    actor.handle_voice_tick(at_ms, Vec::new(), 0).await;
    actor.handle_voice_tick(at_ms, packet(), 3).await;
    let recording = actor.recordings.remove_active_by_ssrc(SSRC).unwrap();
    actor
        .finalize_recording(
            SSRC,
            recording,
            VoiceEventType::WriterClose,
            chrono::Utc::now(),
        )
        .await;

    let silent = sakiot_peaks::FramePeak::SILENT;
    assert_eq!(
        sakiot_peaks::parse(&std::fs::read(&peaks).unwrap()).unwrap(),
        [loud, silent, silent, silent, silent, loud]
    );
    assert_eq!(audio_packet_count(&audio), 6);
    assert_eq!(metrics.waveform_peaks_failures.load(Ordering::Relaxed), 0);
}

/// A pool of one connection, which a test can hold to stall the actor while
/// its own queries go through `pool`.
async fn one_connection_pool(pool: &PgPool) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap()
}

/// An actor running its real loop, with ticks of audio queued for it.
struct RunningActor {
    tx: mpsc::Sender<RecorderCommand>,
    shutdown_tx: watch::Sender<Option<i64>>,
    terminated_rx: watch::Receiver<bool>,
}

impl RunningActor {
    /// Runs `actor` with `ticks` of `ssrc`'s audio queued.
    fn start(actor: RecorderActor, ssrc: u32, ticks: usize) -> Self {
        let (tx, rx) = mpsc::channel(COMMAND_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(None);
        let (terminated_tx, terminated_rx) = watch::channel(false);
        tokio::spawn(actor.run(rx, shutdown_rx, terminated_tx));
        let at_ms = chrono::Utc::now().timestamp_millis();
        for tick in 0..ticks {
            tx.try_send(RecorderCommand::VoiceTick {
                at_ms: at_ms + i64::try_from(tick).unwrap() * 20,
                packets: vec![super::VoicePacket {
                    ssrc,
                    opus: vec![1, 2, 3],
                    peak: sakiot_peaks::FramePeak::SILENT,
                }],
                silence_ticks: 0,
            })
            .expect("the queue holds every tick of the stall");
        }
        Self {
            tx,
            shutdown_tx,
            terminated_rx,
        }
    }

    /// Lets the actor work through the queue, then stops it, which closes its
    /// files.
    async fn finish(mut self) {
        wait_until(|| self.tx.capacity() == COMMAND_CAPACITY).await;
        self.shutdown_tx
            .send_replace(Some(chrono::Utc::now().timestamp_millis()));
        self.terminated_rx.wait_for(|done| *done).await.unwrap();
    }
}

/// A stalled database holds up the actor, not the audio: the ticks wait in
/// the queue behind the stalled call, however long a connection can take, and
/// are all written once it answers.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_stalled_database_delays_audio_without_losing_any(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 17;
    const USER: u64 = 42;
    const SSRC: u32 = 7;
    const TICK_MS: u128 = 20;
    let ticks = usize::try_from(crate::metrics::db_pool::ACQUIRE_TIMEOUT.as_millis() / TICK_MS)
        .expect("a tick count fits usize");
    let dir = tempfile::tempdir().unwrap();
    let (audio, peaks) = (dir.path().join("a.ogg"), dir.path().join("a.peaks"));
    let stalled = one_connection_pool(&pool).await;
    let held = stalled.acquire().await.unwrap();
    let mut actor = detached_actor(
        GUILD,
        Arc::new(crate::BotMetrics::default()),
        stalled.clone(),
    );
    actor
        .recordings
        .insert_active(USER, SSRC, recording_writing_to(&audio, &peaks, USER, SSRC));

    let running = RunningActor::start(actor, SSRC, ticks);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(
        running.tx.capacity(),
        COMMAND_CAPACITY - (ticks - 1),
        "the actor must be stalled on its first tick, with the rest still queued"
    );
    drop(held);
    running.finish().await;

    assert_eq!(audio_packet_count(&audio), ticks);
}

/// The ticks a stall queues wait behind the policy check, so an opt-out made
/// meanwhile reaches none of them: the web server can write it while the bot's
/// own connections are stuck.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn opting_out_during_a_stall_keeps_the_queued_audio_off_disk(pool: PgPool) {
    const GUILD: u64 = GUILD_BASE + 18;
    const USER: u64 = 42;
    const SSRC: u32 = 7;
    let root = tempfile::tempdir().unwrap();
    let stalled = one_connection_pool(&pool).await;
    let mut actor = detached_actor(
        GUILD,
        Arc::new(crate::BotMetrics::default()),
        stalled.clone(),
    );
    let handle = open_tracked_recording(&pool, &mut actor, GUILD, USER, SSRC, root.path()).await;
    let held = stalled.acquire().await.unwrap();

    let running = RunningActor::start(actor, SSRC, 100);
    crate::database::opt_outs::set_opted_out(&pool, GUILD as i64, USER as i64, true)
        .await
        .unwrap();
    drop(held);
    running.finish().await;

    let audio = format!("{}.ogg", handle.path);
    assert_eq!(audio_packet_count(std::path::Path::new(&audio)), 0);
}

/// A peaks file that fails costs the waveform, never the recording.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_recording_whose_peaks_failed_keeps_recording_audio() {
    const GUILD: u64 = GUILD_BASE + 16;
    const USER: u64 = 42;
    const SSRC: u32 = 7;
    let dir = tempfile::tempdir().unwrap();
    let audio = dir.path().join("a.ogg");
    let metrics = Arc::new(crate::BotMetrics::default());
    let mut actor = detached_actor(GUILD, Arc::clone(&metrics), closed_pool().await);
    // /dev/full fails the peaks header with ENOSPC.
    let mut recording = recording_writing_to(&audio, &dir.path().join("a.peaks"), USER, SSRC);
    recording.writer = RecordingWriter::new(
        OggOpusWriter::new(
            BufWriter::new(std::fs::File::create(&audio).unwrap()),
            SSRC,
            0,
        )
        .unwrap(),
        dir.path().join("a.peaks"),
        std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .map(BufWriter::new),
    );
    actor.recordings.insert_active(USER, SSRC, recording);
    let at_ms = chrono::Utc::now().timestamp_millis();
    assert!(actor.policy.check_due(at_ms));

    for _ in 0..3 {
        actor.handle_voice_tick(at_ms, Vec::new(), 0).await;
    }

    assert!(actor.recordings.has_active_ssrc(SSRC));
    assert_eq!(metrics.waveform_peaks_failures.load(Ordering::Relaxed), 1);
    assert!(!dir.path().join("a.peaks").exists());
    let recording = actor.recordings.remove_active_by_ssrc(SSRC).unwrap();
    actor
        .finalize_recording(
            SSRC,
            recording,
            VoiceEventType::WriterClose,
            chrono::Utc::now(),
        )
        .await;
    assert_eq!(audio_packet_count(&audio), 3);
    assert_eq!(metrics.waveform_peaks_failures.load(Ordering::Relaxed), 1);
}
