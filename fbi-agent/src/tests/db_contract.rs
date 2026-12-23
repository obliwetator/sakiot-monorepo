use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serenity::{
    all::{
        ChannelId, ChannelType, Colour, Guild, GuildChannel, GuildId, Member, PermissionOverwrite,
        PermissionOverwriteType, Permissions, Role, RoleColours, RoleId, User, UserId,
    },
    prelude::{RwLock, TypeMap},
};
use sqlx::{PgPool, Row, migrate::Migrator};

use crate::cooldown::JamCooldown;
use crate::database::{DbError, logical_recordings, recordings, stamps};
use crate::runtime::{BotRole, RuntimeConfig, RuntimeState};

static FULL_MIGRATOR: Migrator = sqlx::migrate!("../sakiot-db/migrations");
const MEDIA_ARCHIVE_MIGRATION: i64 = 20_260_716_000_000;
const LOGICAL_RECORDINGS_MIGRATION: i64 = 20_260_712_000_000;
const STAMP_RECORDING_SESSIONS_MIGRATION: i64 = 20_260_731_000_000;
const CLIP_CHANNELS_MIGRATION: i64 = 20_261_017_020_000;
const CLIP_SPEAKERS_MIGRATION: i64 = 20_261_018_000_000;

fn unique_id() -> i64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after unix epoch")
        .as_millis() as i64;
    9_000_000_000_000 + (millis % 1_000_000_000)
}

/// A recorder actor `<owner>-recorder` that heartbeats now, or went stale
/// three minutes ago.
async fn insert_recorder(
    pool: &PgPool,
    owner: &str,
    guild_id: i64,
    fresh: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO recorder_heartbeats (recorder_id, owner_instance_id, guild_id, heartbeat_at)
         VALUES ($1 || '-recorder', $1, $2,
                 CASE WHEN $3 THEN now() ELSE now() - interval '3 minutes' END)",
    )
    .bind(owner)
    .bind(guild_id)
    .bind(fresh)
    .execute(pool)
    .await?;
    Ok(())
}

async fn insert_test_instance(
    pool: &PgPool,
    owner: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    sqlx::query!(
        "INSERT INTO bot_instances (instance_id, role, state, heartbeat_at, started_at)
         VALUES ($1, 'active', 'active', now(), now())
         ON CONFLICT (instance_id) DO UPDATE SET state = 'active', heartbeat_at = now()",
        owner
    )
    .execute(pool)
    .await?;
    Ok(())
}

fn test_runtime(instance_id: String) -> Arc<RuntimeState> {
    test_runtime_at(instance_id, Some("127.0.0.1:50053".to_string()))
}

fn test_runtime_at(instance_id: String, grpc_address: Option<String>) -> Arc<RuntimeState> {
    let runtime = RuntimeState::new(RuntimeConfig {
        pod_name: None,
        release_id: None,
        image_revision: None,
        instance_id,
        grpc_address,
        initial_role: BotRole::Active,
        drain_timeout: Duration::from_secs(30),
    });
    runtime.activate_for_test();
    runtime
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn recording_create_heartbeat_finalize_uses_audio_file_id(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let base = unique_id();
    let guild_id = base;
    let channel_id = base + 1;
    let user_id = base + 2;
    let owner = format!("test-recording-{base}");
    insert_test_instance(&pool, &owner).await?;

    let handle = recordings::create_recording_for_test(
        &pool,
        guild_id,
        channel_id,
        user_id,
        chrono::Utc::now(),
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &format!("{owner}-recorder"),
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;

    assert!(handle.audio_file_id > 0);
    assert!(!handle.file_name.is_empty());
    recordings::heartbeat_recorder(&pool, &format!("{owner}-recorder"), &owner, guild_id).await?;
    let recorder_id = sqlx::query_scalar!(
        "SELECT recorder_id FROM audio_files WHERE id = $1",
        handle.audio_file_id
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        recorder_id.as_deref(),
        Some(format!("{owner}-recorder").as_str())
    );
    recordings::finalize_recording(
        &pool,
        handle.audio_file_id,
        &owner,
        1_234,
        recordings::FINALIZE_REASON_WRITER_CLOSE,
    )
    .await?;

    let row = sqlx::query!(
        "SELECT id, file_name, end_ts - start_ts AS duration_ms, finalize_reason_id
           FROM audio_files
          WHERE id = $1",
        handle.audio_file_id
    )
    .fetch_one(&pool)
    .await?;

    assert_eq!(row.id, handle.audio_file_id);
    assert_eq!(row.file_name, handle.file_name);
    assert_eq!(row.duration_ms, Some(1_234));
    assert_eq!(
        row.finalize_reason_id,
        Some(recordings::FINALIZE_REASON_WRITER_CLOSE)
    );

    sqlx::query!(
        "DELETE FROM audio_files WHERE id = $1",
        handle.audio_file_id
    )
    .execute(&pool)
    .await?;
    sqlx::query!("DELETE FROM bot_instances WHERE instance_id = $1", owner)
        .execute(&pool)
        .await?;

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn stamp_creation_persists_fragment_and_logical_session(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let base = unique_id();
    let guild_id = base;
    let channel_id = base + 1;
    let user_id = base + 2;
    let stamper_user_id = base + 3;
    let owner = format!("test-stamp-recording-{base}");
    insert_test_instance(&pool, &owner).await?;
    let now = chrono::Utc::now();

    let handle = recordings::create_recording_for_test(
        &pool,
        guild_id,
        channel_id,
        user_id,
        now,
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &format!("{owner}-recorder"),
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;
    let active = stamps::active_recording_for_stamp(
        &pool,
        user_id,
        guild_id,
        channel_id,
        now.timestamp_millis(),
    )
    .await?
    .expect("active recording");
    assert_eq!(active.audio_file_id, handle.audio_file_id);
    assert_eq!(active.recording_session_id, handle.recording_session_id);

    let stamp_id = stamps::create_stamp(
        &pool,
        &stamps::NewStamp {
            guild_id,
            channel_id,
            target_user_id: user_id,
            stamper_user_id,
            stamp_ts: now.timestamp_millis(),
            offset_ms: -5_000,
            audio_file_id: Some(active.audio_file_id),
            recording_session_id: Some(active.recording_session_id),
            note: Some("test stamp"),
        },
    )
    .await?;
    let stored: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT audio_file_id, recording_session_id
           FROM stamps
          WHERE id = $1",
    )
    .bind(stamp_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(stored.0, Some(handle.audio_file_id));
    assert_eq!(stored.1, Some(handle.recording_session_id));
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn logical_recording_resumes_with_one_gap_and_next_fragment(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use chrono::TimeZone;

    let temporary = tempfile::tempdir()?;
    let base = unique_id();
    let owner = format!("test-logical-resume-{base}");
    insert_test_instance(&pool, &owner).await?;
    let start_ms = 1_700_000_000_000;
    let first = logical_recordings::create_fragment_in(
        &pool,
        base,
        base + 1,
        base + 2,
        chrono::Utc.timestamp_millis_opt(start_ms).single().unwrap(),
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &format!("{owner}-recorder"),
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;
    recordings::finalize_recording(
        &pool,
        first.audio_file_id,
        &owner,
        1_000,
        recordings::FINALIZE_REASON_WRITER_CLOSE,
    )
    .await?;

    assert!(
        logical_recordings::pause_session(
            &pool,
            logical_recordings::PauseRequest {
                recording_session_id: first.recording_session_id,
                at_ms: start_ms + 1_000,
                reason: "handoff",
                from_channel_id: Some(base + 1),
                to_channel_id: Some(base + 3),
                has_afk_channel: false,
                starts_grace: false,
                pending_cap_seconds: logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
                owner_instance_id: &owner,
            },
        )
        .await?
    );
    assert_eq!(
        logical_recordings::resume_pending_user(
            &pool,
            base,
            base + 2,
            base + 3,
            start_ms + 4_000,
            &owner,
        )
        .await?,
        Some(first.recording_session_id)
    );

    let second = logical_recordings::create_fragment_in(
        &pool,
        base,
        base + 3,
        base + 2,
        chrono::Utc
            .timestamp_millis_opt(start_ms + 4_000)
            .single()
            .unwrap(),
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &format!("{owner}-recorder"),
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;
    assert_eq!(second.recording_session_id, first.recording_session_id);
    assert_eq!(second.segment_index, 1);
    assert_eq!(second.initial_silence_ms, 0);

    let gap = sqlx::query_as::<_, (i64, i64, String, Option<i64>, Option<i64>)>(
        "SELECT
            (EXTRACT(EPOCH FROM started_at) * 1000)::bigint,
            (EXTRACT(EPOCH FROM ended_at) * 1000)::bigint,
            reason,
            from_channel_id,
            to_channel_id
           FROM recording_gaps
          WHERE recording_session_id = $1",
    )
    .bind(first.recording_session_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        gap,
        (
            start_ms + 1_000,
            start_ms + 4_000,
            "handoff".to_string(),
            Some(base + 1),
            Some(base + 3),
        )
    );

    let (state, channel_id, cap_is_null): (String, Option<i64>, bool) = sqlx::query_as(
        "SELECT state, current_channel_id, absolute_cap_deadline_at IS NULL
           FROM recording_sessions
          WHERE id = $1",
    )
    .bind(first.recording_session_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(state, "active");
    assert_eq!(channel_id, Some(base + 3));
    assert!(cap_is_null);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn unavailable_grace_expiry_ends_at_departure_without_silence(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use chrono::TimeZone;

    let temporary = tempfile::tempdir()?;
    let base = unique_id();
    let owner = format!("test-logical-timeout-{base}");
    insert_test_instance(&pool, &owner).await?;
    let start_ms = 1_700_100_000_000;
    let pause_ms = start_ms + 1_000;
    let unavailable_ms = pause_ms + 1_000;
    let handle = logical_recordings::create_fragment_in(
        &pool,
        base,
        base + 1,
        base + 2,
        chrono::Utc.timestamp_millis_opt(start_ms).single().unwrap(),
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &format!("{owner}-recorder"),
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;
    recordings::finalize_recording(
        &pool,
        handle.audio_file_id,
        &owner,
        pause_ms - start_ms,
        recordings::FINALIZE_REASON_WRITER_CLOSE,
    )
    .await?;
    logical_recordings::pause_session(
        &pool,
        logical_recordings::PauseRequest {
            recording_session_id: handle.recording_session_id,
            at_ms: pause_ms,
            reason: "handoff",
            from_channel_id: Some(base + 1),
            to_channel_id: Some(base + 3),
            has_afk_channel: true,
            starts_grace: false,
            pending_cap_seconds: logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
            owner_instance_id: &owner,
        },
    )
    .await?;
    logical_recordings::mark_pending_user_unavailable(
        &pool,
        logical_recordings::PendingUserUnavailableRequest {
            guild_id: base,
            user_id: base + 2,
            at_ms: unavailable_ms,
            reason: "disconnect",
            channel_id: None,
            has_afk_channel: true,
            pending_cap_seconds: logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
            owner_instance_id: &owner,
        },
    )
    .await?;
    let deadline_ms =
        unavailable_ms + logical_recordings::USER_UNAVAILABLE_GRACE_SECONDS.saturating_mul(1_000);
    assert_eq!(
        logical_recordings::expire_pending_sessions(&pool, deadline_ms).await?,
        1
    );

    let row: (String, i64, Option<String>) = sqlx::query_as(
        "SELECT state,
                (EXTRACT(EPOCH FROM ended_at) * 1000)::bigint,
                end_reason
           FROM recording_sessions
          WHERE id = $1",
    )
    .bind(handle.recording_session_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        row,
        (
            "finalized".to_string(),
            pause_ms,
            Some("pending_grace_expired".to_string())
        )
    );
    let gaps: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM recording_gaps WHERE recording_session_id = $1")
            .bind(handle.recording_session_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(gaps, 0);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn silent_resumed_session_can_pause_before_next_fragment(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let base = unique_id();
    let owner = format!("test-silent-resume-{base}");
    insert_test_instance(&pool, &owner).await?;
    let departure_ms = 1_700_200_010_000;
    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, resumed_at, next_fragment_start_at, owner_instance_id)
         VALUES
            ($1, $2, $3, $3, 'active',
             to_timestamp(1700200000), to_timestamp(1700200005),
             to_timestamp(1700200005), $4)
         RETURNING id",
    )
    .bind(base)
    .bind(base + 1)
    .bind(base + 2)
    .bind(&owner)
    .fetch_one(&pool)
    .await?;

    assert!(
        logical_recordings::pause_active_user(
            &pool,
            logical_recordings::PauseActiveUserRequest {
                guild_id: base,
                user_id: base + 1,
                at_ms: departure_ms,
                reason: "handoff",
                from_channel_id: Some(base + 2),
                to_channel_id: Some(base + 3),
                has_afk_channel: false,
                starts_grace: false,
                pending_cap_seconds: logical_recordings::DEFAULT_PENDING_CAP_SECONDS,
                owner_instance_id: &owner,
            },
        )
        .await?
    );
    let (state, pause_ms, cap_ms): (String, i64, i64) = sqlx::query_as(
        "SELECT state,
                (EXTRACT(EPOCH FROM pause_started_at) * 1000)::bigint,
                (EXTRACT(EPOCH FROM absolute_cap_deadline_at) * 1000)::bigint
           FROM recording_sessions
          WHERE id = $1",
    )
    .bind(session_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(state, "pending");
    assert_eq!(pause_ms, departure_ms);
    assert_eq!(
        cap_ms,
        departure_ms + logical_recordings::DEFAULT_PENDING_CAP_SECONDS * 1_000
    );
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn startup_recovery_keeps_fragmentless_active_session_of_fresh_same_instance(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let base = unique_id();
    let owner = format!("test-restarted-owner-{base}");
    insert_test_instance(&pool, &owner).await?;
    let active_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, owner_instance_id)
         VALUES ($1, $2, $3, $3, 'active', to_timestamp(1700300000), $4)
         RETURNING id",
    )
    .bind(base)
    .bind(base + 1)
    .bind(base + 2)
    .bind(&owner)
    .fetch_one(&pool)
    .await?;
    let pending_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, pause_started_at, owner_instance_id)
         VALUES ($1, $2, $3, $3, 'pending', to_timestamp(1700300000),
                 to_timestamp(1700300010), $4)
         RETURNING id",
    )
    .bind(base)
    .bind(base + 4)
    .bind(base + 2)
    .bind(&owner)
    .fetch_one(&pool)
    .await?;

    let report =
        logical_recordings::recover_stale_sessions(&pool, 1_700_300_020_000, 45, Some(&owner))
            .await?;
    assert_eq!(report.stale_active_finalized, 0);
    assert_eq!(report.stale_pending_released, 1);
    let active: (String, Option<String>) =
        sqlx::query_as("SELECT state, end_reason FROM recording_sessions WHERE id = $1")
            .bind(active_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(active.0, "active");
    assert_eq!(active.1, None);
    let pending: (String, Option<String>) =
        sqlx::query_as("SELECT state, owner_instance_id FROM recording_sessions WHERE id = $1")
            .bind(pending_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(pending, ("pending".to_string(), None));
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn startup_recovery_skips_active_sessions_of_overlapping_live_instance(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    // A second process sharing the same instance id (overlapping drain) keeps
    // both its `bot_instances` heartbeat and the fragment heartbeats of the
    // recordings it is still writing fresh. The newcomer must not finalize
    // those sessions mid-recording.
    let base = unique_id();
    let owner = format!("test-overlapping-owner-{base}");
    insert_test_instance(&pool, &owner).await?;
    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, owner_instance_id)
         VALUES ($1, $2, $3, $3, 'active', to_timestamp(1700300000), $4)
         RETURNING id",
    )
    .bind(base)
    .bind(base + 1)
    .bind(base + 2)
    .bind(&owner)
    .fetch_one(&pool)
    .await?;
    insert_recorder(&pool, &owner, base, true).await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts,
             recording_owner_instance_id, recorder_id, recording_session_id,
             segment_index)
         VALUES ($1, $2, $3, $4, 2026, 7, 1700300000000, NULL, $5, $5 || '-recorder', $6, 0)",
    )
    .bind(format!("{base}-live.ogg"))
    .bind(base)
    .bind(base + 2)
    .bind(base + 1)
    .bind(&owner)
    .bind(session_id)
    .execute(&pool)
    .await?;

    let report =
        logical_recordings::recover_stale_sessions(&pool, 1_700_300_020_000, 45, Some(&owner))
            .await?;
    assert_eq!(report.stale_active_finalized, 0);
    let state: String = sqlx::query_scalar("SELECT state FROM recording_sessions WHERE id = $1")
        .bind(session_id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(state, "active");
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn startup_recovery_finalizes_own_active_session_after_recording_heartbeat_stales(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    // A crashed process whose recorder stopped heartbeating (but
    // whose bot_instances row is still fresh from the restart window) must be
    // reclaimed by the newcomer with the same instance id.
    let base = unique_id();
    let owner = format!("test-restarted-owner-{base}");
    insert_test_instance(&pool, &owner).await?;
    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, owner_instance_id)
         VALUES ($1, $2, $3, $3, 'active', to_timestamp(1700300000), $4)
         RETURNING id",
    )
    .bind(base)
    .bind(base + 1)
    .bind(base + 2)
    .bind(&owner)
    .fetch_one(&pool)
    .await?;
    insert_recorder(&pool, &owner, base, false).await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts,
             recording_owner_instance_id, recorder_id, recording_session_id,
             segment_index)
         VALUES ($1, $2, $3, $4, 2026, 7, 1700300000000, NULL, $5, $5 || '-recorder', $6, 0)",
    )
    .bind(format!("{base}-stale.ogg"))
    .bind(base)
    .bind(base + 2)
    .bind(base + 1)
    .bind(&owner)
    .bind(session_id)
    .execute(&pool)
    .await?;

    let report =
        logical_recordings::recover_stale_sessions(&pool, 1_700_300_020_000, 45, Some(&owner))
            .await?;
    assert_eq!(report.stale_active_finalized, 1);
    let state: String = sqlx::query_scalar("SELECT state FROM recording_sessions WHERE id = $1")
        .bind(session_id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(state, "finalized");
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn logical_recording_migration_backfills_one_session_per_file(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let prior = Migrator::with_migrations(
        FULL_MIGRATOR
            .iter()
            .filter(|migration| migration.version < LOGICAL_RECORDINGS_MIGRATION)
            .cloned()
            .collect(),
    );
    prior.run(&pool).await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts)
         VALUES
            ('historical-finalized', 1, 10, 100, 2026, 7, 1000, 2000),
            ('historical-active', 1, 11, 100, 2026, 7, 3000, NULL)",
    )
    .execute(&pool)
    .await?;

    FULL_MIGRATOR.run(&pool).await?;

    let rows = sqlx::query_as::<_, (String, i64, i32, String, Option<String>)>(
        "SELECT af.file_name,
                af.recording_session_id,
                af.segment_index,
                rs.state,
                rs.end_reason
           FROM audio_files af
           JOIN recording_sessions rs ON rs.id = af.recording_session_id
          WHERE af.file_name LIKE 'historical-%'
          ORDER BY af.file_name",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].1, rows[1].1);
    assert!(rows.iter().all(|row| row.2 == 0));
    assert_eq!(rows[0].3, "active");
    assert_eq!(rows[0].4, None);
    assert_eq!(rows[1].3, "finalized");
    assert_eq!(rows[1].4.as_deref(), Some("historical_backfill"));

    let events: Vec<(String, i64)> = sqlx::query_as(
        "SELECT event_type, COUNT(*)
           FROM recording_session_events
          GROUP BY event_type
          ORDER BY event_type",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        events,
        vec![
            ("fragment_close".to_string(), 1),
            ("fragment_open".to_string(), 2),
        ]
    );

    // The link stayed nullable only while older writers drained; every
    // recording now needs a session.
    let sessionless = sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month)
         VALUES ('rolling-old-writer', 1, 10, 100, 2026, 7)",
    )
    .execute(&pool)
    .await;
    assert!(
        matches!(
            &sessionless,
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("23502")
        ),
        "a recording without a session must be refused: {sessionless:?}"
    );

    let (fk_validated, index_exists): (bool, bool) = sqlx::query_as(
        "SELECT
            (SELECT convalidated
               FROM pg_constraint
              WHERE conname = 'audio_files_recording_session_id_fkey'),
            to_regclass('public.audio_files_session_segment_idx') IS NOT NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert!(fk_validated);
    assert!(index_exists);
    Ok(())
}

/// Each clip learns the channels its audio came from: a clip of a session
/// only the recordings its range covers, unless that cannot be told.
#[sqlx::test(migrations = false)]
async fn clip_channels_migration_backfills_each_kind_of_clip(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let prior = Migrator::with_migrations(
        FULL_MIGRATOR
            .iter()
            .filter(|migration| migration.version < CLIP_CHANNELS_MIGRATION)
            .cloned()
            .collect(),
    );
    prior.run(&pool).await?;
    // Ten seconds in channel 10, then ten in channel 11.
    let session_id: i64 = sqlx::query_scalar(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES (1, 100, 10, 11, 'finalized', to_timestamp(1), to_timestamp(21), 'test', 1)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('first', 1, 10, 100, 1970, 1, 1000, 11000, $1, 0),
                ('second', 1, 11, 100, 1970, 1, 11000, 21000, $1, 1)",
    )
    .bind(session_id)
    .execute(&pool)
    .await?;
    let silent_session_id: i64 = sqlx::query_scalar(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES (1, 100, 13, 13, 'finalized', to_timestamp(1), to_timestamp(2), 'test', 0)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, user_id, start_time, length,
             recording_session_id, silence_free, original_file_name, composition)
         VALUES
            ('recording', 1, 12, 100, 0, 1, NULL, false, 'stem', NULL),
            ('no-channel', 1, NULL, 100, 0, 1, NULL, false, 'stem', NULL),
            ('first-part', 1, 10, 100, 2, 3, $1, false, 'session', NULL),
            ('both-parts', 1, 10, 100, 8, 4, $1, false, 'session', NULL),
            ('second-part', 1, 10, 100, 12, 5, $1, false, 'session', NULL),
            ('silence-free', 1, 10, 100, 0, 2, $1, true, 'session', NULL),
            ('no-audio', 1, 13, 100, 0, 1, $2, false, 'session', NULL),
            ('composed', 1, 10, 100, 0, 3, NULL, false, 'compose',
             '{\"segments\": [{\"source_id\": \"first-part\"}, {\"source_id\": \"second-part\"}]}'),
            ('composed-gone-source', 1, 12, 100, 0, 3, NULL, false, 'compose',
             '{\"segments\": [{\"source_id\": \"first-part\"}, {\"source_id\": \"gone\"}]}'),
            ('composed-legacy', 1, 10, 100, 0, 3, NULL, false, 'compose', NULL)",
    )
    .bind(session_id)
    .bind(silent_session_id)
    .execute(&pool)
    .await?;

    FULL_MIGRATOR.run(&pool).await?;

    let rows: Vec<(String, Vec<i64>)> =
        sqlx::query_as("SELECT clip_id, channel_ids FROM clips ORDER BY clip_id")
            .fetch_all(&pool)
            .await?;
    let expected: Vec<(String, Vec<i64>)> = [
        ("both-parts", vec![10, 11]),
        ("composed", vec![10, 11]),
        ("composed-gone-source", vec![10, 12]),
        ("composed-legacy", vec![10]),
        ("first-part", vec![10]),
        ("no-audio", vec![13]),
        ("no-channel", vec![]),
        ("recording", vec![12]),
        ("second-part", vec![11]),
        ("silence-free", vec![10, 11]),
    ]
    .into_iter()
    .map(|(clip_id, channels)| (clip_id.to_owned(), channels))
    .collect();
    assert_eq!(rows, expected);

    let missing = sqlx::query(
        "INSERT INTO clips (clip_id, guild_id, channel_id, start_time) VALUES ('new', 1, 10, 0)",
    )
    .execute(&pool)
    .await;
    assert!(
        missing.is_err(),
        "a new clip must say where its audio came from"
    );
    Ok(())
}

/// Each clip learns whose voices it holds: a session's speaker, a
/// recording's (from its row, or from its name once the row is gone), or
/// every source's for a composed clip, unless one of them is not known.
#[sqlx::test(migrations = false)]
async fn clip_speakers_migration_backfills_each_kind_of_clip(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let prior = Migrator::with_migrations(
        FULL_MIGRATOR
            .iter()
            .filter(|migration| migration.version < CLIP_SPEAKERS_MIGRATION)
            .cloned()
            .collect(),
    );
    prior.run(&pool).await?;
    let session_id: i64 = sqlx::query_scalar(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES (1, 100, 10, 10, 'finalized', to_timestamp(1), to_timestamp(2), 'test', 0)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    // The recording's own session: every recording has one.
    sqlx::query(
        "WITH speaker AS (
            INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state,
                 started_at, ended_at, end_reason, last_segment_index)
            VALUES (1, 300, 10, 10, 'finalized', to_timestamp(1), to_timestamp(2), 'test', 0)
            RETURNING id
         )
         INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts,
             recording_session_id, segment_index)
         SELECT '1000-200.ogg', 1, 10, 300, 1970, 1, 1000, 2000, id, 0 FROM speaker",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, user_id, start_time,
             recording_session_id, original_file_name, composition)
         VALUES
            ('session', 1, 10, '{10}', 900, 0, $1, 'session', NULL),
            -- The row says 300, whatever the name says.
            ('recording', 1, 10, '{10}', 900, 0, NULL, '1000-200', NULL),
            ('named', 1, 10, '{10}', 900, 0, NULL, '1000-400-someone', NULL),
            ('too-large', 1, 10, '{10}', 900, 0, NULL, '1000-9999999999999999999', NULL),
            ('sound', 1, 10, '{10}', 900, 0, NULL, 'SOUND.ogg', NULL),
            ('composed', 1, 10, '{10}', 900, 0, NULL, 'compose',
             '{\"segments\": [{\"source_id\": \"session\"}, {\"source_id\": \"named\"},
                               {\"source_id\": \"session\"}]}'),
            ('composed-unknown-source', 1, 10, '{10}', 900, 0, NULL, 'compose',
             '{\"segments\": [{\"source_id\": \"session\"}, {\"source_id\": \"sound\"}]}'),
            ('composed-gone-source', 1, 10, '{10}', 900, 0, NULL, 'compose',
             '{\"segments\": [{\"source_id\": \"session\"}, {\"source_id\": \"gone\"}]}'),
            ('composed-legacy', 1, 10, '{10}', 900, 0, NULL, 'compose', NULL)",
    )
    .bind(session_id)
    .execute(&pool)
    .await?;

    FULL_MIGRATOR.run(&pool).await?;

    let rows: Vec<(String, Vec<i64>)> =
        sqlx::query_as("SELECT clip_id, speaker_ids FROM clips ORDER BY clip_id")
            .fetch_all(&pool)
            .await?;
    let expected: Vec<(String, Vec<i64>)> = [
        ("composed", vec![100, 400]),
        ("composed-gone-source", vec![]),
        ("composed-legacy", vec![]),
        ("composed-unknown-source", vec![]),
        ("named", vec![400]),
        ("recording", vec![300]),
        ("session", vec![100]),
        ("sound", vec![]),
        ("too-large", vec![]),
    ]
    .into_iter()
    .map(|(clip_id, speakers)| (clip_id.to_owned(), speakers))
    .collect();
    assert_eq!(rows, expected);

    let missing = sqlx::query(
        "INSERT INTO clips (clip_id, guild_id, channel_id, channel_ids, start_time)
         VALUES ('new', 1, 10, '{10}', 0)",
    )
    .execute(&pool)
    .await;
    assert!(
        missing.is_err(),
        "a new clip must say whose voices it holds"
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn stamp_session_migration_backfills_and_preserves_logical_session(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let prior = Migrator::with_migrations(
        FULL_MIGRATOR
            .iter()
            .filter(|migration| migration.version < STAMP_RECORDING_SESSIONS_MIGRATION)
            .cloned()
            .collect(),
    );
    prior.run(&pool).await?;

    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES (1, 100, 10, 10, 'finalized',
                 to_timestamp(1), to_timestamp(2), 'test', 0)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await?;
    let audio_file_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('stamp-backfill', 1, 10, 100, 1970, 1,
                 1000, 2000, $1, 0)
         RETURNING id",
    )
    .bind(session_id)
    .fetch_one(&pool)
    .await?;
    let stamp_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO stamps
            (guild_id, channel_id, target_user_id, stamper_user_id,
             stamp_ts, audio_file_id)
         VALUES (1, 10, 100, 101, 1500, $1)
         RETURNING id",
    )
    .bind(audio_file_id)
    .fetch_one(&pool)
    .await?;

    FULL_MIGRATOR.run(&pool).await?;

    let migrated_session_id: Option<i64> = sqlx::query_scalar(
        "SELECT recording_session_id
           FROM stamps
          WHERE id = $1",
    )
    .bind(stamp_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(migrated_session_id, Some(session_id));

    sqlx::query("DELETE FROM audio_files WHERE id = $1")
        .bind(audio_file_id)
        .execute(&pool)
        .await?;
    let links: (Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT audio_file_id, recording_session_id
           FROM stamps
          WHERE id = $1",
    )
    .bind(stamp_id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(links, (None, Some(session_id)));

    let (foreign_key_exists, index_exists): (bool, bool) = sqlx::query_as(
        "SELECT
            EXISTS (
                SELECT 1
                  FROM pg_constraint
                 WHERE conname = 'stamps_recording_session_id_fkey'
            ),
            to_regclass('public.stamps_by_recording_session') IS NOT NULL",
    )
    .fetch_one(&pool)
    .await?;
    assert!(foreign_key_exists);
    assert!(index_exists);
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn media_archive_migration_backfills_finalized_recordings_and_saved_clips(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let prior = Migrator::with_migrations(
        FULL_MIGRATOR
            .iter()
            .filter(|migration| migration.version < MEDIA_ARCHIVE_MIGRATION)
            .cloned()
            .collect(),
    );
    prior.run(&pool).await?;
    sqlx::query(
        "WITH session AS (
            INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state, started_at)
            VALUES (1, 100, 10, 10, 'active', to_timestamp(1))
            RETURNING id
         )
         INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts,
             recording_session_id, segment_index)
         SELECT 'archive-finalized', 1, 10, 100, 2026, 7, 1000, 2000::bigint, id, 0 FROM session
         UNION ALL
         SELECT 'archive-active', 1, 10, 100, 2026, 7, 3000, NULL, id, 1 FROM session",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO clips (clip_id, start_time, saved_file_name)
         VALUES
            ('archive-saved-clip', 0, '2026/07/archive-saved-clip.ogg'),
            ('archive-unsaved-clip', 0, NULL)",
    )
    .execute(&pool)
    .await?;

    FULL_MIGRATOR.run(&pool).await?;

    let sources: Vec<(Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT af.file_name, mo.clip_id, mo.state
           FROM media_objects mo
           LEFT JOIN audio_files af ON af.id = mo.audio_file_id
          ORDER BY COALESCE(af.file_name, mo.clip_id)",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        sources,
        vec![
            (
                Some("archive-finalized".to_owned()),
                None,
                "pending".to_owned()
            ),
            (
                None,
                Some("archive-saved-clip".to_owned()),
                "pending".to_owned()
            ),
        ]
    );

    let duplicate =
        sqlx::query("INSERT INTO media_objects (clip_id) VALUES ('archive-saved-clip')")
            .execute(&pool)
            .await;
    assert!(duplicate.is_err());
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn recording_finalize_reports_zero_row_mismatch(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let err = recordings::finalize_recording(
        &pool,
        -unique_id(),
        "missing-owner",
        1,
        recordings::FINALIZE_REASON_WRITER_CLOSE,
    )
    .await
    .expect_err("missing recording should report row mismatch");

    assert!(matches!(
        err,
        DbError::UnexpectedRows {
            operation: "finalize recording",
            expected: 1,
            actual: 0
        }
    ));
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn cooldown_db_failure_propagates(pool: PgPool) -> Result<(), Box<dyn std::error::Error>> {
    pool.close().await;

    let cooldown = JamCooldown::new();
    let result = cooldown.check_and_record(&pool, 1, 2).await;
    assert!(result.is_err());
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn db_constraints_reject_negative_cooldown(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = unique_id();

    let negative_cooldown = sqlx::query!(
        "INSERT INTO guild_jam_cooldowns (guild_id, cooldown_seconds)
         VALUES ($1, -1)",
        guild_id
    )
    .execute(&pool)
    .await;
    assert!(negative_cooldown.is_err());

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn guild_cache_accepts_unknown_discord_channel_types(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = unique_id();
    let channel_id = guild_id + 1;

    sqlx::query("INSERT INTO guilds (id, owner_id) VALUES ($1, $2)")
        .bind(guild_id)
        .bind(guild_id)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 255, 'future-channel-type')",
    )
    .bind(channel_id)
    .bind(guild_id)
    .execute(&pool)
    .await?;

    let channel_type =
        sqlx::query_scalar::<_, i32>("SELECT type FROM channels WHERE channel_id = $1")
            .bind(channel_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(channel_type, 255);

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn guild_cache_prune_removes_stale_roles_channels_and_dependents(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = unique_id();
    let owner_id = guild_id + 1;
    let keep_role = guild_id + 10;
    let stale_role = guild_id + 11;
    let keep_channel = guild_id + 20;
    let stale_channel = guild_id + 21;
    let user_id = guild_id + 30;

    sqlx::query!(
        "INSERT INTO guilds (id, owner_id) VALUES ($1, $2)",
        guild_id,
        owner_id
    )
    .execute(&pool)
    .await?;
    sqlx::query!(
        "INSERT INTO channel_type (id, type)
         VALUES (2, 'voice')
         ON CONFLICT (id) DO NOTHING"
    )
    .execute(&pool)
    .await?;
    sqlx::query!(
        "INSERT INTO roles (guild_id, role_id, permission, name)
         VALUES ($1, $2, 0, 'keep'), ($1, $3, 0, 'stale')",
        guild_id,
        keep_role,
        stale_role
    )
    .execute(&pool)
    .await?;
    sqlx::query!(
        "INSERT INTO user_roles (user_id, role_id)
         VALUES ($1, $2), ($1, $3)",
        user_id,
        keep_role,
        stale_role
    )
    .execute(&pool)
    .await?;
    sqlx::query!(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'keep'), ($3, $2, 2, 'stale')",
        keep_channel,
        guild_id,
        stale_channel
    )
    .execute(&pool)
    .await?;
    sqlx::query!(
        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $3, 'role', 0, 0), ($2, $3, 'role', 0, 0)",
        keep_channel,
        stale_channel,
        keep_role
    )
    .execute(&pool)
    .await?;

    crate::database::guild_cache::prune_stale_roles_for_test(&pool, guild_id, &[keep_role]).await?;
    crate::database::guild_cache::prune_stale_channels_for_test(&pool, guild_id, &[keep_channel])
        .await?;

    let stale_roles =
        sqlx::query_scalar!("SELECT COUNT(*) FROM roles WHERE role_id = $1", stale_role)
            .fetch_one(&pool)
            .await?
            .unwrap_or(0);
    let keep_roles =
        sqlx::query_scalar!("SELECT COUNT(*) FROM roles WHERE role_id = $1", keep_role)
            .fetch_one(&pool)
            .await?
            .unwrap_or(0);
    let stale_user_roles = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM user_roles WHERE role_id = $1",
        stale_role
    )
    .fetch_one(&pool)
    .await?
    .unwrap_or(0);
    let keep_user_roles = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM user_roles WHERE role_id = $1",
        keep_role
    )
    .fetch_one(&pool)
    .await?
    .unwrap_or(0);
    let stale_channels = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM channels WHERE channel_id = $1",
        stale_channel
    )
    .fetch_one(&pool)
    .await?
    .unwrap_or(0);
    let keep_channels = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM channels WHERE channel_id = $1",
        keep_channel
    )
    .fetch_one(&pool)
    .await?
    .unwrap_or(0);
    let stale_permissions = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM channel_permissions WHERE channel_id = $1",
        stale_channel
    )
    .fetch_one(&pool)
    .await?
    .unwrap_or(0);
    let keep_permissions = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM channel_permissions WHERE channel_id = $1",
        keep_channel
    )
    .fetch_one(&pool)
    .await?
    .unwrap_or(0);

    assert_eq!(stale_roles, 0);
    assert_eq!(keep_roles, 1);
    assert_eq!(stale_user_roles, 0);
    assert_eq!(keep_user_roles, 1);
    assert_eq!(stale_channels, 0);
    assert_eq!(keep_channels, 1);
    assert_eq!(stale_permissions, 0);
    assert_eq!(keep_permissions, 1);

    sqlx::query!("DELETE FROM guilds WHERE id = $1", guild_id)
        .execute(&pool)
        .await?;

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn live_permission_cache_replaces_and_removes_revoked_state(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = GuildId::new(unique_id() as u64);
    let owner_id = UserId::new(guild_id.get() + 1);
    let role_id = RoleId::new(guild_id.get() + 2);
    let channel_id = ChannelId::new(guild_id.get() + 3);
    let user_id = UserId::new(guild_id.get() + 4);

    sqlx::query("INSERT INTO guilds (id, owner_id) VALUES ($1, $2)")
        .bind(guild_id.get() as i64)
        .bind(owner_id.get() as i64)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO channel_type (id, type)
         VALUES (2, 'voice')
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&pool)
    .await?;

    let mut role = Role::default();
    role.id = role_id;
    role.guild_id = guild_id;
    role.name = "live-role".to_string();
    role.permissions = Permissions::VIEW_CHANNEL | Permissions::CONNECT;
    crate::database::guild_cache::sync_live_role(&pool, &role).await?;
    crate::database::guild_cache::sync_live_member_roles(&pool, guild_id, user_id, &[role_id])
        .await?;

    let mut channel = GuildChannel::default();
    channel.id = channel_id;
    channel.guild_id = guild_id;
    channel.kind = ChannelType::Voice;
    channel.name = "live-channel".to_string();
    channel.permission_overwrites = vec![PermissionOverwrite {
        allow: Permissions::CONNECT,
        deny: Permissions::VIEW_CHANNEL,
        kind: PermissionOverwriteType::Role(role_id),
    }];
    crate::database::guild_cache::sync_live_channel(&pool, &channel).await?;

    role.permissions = Permissions::empty();
    crate::database::guild_cache::sync_live_role(&pool, &role).await?;
    crate::database::guild_cache::sync_live_member_roles(&pool, guild_id, user_id, &[]).await?;
    channel.permission_overwrites.clear();
    crate::database::guild_cache::sync_live_channel(&pool, &channel).await?;

    let role_permission: i64 =
        sqlx::query_scalar("SELECT permission FROM roles WHERE role_id = $1")
            .bind(role_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    let member_roles: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM user_roles WHERE user_id = $1 AND role_id = $2")
            .bind(user_id.get() as i64)
            .bind(role_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    let overwrites: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM channel_permissions WHERE channel_id = $1")
            .bind(channel_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    assert_eq!(role_permission, 0);
    assert_eq!(member_roles, 0);
    assert_eq!(overwrites, 0);

    crate::database::guild_cache::sync_live_member_roles(&pool, guild_id, user_id, &[role_id])
        .await?;
    channel.permission_overwrites = vec![PermissionOverwrite {
        allow: Permissions::CONNECT,
        deny: Permissions::empty(),
        kind: PermissionOverwriteType::Role(role_id),
    }];
    crate::database::guild_cache::sync_live_channel(&pool, &channel).await?;

    crate::database::guild_cache::delete_live_member(&pool, guild_id, user_id).await?;
    crate::database::guild_cache::delete_live_role(&pool, role_id).await?;
    crate::database::guild_cache::delete_live_channel(&pool, channel_id).await?;

    let member_roles: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM user_roles WHERE user_id = $1")
            .bind(user_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    let role: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM roles WHERE role_id = $1")
        .bind(role_id.get() as i64)
        .fetch_one(&pool)
        .await?;
    let channel: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM channels WHERE channel_id = $1")
        .bind(channel_id.get() as i64)
        .fetch_one(&pool)
        .await?;
    let role_overwrites: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM channel_permissions WHERE kind = 'role' AND target_id = $1",
    )
    .bind(role_id.get() as i64)
    .fetch_one(&pool)
    .await?;
    assert_eq!(member_roles, 0);
    assert_eq!(role, 0);
    assert_eq!(channel, 0);
    assert_eq!(role_overwrites, 0);

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn guild_owner_update_records_the_new_owner(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = GuildId::new(unique_id() as u64);
    let old_owner_id = UserId::new(guild_id.get() + 1);
    let new_owner_id = UserId::new(guild_id.get() + 2);

    sqlx::query("INSERT INTO guilds (id, owner_id) VALUES ($1, $2)")
        .bind(guild_id.get() as i64)
        .bind(old_owner_id.get() as i64)
        .execute(&pool)
        .await?;

    let mut guild = serenity::model::guild::Guild::default();
    guild.id = guild_id;
    guild.owner_id = new_owner_id;
    crate::database::guild_cache::sync_guild_info(&pool, &guild.into()).await?;

    let owner_id = sqlx::query_scalar::<_, i64>("SELECT owner_id FROM guilds WHERE id = $1")
        .bind(guild_id.get() as i64)
        .fetch_one(&pool)
        .await?;
    assert_eq!(owner_id, new_owner_id.get() as i64);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn guild_syncs_leave_the_seeded_dev_guilds_alone(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    // `user_guilds` holds only dev-login seeds: ownership moving and the dev
    // account leaving the guild in Discord change nothing there.
    let guild_id = GuildId::new(unique_id() as u64);
    let old_owner_id = UserId::new(guild_id.get() + 1);
    let new_owner_id = UserId::new(guild_id.get() + 2);
    let dev_id = UserId::new(guild_id.get() + 3);

    sqlx::query("INSERT INTO guilds (id, owner_id) VALUES ($1, $2)")
        .bind(guild_id.get() as i64)
        .bind(old_owner_id.get() as i64)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO user_guilds (id, user_id, name, owner, permissions, features)
         VALUES ($1, $2, 'dev seed', true, 8, ARRAY[]::text[])",
    )
    .bind(guild_id.get() as i64)
    .bind(dev_id.get() as i64)
    .execute(&pool)
    .await?;
    let seeded = || {
        sqlx::query_as::<_, (i64, bool, String)>(
            "SELECT user_id, owner, xmin::text FROM user_guilds WHERE id = $1",
        )
        .bind(guild_id.get() as i64)
        .fetch_all(&pool)
    };
    let before = seeded().await?;

    let mut guild = Guild::default();
    guild.id = guild_id;
    guild.owner_id = new_owner_id;
    crate::database::guild_cache::sync_new_guild(&pool, &guild).await?;
    crate::database::guild_cache::sync_guild_info(&pool, &guild.into()).await?;
    crate::database::guild_cache::delete_live_member(&pool, guild_id, dev_id).await?;

    assert_eq!(seeded().await?, before);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn local_disconnect_releases_only_current_owner_lease(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let base = unique_id();
    let own_guild = GuildId::new(base as u64);
    let other_guild = GuildId::new((base + 1) as u64);
    let own_runtime = test_runtime(format!("test-local-disconnect-{base}"));
    let other_runtime = test_runtime(format!("test-other-owner-{base}"));

    crate::deployment::upsert_instance(&pool, &own_runtime).await?;
    crate::deployment::upsert_instance(&pool, &other_runtime).await?;
    crate::deployment::claim_voice_session(
        &pool,
        &own_runtime,
        own_guild,
        ChannelId::new((base + 10) as u64),
    )
    .await?;
    crate::deployment::claim_voice_session(
        &pool,
        &other_runtime,
        other_guild,
        ChannelId::new((base + 11) as u64),
    )
    .await?;

    let data = Arc::new(RwLock::new(TypeMap::new()));
    {
        let mut data_write = data.write().await;
        data_write.insert::<songbird::SongbirdKey>(songbird::Songbird::serenity());
        data_write.insert::<crate::runtime::RuntimeStateKey>(own_runtime.clone());
    }

    let report = crate::events::voice::teardown_voice_session_with_operation(
        &data,
        &pool,
        own_guild,
        None,
        crate::events::voice_receiver::DepartureNotify::Registry,
    )
    .await;
    assert!(!report.had_call);
    assert!(!report.connected_after);

    let own_leases = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM voice_session_leases
          WHERE guild_id = $1 AND owner_instance_id = $2",
    )
    .bind(own_guild.get() as i64)
    .bind(&own_runtime.config().instance_id)
    .fetch_one(&pool)
    .await?;
    let other_leases = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM voice_session_leases
          WHERE guild_id = $1 AND owner_instance_id = $2",
    )
    .bind(other_guild.get() as i64)
    .bind(&other_runtime.config().instance_id)
    .fetch_one(&pool)
    .await?;

    assert_eq!(own_leases, 0);
    assert_eq!(other_leases, 1);
    Ok(())
}

async fn stored_grpc_address(
    pool: &PgPool,
    instance_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT grpc_address FROM bot_instances WHERE instance_id = $1",
    )
    .bind(instance_id)
    .fetch_one(pool)
    .await
}

/// The web server dials this address to reach whichever instance owns a guild's voice
/// lease, and the deploy engine hands every release a fresh port, so the heartbeat has
/// to keep it current rather than only writing it once at boot.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn upsert_instance_refreshes_the_grpc_address(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let instance_id = format!("test-grpc-address-{}", unique_id());
    let first = test_runtime_at(instance_id.clone(), Some("127.0.0.1:40000".to_string()));
    crate::deployment::upsert_instance(&pool, &first).await?;
    assert_eq!(
        stored_grpc_address(&pool, &instance_id).await?,
        Some("127.0.0.1:40000".to_string())
    );

    let restarted = test_runtime_at(instance_id.clone(), Some("127.0.0.1:40123".to_string()));
    crate::deployment::upsert_instance(&pool, &restarted).await?;
    assert_eq!(
        stored_grpc_address(&pool, &instance_id).await?,
        Some("127.0.0.1:40123".to_string())
    );
    Ok(())
}

/// An instance with no resolvable address must still register: the column is advisory,
/// and refusing the heartbeat would cost it every lease it holds.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn upsert_instance_tolerates_a_missing_grpc_address(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let instance_id = format!("test-no-grpc-address-{}", unique_id());
    let runtime = test_runtime_at(instance_id.clone(), None);

    crate::deployment::upsert_instance(&pool, &runtime).await?;

    assert_eq!(stored_grpc_address(&pool, &instance_id).await?, None);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn guild_present_sync_prunes_guilds_the_bot_left(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_a = GuildId::new(unique_id() as u64);
    let guild_b = GuildId::new(guild_a.get() + 1);
    let guild_c = GuildId::new(guild_a.get() + 2);

    sqlx::query("INSERT INTO guilds_present (guild_id) VALUES ($1), ($2), ($3)")
        .bind(guild_a.get() as i64)
        .bind(guild_b.get() as i64)
        .bind(guild_c.get() as i64)
        .execute(&pool)
        .await?;

    // The bot's guild set is now A + C; B was left behind while running and
    // must be pruned by the next presence sync.
    crate::database::guild_cache::sync_present_guild_ids(&pool, &[guild_a, guild_c]).await?;

    let present =
        sqlx::query_scalar::<_, i64>("SELECT guild_id FROM guilds_present ORDER BY guild_id")
            .fetch_all(&pool)
            .await?;
    assert_eq!(present, vec![guild_a.get() as i64, guild_c.get() as i64]);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn remove_guild_present_drops_departed_guild(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = GuildId::new(unique_id() as u64);
    sqlx::query("INSERT INTO guilds_present (guild_id) VALUES ($1)")
        .bind(guild_id.get() as i64)
        .execute(&pool)
        .await?;

    crate::database::guild_cache::remove_guild_present(&pool, guild_id).await?;

    let count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM guilds_present WHERE guild_id = $1")
            .bind(guild_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn sync_new_guild_populates_full_cache_and_presence(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let guild_id = GuildId::new(unique_id() as u64);
    let role_id = RoleId::new(guild_id.get() + 1);
    let channel_id = ChannelId::new(guild_id.get() + 2);
    let user_id = UserId::new(guild_id.get() + 3);

    let mut role = Role::default();
    role.id = role_id;
    role.guild_id = guild_id;
    role.name = "new-guild-role".to_string();
    role.permissions = Permissions::VIEW_CHANNEL | Permissions::CONNECT;
    let mut colours = RoleColours::default();
    colours.primary_colour = Colour(0x112233);
    colours.secondary_colour = Some(Colour(0x445566));
    role.colours = colours;

    let mut channel = GuildChannel::default();
    channel.id = channel_id;
    channel.guild_id = guild_id;
    channel.kind = ChannelType::Voice;
    channel.permission_overwrites = vec![PermissionOverwrite {
        allow: Permissions::CONNECT,
        deny: Permissions::empty(),
        kind: PermissionOverwriteType::Role(role_id),
    }];

    let mut member = Member::default();
    member.guild_id = guild_id;
    let mut user = User::default();
    user.id = user_id;
    member.user = user;
    member.roles = vec![role_id];

    let mut guild = Guild::default();
    guild.id = guild_id;
    guild.owner_id = user_id;
    guild.roles.insert(role_id, role);
    guild.channels.insert(channel_id, channel);
    guild.members.insert(user_id, member);

    crate::database::guild_cache::sync_new_guild(&pool, &guild).await?;

    let roles = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM roles WHERE guild_id = $1")
        .bind(guild_id.get() as i64)
        .fetch_one(&pool)
        .await?;
    assert_eq!(roles, 1);
    let role_colors =
        sqlx::query("SELECT color, color_secondary, color_tertiary FROM roles WHERE role_id = $1")
            .bind(role_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    assert_eq!(role_colors.get::<i64, _>("color"), 0x112233);
    assert_eq!(
        role_colors.get::<Option<i64>, _>("color_secondary"),
        Some(0x445566)
    );
    assert_eq!(role_colors.get::<Option<i64>, _>("color_tertiary"), None);
    let channels =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM channels WHERE guild_id = $1")
            .bind(guild_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    assert_eq!(channels, 1);
    let overwrites = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM channel_permissions WHERE channel_id = $1",
    )
    .bind(channel_id.get() as i64)
    .fetch_one(&pool)
    .await?;
    assert_eq!(overwrites, 1);
    let user_roles =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM user_roles WHERE user_id = $1")
            .bind(user_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    assert_eq!(user_roles, 1);
    let owner = sqlx::query_scalar::<_, i64>("SELECT owner_id FROM guilds WHERE id = $1")
        .bind(guild_id.get() as i64)
        .fetch_one(&pool)
        .await?;
    assert_eq!(owner, user_id.get() as i64);
    let present =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM guilds_present WHERE guild_id = $1")
            .bind(guild_id.get() as i64)
            .fetch_one(&pool)
            .await?;
    assert_eq!(present, 1);
    Ok(())
}

/// Ages one recorder heartbeat row past `STALE_AFTER_SECONDS`.
async fn stale_recorder(pool: &PgPool, recorder_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE recorder_heartbeats SET heartbeat_at = now() - interval '3 minutes'
          WHERE recorder_id = $1",
    )
    .bind(recorder_id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn zombie_ids(pool: &PgPool) -> Result<Vec<i64>, DbError> {
    Ok(recordings::zombie_recordings(pool)
        .await?
        .into_iter()
        .map(|zombie| zombie.audio_file_id)
        .collect())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_recording_is_live_only_while_its_recorder_heartbeats(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let base = unique_id();
    let owner = format!("test-recorder-liveness-{base}");
    let recorder = format!("{owner}-recorder");
    insert_test_instance(&pool, &owner).await?;
    let now = chrono::Utc::now();
    let handle = recordings::create_recording_for_test(
        &pool,
        base,
        base + 1,
        base + 2,
        now,
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &recorder,
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;
    let stamp_target = |pool: PgPool| async move {
        stamps::active_recording_for_stamp(&pool, base + 2, base, base + 1, now.timestamp_millis())
            .await
    };

    // Creating the file refreshed its recorder, so it is live at once.
    assert!(stamp_target(pool.clone()).await?.is_some());
    assert!(zombie_ids(&pool).await?.is_empty());

    stale_recorder(&pool, &recorder).await?;
    assert!(stamp_target(pool.clone()).await?.is_none());
    assert_eq!(zombie_ids(&pool).await?, vec![handle.audio_file_id]);

    recordings::heartbeat_recorder(&pool, &recorder, &owner, base).await?;
    assert!(zombie_ids(&pool).await?.is_empty());

    recordings::end_recorder(&pool, &recorder).await?;
    assert_eq!(zombie_ids(&pool).await?, vec![handle.audio_file_id]);
    Ok(())
}

/// After a crash, systemd restarts the release with the same instance id
/// within seconds. The new process's actors have new ids, so the dead
/// process's files stop counting as live even though the instance does, and
/// startup recovery reclaims the session.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_restarted_process_does_not_keep_its_predecessors_recordings_live(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let base = unique_id();
    let owner = format!("test-restarted-recorder-{base}");
    insert_test_instance(&pool, &owner).await?;
    let crashed = format!("{owner}-crashed");
    let handle = recordings::create_recording_for_test(
        &pool,
        base,
        base + 1,
        base + 2,
        chrono::Utc::now(),
        recordings::RecordingOwner {
            instance_id: &owner,
            recorder_id: &crashed,
            voice_session_hash: None,
        },
        temporary.path(),
    )
    .await?;

    // While the crashed actor's row is fresh, recovery leaves the session to
    // whichever process may still be writing it.
    let report =
        logical_recordings::recover_stale_sessions(&pool, 1_700_300_020_000, 45, Some(&owner))
            .await?;
    assert_eq!(report.stale_active_finalized, 0);

    stale_recorder(&pool, &crashed).await?;
    recordings::heartbeat_recorder(&pool, &format!("{owner}-restarted"), &owner, base).await?;
    assert_eq!(zombie_ids(&pool).await?, vec![handle.audio_file_id]);
    let report =
        logical_recordings::recover_stale_sessions(&pool, 1_700_300_020_000, 45, Some(&owner))
            .await?;
    assert_eq!(report.stale_active_finalized, 1);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn startup_sweeps_only_stale_recorder_rows(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    recordings::heartbeat_recorder(&pool, "fresh", "test-instance", 1).await?;
    recordings::heartbeat_recorder(&pool, "stale", "test-instance", 2).await?;
    stale_recorder(&pool, "stale").await?;

    assert_eq!(recordings::delete_stale_recorders(&pool).await?, 1);
    let left: Vec<String> = sqlx::query_scalar("SELECT recorder_id FROM recorder_heartbeats")
        .fetch_all(&pool)
        .await?;
    assert_eq!(left, vec!["fresh".to_string()]);
    Ok(())
}

fn connected_pod(name: &str) -> Arc<RuntimeState> {
    let state = RuntimeState::new(RuntimeConfig {
        pod_name: Some(name.into()),
        ..test_runtime(name.into()).config().clone()
    });
    {
        let mut a = state.admission();
        a.cache = true;
        a.gateway = true;
        a.grpc = true;
    }
    state
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_live_loadtest_agent_cannot_delay_cold_start_or_become_leader(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::*;
    // The web harness heartbeats this legacy-shaped row while fixtures exist.
    let fixture = "loadtest-agent-8901";
    insert_test_instance(&pool, fixture).await?;
    let pod = connected_pod("candidate");
    heartbeat(&pool, &pod, true, &[]).await?;
    assert!(pod.admits_work());
    assert!(pod.maintains_caches());
    insert_test_instance(&pool, fixture).await?;
    heartbeat(&pool, &pod, true, &[]).await?;
    assert!(pod.maintains_caches());

    // The simulator writes live recordings without a Discord voice lease.
    let temp = tempfile::tempdir()?;
    recordings::create_recording_for_test(
        &pool,
        41,
        50,
        11,
        chrono::Utc::now(),
        recordings::RecordingOwner {
            instance_id: fixture,
            recorder_id: "synthetic-recorder",
            voice_session_hash: None,
        },
        temp.path(),
    )
    .await?;
    let report = logical_recordings::recover_stale_sessions(
        &pool,
        chrono::Utc::now().timestamp_millis(),
        120,
        None,
    )
    .await?;
    assert_eq!(report.stale_active_finalized, 0);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_warming_pod_yields_to_legacy_until_the_last_incumbent_drains(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::*;
    insert_test_instance(&pool, "legacy").await?;
    let service = test_runtime("systemd".into());
    heartbeat(&pool, &service, true, &[]).await?;
    assert!(service.admits_work());
    assert!(!service.maintains_caches());
    let pod = connected_pod("candidate");
    heartbeat(&pool, &pod, true, &[]).await?;
    assert!(!pod.admits_work());
    let guild = GuildId::new(101);
    let channel = ChannelId::new(10);
    assert_eq!(
        claim_voice_session(&pool, &pod, guild, channel).await?,
        VoiceLeaseClaim::Closed
    );
    assert!(!claim_interaction(&pool, &pod, None, 1).await?);
    assert_eq!(
        claim_voice_session(&pool, &service, guild, channel).await?,
        VoiceLeaseClaim::Claimed
    );
    sqlx::query("UPDATE bot_instances SET state='stopped' WHERE instance_id='legacy'")
        .execute(&pool)
        .await?;
    heartbeat(&pool, &service, true, &[101]).await?;
    assert!(service.maintains_caches());
    heartbeat(&pool, &pod, true, &[]).await?;
    assert!(!pod.admits_work());
    service.start_drain(true);
    assert_eq!(heartbeat(&pool, &service, true, &[101]).await?, [101]);
    heartbeat(&pool, &pod, true, &[]).await?;
    assert!(pod.maintains_caches());
    assert!(matches!(
        claim_voice_session(&pool, &pod, guild, channel).await?,
        VoiceLeaseClaim::OwnedByOther(_)
    ));
    assert!(!claim_interaction(&pool, &pod, Some(guild), 2).await?);
    assert!(claim_interaction(&pool, &service, Some(guild), 2).await?);
    assert!(!claim_interaction(&pool, &service, None, 3).await?);
    assert_eq!(
        claim_voice_session(&pool, &service, GuildId::new(102), channel).await?,
        VoiceLeaseClaim::Closed
    );
    heartbeat(&pool, &pod, false, &[]).await?;
    assert!(!pod.admits_work());
    assert!(!claim_interaction(&pool, &pod, None, 4).await?);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn restarts_cannot_borrow_warmup_or_reassign_a_live_call(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::*;
    use tokio::time::Instant;

    let a = connected_pod("incumbent");
    let first = GuildId::new(1);
    let second = GuildId::new(2);
    let channel = ChannelId::new(10);
    heartbeat(&pool, &a, true, &[]).await?;
    assert_eq!(
        claim_voice_session(&pool, &a, first, channel).await?,
        VoiceLeaseClaim::Claimed
    );

    // Drive the application's warm-up clock independently of PostgreSQL.
    // Each crash leaves the previous process's row behind.
    for incarnation in ["candidate-1", "candidate-2"] {
        let b = connected_pod(incarnation);
        upsert_instance(&pool, &b).await?;
        let start = Instant::now();
        for second_tick in (0..120).step_by(10).chain([119]) {
            let now = start + Duration::from_secs(second_tick);
            assert!(!b.admission().check(now, true, true));
            if second_tick == 60 {
                assert_eq!(
                    claim_voice_session(&pool, &b, second, channel).await?,
                    VoiceLeaseClaim::Closed
                );
                if incarnation == "candidate-1" {
                    assert_eq!(
                        claim_voice_session(&pool, &a, second, channel).await?,
                        VoiceLeaseClaim::Claimed
                    );
                }
            }
        }
        assert!(!claim_interaction(&pool, &b, None, 100).await?);
    }
    let ready = connected_pod("candidate-3");
    let start = Instant::now() - Duration::from_secs(120);
    for tick in (0..120).step_by(10) {
        assert!(
            !ready
                .admission()
                .check(start + Duration::from_secs(tick), true, true)
        );
    }
    heartbeat(&pool, &ready, true, &[]).await?;
    assert!(ready.admits_work());
    // Crash during overlap, then expire just this process's heartbeat.
    drop(ready);
    sqlx::query("UPDATE bot_instances SET heartbeat_at=now()-interval '121 seconds' WHERE instance_id='candidate-3'")
        .execute(&pool).await?;
    let restarted = connected_pod("candidate-4");
    heartbeat(&pool, &restarted, true, &[]).await?;
    assert!(!restarted.admits_work());
    for guild in [first, second] {
        assert_eq!(
            active_lease_owner(&pool, guild).await?.as_deref(),
            Some("incumbent")
        );
    }
    a.start_drain(true);
    heartbeat(&pool, &a, true, &[1, 2]).await?;
    heartbeat(&pool, &restarted, true, &[]).await?;
    assert!(restarted.maintains_caches());
    a.gateway(false);
    a.gateway(true);
    heartbeat(&pool, &a, true, &[1, 2]).await?;
    assert!(!a.maintains_caches());
    assert!(!claim_interaction(&pool, &restarted, Some(first), 101).await?);
    assert!(claim_interaction(&pool, &a, Some(first), 101).await?);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn duplicate_discord_delivery_has_one_attempt_even_if_the_winner_crashes(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::*;
    let a = test_runtime("a".into());
    let b = test_runtime("b".into());
    heartbeat(&pool, &a, true, &[]).await?;
    heartbeat(&pool, &b, true, &[]).await?;
    for (id, guild) in [
        (100, None),
        (101, Some(GuildId::new(5))),
        (102, Some(GuildId::new(5))),
    ] {
        let (first, second) = tokio::try_join!(
            claim_interaction(&pool, &a, guild, id),
            claim_interaction(&pool, &b, guild, id)
        )?;
        assert_ne!(first, second);
        // No action follows the insert. A retry still must not execute it.
        assert!(!claim_interaction(&pool, &b, guild, id).await?);
    }
    sqlx::query("UPDATE discord_interaction_claims SET claimed_at=now()-interval '25 hours' WHERE interaction_id=100").execute(&pool).await?;
    assert_eq!(prune_interactions(&pool).await?, 1);
    assert!(!claim_interaction(&pool, &a, None, 101).await?);
    pool.close().await;
    assert!(claim_interaction(&pool, &a, None, 103).await.is_err());
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn only_confirmed_calls_renew_and_a_stale_recorder_cannot_resume_or_finalize(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::*;
    let a = test_runtime("a".into());
    let b = test_runtime("b".into());
    let channel = ChannelId::new(50);
    let guild = GuildId::new(41);
    heartbeat(&pool, &a, true, &[]).await?;
    heartbeat(&pool, &b, true, &[]).await?;
    for g in [guild, GuildId::new(42)] {
        assert_eq!(
            claim_voice_session(&pool, &a, g, channel).await?,
            VoiceLeaseClaim::Claimed
        );
    }
    let temp = tempfile::tempdir()?;
    let create = |user| {
        recordings::create_recording_for_test(
            &pool,
            41,
            50,
            user,
            chrono::Utc::now(),
            recordings::RecordingOwner {
                instance_id: "a",
                recorder_id: "recorder-a",
                voice_session_hash: None,
            },
            temp.path(),
        )
    };
    let fragment = create(11).await?;
    assert_eq!(heartbeat(&pool, &a, true, &[42]).await?, [42]);
    sqlx::query("UPDATE voice_session_leases SET heartbeat_at=now()-interval '121 seconds' WHERE guild_id=41").execute(&pool).await?;
    assert_eq!(heartbeat(&pool, &a, true, &[41, 42]).await?, [42]);
    assert!(active_lease_owner(&pool, guild).await?.is_none());
    assert_eq!(
        claim_voice_session(&pool, &b, guild, channel).await?,
        VoiceLeaseClaim::Claimed
    );
    assert!(create(12).await.is_err());
    let now = chrono::Utc::now().timestamp_millis();
    assert!(
        !logical_recordings::pause_session(
            &pool,
            logical_recordings::PauseRequest {
                recording_session_id: fragment.recording_session_id,
                at_ms: now,
                reason: "disconnect",
                from_channel_id: Some(50),
                to_channel_id: None,
                has_afk_channel: false,
                starts_grace: true,
                pending_cap_seconds: 600,
                owner_instance_id: "a",
            }
        )
        .await?
    );
    assert!(
        logical_recordings::resume_pending_user(&pool, 41, 11, 50, now, "a")
            .await
            .is_err()
    );
    assert!(
        recordings::finalize_recording(&pool, fragment.audio_file_id, "a", 500, 1)
            .await
            .is_err()
    );
    assert_eq!(release_voice_session(&pool, &a, guild).await?, 0);
    assert_eq!(
        active_lease_owner(&pool, guild).await?.as_deref(),
        Some("b")
    );
    let report = logical_recordings::recover_stale_sessions(
        &pool,
        chrono::Utc::now().timestamp_millis(),
        120,
        None,
    )
    .await?;
    assert_eq!(report.stale_active_finalized, 1);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn three_draining_instances_keep_only_their_own_calls(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::*;
    let mut owners = Vec::new();
    for id in 1..=4 {
        let bot = test_runtime(format!("bot-{id}"));
        let guild = GuildId::new(id);
        heartbeat(&pool, &bot, true, &[]).await?;
        assert!(bot.maintains_caches());
        assert_eq!(
            claim_voice_session(&pool, &bot, guild, ChannelId::new(10)).await?,
            VoiceLeaseClaim::Claimed
        );
        if id < 4 {
            bot.start_drain(true);
        }
        heartbeat(&pool, &bot, true, &[id as i64]).await?;
        owners.push((bot, guild));
    }
    for (bot, guild) in owners.into_iter().rev() {
        assert_eq!(
            active_lease_owner(&pool, guild).await?.as_ref(),
            Some(&bot.config().instance_id)
        );
        assert_eq!(bot.admits_work(), guild.get() == 4);
        assert_eq!(release_voice_session(&pool, &bot, guild).await?, 1);
        mark_instance_stopped(&pool, &bot.config().instance_id).await?;
    }
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn simultaneous_cold_starts_admit_one_pod_and_warm_the_other(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::database::runtime::{heartbeat, upsert_instance};
    let (a, b) = (connected_pod("a"), connected_pod("b"));
    tokio::try_join!(upsert_instance(&pool, &a), upsert_instance(&pool, &b))?;
    tokio::try_join!(
        heartbeat(&pool, &a, true, &[]),
        heartbeat(&pool, &b, true, &[])
    )?;
    assert_ne!(a.admits_work(), b.admits_work());
    let (leader, waiting) = if a.admits_work() { (a, b) } else { (b, a) };
    assert!(leader.maintains_caches());
    assert!(!waiting.maintains_caches());
    pool.close().await;
    assert!(heartbeat(&pool, &waiting, true, &[]).await.is_err());
    assert!(!waiting.admits_work());
    Ok(())
}

mod restart;
