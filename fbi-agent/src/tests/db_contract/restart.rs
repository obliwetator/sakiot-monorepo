use super::{connected_pod, insert_test_instance};
use crate::database::{
    DbError, logical_recordings, opt_outs,
    recordings::{self, RecordingHandle, RecordingOwner},
    runtime::{
        VoiceLeaseClaim, active_lease_owner, claim_voice_session, heartbeat, mark_instance_stopped,
        stop_crashed_predecessors,
    },
};
use crate::events::ogg_opus_writer::OggOpusWriter;
use crate::runtime::{RuntimeConfig, RuntimeState};
use serenity::model::id::{ChannelId, GuildId};
use sqlx::PgPool;
use std::{path::Path, sync::Arc};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const START: i64 = 1_798_000_000_000;
const END: i64 = START + 1_000;

fn owner(instance: &'static str, hash: Option<u8>) -> RecordingOwner<'static> {
    RecordingOwner {
        instance_id: instance,
        recorder_id: if instance == "before" {
            "old-writer"
        } else {
            "new-writer"
        },
        voice_session_hash: hash.map(|n| [n; 32]),
    }
}

async fn open(
    pool: &PgPool,
    root: &Path,
    user: i64,
    channel: i64,
    at_ms: i64,
    writer: RecordingOwner<'_>,
) -> Result<RecordingHandle, DbError> {
    recordings::create_recording_for_test(
        pool,
        1,
        channel,
        user,
        chrono::DateTime::from_timestamp_millis(at_ms).unwrap(),
        writer,
        root,
    )
    .await
}

async fn before(pool: &PgPool, root: &Path, user: i64) -> Result<i64, Box<dyn std::error::Error>> {
    let first = open(
        pool,
        root,
        user,
        2,
        START,
        owner("before", Some(user as u8)),
    )
    .await?;
    // Drop finishes the file. Cut the last page mid-write to simulate a
    // crash after exactly two complete pages (50 x 20 ms).
    let mut bytes = Vec::new();
    OggOpusWriter::new(&mut bytes, 42, 0)?.write_silence(51)?;
    bytes.pop();
    std::fs::write(format!("{}.ogg", first.path), bytes)?;
    Ok(first.recording_session_id)
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn three_tracks_resume_with_exact_gaps_and_original_ids(pool: PgPool) -> TestResult {
    let root = tempfile::tempdir()?;
    insert_test_instance(&pool, "before").await?;
    let mut tracks = Vec::new();
    for user in 1..=3 {
        tracks.push((user, before(&pool, root.path(), user).await?));
    }
    let cleanup = mark_instance_stopped(&pool, "before").await?;
    assert_eq!(cleanup.recordings_closed, 3);
    insert_test_instance(&pool, "after").await?;
    for ((user, id), gap) in tracks.into_iter().zip([62_512, 63_000, 64_879]) {
        let resumed = open(
            &pool,
            root.path(),
            user,
            2,
            END + gap,
            owner("after", Some(user as u8)),
        )
        .await?;
        assert_eq!(resumed.recording_session_id, id);
        assert_eq!(resumed.segment_index, 1);
        assert_eq!(resumed.initial_silence_ms, 0);
        let recorded: (i64,i64,i64,i64) = sqlx::query_as(
            "SELECT af.end_ts, (extract(epoch from g.started_at)*1000)::bigint,
                    (extract(epoch from g.ended_at)*1000)::bigint, (e.details->>'duration_ms')::bigint
             FROM recording_gaps g
             JOIN recording_session_events e USING (recording_session_id)
             JOIN audio_files af USING (recording_session_id)
             WHERE g.recording_session_id=$1 AND af.segment_index=0 AND g.reason='restart'
               AND e.event_type='recording_restart' AND e.occurred_at=g.started_at")
            .bind(id).fetch_one(&pool).await?;
        assert_eq!(recorded, (END, END, END + gap, gap));
    }
    logical_recordings::recover_stale_sessions(&pool, END + 70_000, 120, None).await?;
    let counts:(i64,i64,i64,i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM recording_sessions),
                (SELECT count(*) FROM recording_sessions WHERE state='active' AND ended_at IS NULL
                 AND end_reason IS NULL AND owner_instance_id='after'),
                (SELECT count(*) FROM audio_files),
                (SELECT count(*) FROM recording_session_events WHERE event_type='recording_restart')")
        .fetch_one(&pool).await?;
    assert_eq!(counts, (3, 3, 6, 3));
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn stale_writer_recovers_before_or_after_the_reaper(pool: PgPool) -> TestResult {
    let root = tempfile::tempdir()?;
    insert_test_instance(&pool, "before").await?;
    insert_test_instance(&pool, "after").await?;
    let first = before(&pool, root.path(), 1).await?;
    let second = before(&pool, root.path(), 2).await?;
    let new = owner("after", Some(1));
    sqlx::query("UPDATE bot_instances SET heartbeat_at=now()-interval '3 minutes' WHERE instance_id='before'")
        .execute(&pool).await?;
    let recovered = open(&pool, root.path(), 1, 2, END + 130_000, new).await?;
    assert_eq!(recovered.recording_session_id, first);
    assert_eq!(recordings::mark_zombie_recordings_reaped(&pool).await?, 1);
    let report =
        logical_recordings::recover_stale_sessions(&pool, END + 130_000, 120, None).await?;
    assert_eq!(report.stale_active_finalized, 1);
    let recovered = open(
        &pool,
        root.path(),
        2,
        2,
        END + 131_000,
        owner("after", Some(2)),
    )
    .await?;
    assert_eq!(recovered.recording_session_id, second);
    let gaps: Vec<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch from started_at)*1000)::bigint FROM recording_gaps",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(gaps, vec![END, END]);
    Ok(())
}

/// systemd restarts a crashed bot within seconds, under the same instance id.
/// Its dead recorder then looks live for two more minutes, which must not
/// keep the new one from recording. Another instance that takes the guild over
/// can find such a writer too.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_crashed_service_records_again_at_once(pool: PgPool) -> TestResult {
    let root = tempfile::tempdir()?;
    insert_test_instance(&pool, "before").await?;
    let session = before(&pool, root.path(), 1).await?;
    // The startup cleanup leaves a session alone while its file looks live.
    logical_recordings::recover_stale_sessions(&pool, END + 2_000, 120, Some("before")).await?;
    let next = open(
        &pool,
        root.path(),
        1,
        2,
        END + 3_000,
        RecordingOwner {
            recorder_id: "restarted",
            ..owner("before", Some(1))
        },
    )
    .await?;
    assert_eq!(next.recording_session_id, session);
    assert_eq!(next.segment_index, 1);
    insert_test_instance(&pool, "after").await?;
    let taken_over = open(
        &pool,
        root.path(),
        1,
        2,
        END + 4_000,
        owner("after", Some(1)),
    )
    .await?;
    assert_eq!(taken_over.recording_session_id, session);
    assert_eq!(taken_over.segment_index, 2);
    let gaps: i64 = sqlx::query_scalar("SELECT count(*) FROM recording_gaps")
        .fetch_one(&pool)
        .await?;
    assert_eq!(gaps, 0);
    Ok(())
}

/// A process of the pod `pod`, connected and healthy.
fn pod_process(pod: &str, instance_id: &str) -> Arc<RuntimeState> {
    let healthy = connected_pod(pod);
    let state = RuntimeState::new(RuntimeConfig {
        instance_id: instance_id.into(),
        ..healthy.config().clone()
    });
    *state.admission() = std::mem::take(&mut *healthy.admission());
    state
}

/// Kubernetes restarts a crashed container in the same pod, under a new
/// instance id. The crashed process is certainly gone, so its call and its
/// recording continue at once. Another pod's bot may be alive and keeps its own.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_restart_in_the_same_pod_takes_its_call_over_at_once(pool: PgPool) -> TestResult {
    let root = tempfile::tempdir()?;
    let (ours, theirs, channel) = (GuildId::new(1), GuildId::new(5), ChannelId::new(2));
    let draining = pod_process("bot-old", "draining");
    heartbeat(&pool, &draining, true, &[]).await?;
    assert_eq!(
        claim_voice_session(&pool, &draining, theirs, channel).await?,
        VoiceLeaseClaim::Claimed
    );
    draining.start_drain(true);
    heartbeat(&pool, &draining, true, &[5]).await?;

    let crashed = pod_process("bot-new", "before");
    heartbeat(&pool, &crashed, true, &[]).await?;
    assert_eq!(
        claim_voice_session(&pool, &crashed, ours, channel).await?,
        VoiceLeaseClaim::Claimed
    );
    let session = before(&pool, root.path(), 1).await?;

    let restarted = pod_process("bot-new", "after");
    assert_eq!(stop_crashed_predecessors(&pool, &restarted).await?, 1);
    heartbeat(&pool, &restarted, true, &[]).await?;
    assert!(restarted.admits_work());
    assert_eq!(
        claim_voice_session(&pool, &restarted, ours, channel).await?,
        VoiceLeaseClaim::Claimed
    );
    let resumed = open(
        &pool,
        root.path(),
        1,
        2,
        END + 4_000,
        owner("after", Some(1)),
    )
    .await?;
    assert_eq!(resumed.recording_session_id, session);
    assert_eq!(resumed.segment_index, 1);
    let gaps: Vec<f64> = sqlx::query_scalar(
        "SELECT extract(epoch FROM ended_at - started_at)::float8 FROM recording_gaps",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(gaps, [4.0]);

    assert_eq!(
        active_lease_owner(&pool, theirs).await?.as_deref(),
        Some("draining")
    );
    assert_eq!(stop_crashed_predecessors(&pool, &restarted).await?, 0);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn never_join_unrelated_or_removed_recordings(pool: PgPool) -> TestResult {
    let root = tempfile::tempdir()?;
    insert_test_instance(&pool, "before").await?;
    for user in 1..=8 {
        before(&pool, root.path(), user).await?;
    }
    mark_instance_stopped(&pool, "before").await?;
    insert_test_instance(&pool, "after").await?;
    sqlx::query("UPDATE recording_sessions SET deletion_requested_at=now() WHERE user_id=5")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE recording_sessions SET end_reason='pending_grace_expired' WHERE user_id=6")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE audio_files SET voice_session_hash=NULL WHERE user_id=7")
        .execute(&pool)
        .await?;
    for (user, channel, gap, hash) in [
        (1, 2, 1000, Some(9)),
        (2, 2, 1000, None),
        (3, 9, 1000, Some(3)),
        (4, 2, 300_001, Some(4)),
        (5, 2, 1000, Some(5)),
        (6, 2, 1000, Some(6)),
        (7, 2, 1000, Some(7)),
    ] {
        let next = open(
            &pool,
            root.path(),
            user,
            channel,
            END + gap,
            owner("after", hash),
        )
        .await?;
        assert_eq!(next.segment_index, 0, "user {user}");
    }
    opt_outs::set_opted_out(&pool, 1, 8, true).await?;
    assert!(matches!(
        open(
            &pool,
            root.path(),
            8,
            2,
            END + 2000,
            owner("after", Some(8))
        )
        .await,
        Err(DbError::RecordingOptedOut)
    ));
    sqlx::query("INSERT INTO guild_recording_policy(guild_id,excluded_channel_ids) VALUES(1,ARRAY[2::bigint])")
        .execute(&pool).await?;
    assert!(matches!(
        open(
            &pool,
            root.path(),
            8,
            2,
            END + 2000,
            owner("after", Some(8))
        )
        .await,
        Err(DbError::RecordingExcluded)
    ));
    let gaps: i64 = sqlx::query_scalar("SELECT count(*) FROM recording_gaps")
        .fetch_one(&pool)
        .await?;
    assert_eq!(gaps, 0);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn failed_retry_and_second_restart_keep_one_gap_per_outage(pool: PgPool) -> TestResult {
    let root = tempfile::tempdir()?;
    insert_test_instance(&pool, "before").await?;
    let session = before(&pool, root.path(), 1).await?;
    mark_instance_stopped(&pool, "before").await?;
    insert_test_instance(&pool, "after").await?;
    let writer = owner("after", Some(1));
    // Reject the new fragment after gap insertion. Nothing may be published
    // by the failed transaction, including the session's new owner.
    sqlx::query("ALTER TABLE audio_files ADD CONSTRAINT reject_new CHECK(segment_index=0)")
        .execute(&pool)
        .await?;
    assert!(matches!(
        open(&pool, root.path(), 1, 2, END + 9000, writer).await,
        Err(DbError::Sqlx(_))
    ));
    sqlx::query("ALTER TABLE audio_files DROP CONSTRAINT reject_new")
        .execute(&pool)
        .await?;
    let next = open(&pool, root.path(), 1, 2, END + 10_000, writer).await?;
    assert_eq!(next.recording_session_id, session);
    let mut bytes = Vec::new();
    OggOpusWriter::new(&mut bytes, 42, 0)?.write_silence(25)?;
    std::fs::write(format!("{}.ogg", next.path), bytes)?;
    mark_instance_stopped(&pool, "after").await?;
    // A systemd release can reuse its instance ID on reboot.
    insert_test_instance(&pool, "after").await?;
    let last = open(
        &pool,
        root.path(),
        1,
        2,
        END + 30_500,
        RecordingOwner {
            recorder_id: "third",
            ..writer
        },
    )
    .await?;
    assert_eq!(last.recording_session_id, session);
    assert_eq!(last.segment_index, 2);
    let durations: Vec<i64> = sqlx::query_scalar(
        "SELECT (details->>'duration_ms')::bigint FROM recording_session_events
          WHERE event_type='recording_restart' ORDER BY occurred_at",
    )
    .fetch_all(&pool)
    .await?;
    assert_eq!(durations, vec![10_000, 20_000]);
    Ok(())
}
