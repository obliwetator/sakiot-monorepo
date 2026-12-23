use crate::cast::ToI64;
use sakiot_paths::{DataRoots, RecordingKey};
use serenity::model::id::{ChannelId, GuildId};
use sqlx::{Pool, Postgres};
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::database::DbResult;
use crate::runtime::RuntimeState;

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum VoiceLeaseClaim {
    Closed,
    Claimed,
    OwnedByOther(String),
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct StoppedInstanceCleanup {
    pub leases_deleted: u64,
    pub recordings_closed: u64,
    pub instances_updated: u64,
}

/// End timestamp for a recording whose owner stopped. The source file's last
/// write time is the closest honest estimate of when audio stopped; when the
/// file is gone, the start timestamp stays as the documented sentinel for
/// "closed without a measured end" (a zero-length recording).
fn recording_end_ts(start_ts: Option<i64>, file_modified_ms: Option<i64>) -> Option<i64> {
    let start = start_ts?;
    Some(match file_modified_ms {
        Some(modified) => start.max(modified),
        None => start,
    })
}

fn file_modified_ms(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    i64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

pub async fn upsert_instance(pool: &Pool<Postgres>, runtime: &RuntimeState) -> DbResult<()> {
    let _guard = runtime.publication.lock().await;
    let mut conn = pool.acquire().await?;
    publish(&mut conn, runtime, runtime.admits_work()).await
}

async fn publish(
    conn: &mut sqlx::PgConnection,
    runtime: &RuntimeState,
    eligible: bool,
) -> DbResult<()> {
    let config = runtime.config();
    let draining = runtime.is_draining();
    let (role, state) = if draining {
        ("drain", "draining")
    } else {
        ("active", "active")
    };
    sqlx::query!(
        "INSERT INTO bot_instances (
            instance_id, role, state, grpc_address, heartbeat_at, started_at,
            accepting_work, activated_at, release_id, pod_name, image_revision)
         VALUES ($1, $2, $3, $4, now(), now(), $5, CASE WHEN $5 THEN now() END, $6, $7, $8)
         ON CONFLICT (instance_id) DO UPDATE SET
            role = EXCLUDED.role,
            state = EXCLUDED.state,
            grpc_address = EXCLUDED.grpc_address,
            heartbeat_at = now(),
            accepting_work = EXCLUDED.accepting_work,
            activated_at = CASE
                WHEN bot_instances.state = 'stopped' THEN EXCLUDED.activated_at
                ELSE coalesce(bot_instances.activated_at, EXCLUDED.activated_at)
            END,
            release_id = EXCLUDED.release_id,
            pod_name = EXCLUDED.pod_name,
            image_revision = EXCLUDED.image_revision",
        config.instance_id,
        role,
        state,
        config.grpc_address,
        eligible && !draining,
        config.release_id,
        config.pod_name,
        config.image_revision
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Advisory locks in the bot's namespace, held until the transaction ends.
#[derive(Clone, Copy)]
pub(crate) enum BotLock {
    /// One leader refreshes the shared guild caches at a time.
    GuildCache = 1,
    /// Two simultaneous cold starts must not both see an empty registry.
    ColdStart = 2,
}

pub(crate) async fn lock_for_transaction(
    conn: &mut sqlx::PgConnection,
    lock: BotLock,
) -> DbResult<()> {
    sqlx::query!("SELECT pg_advisory_xact_lock(114677331, $1)", lock as i32)
        .execute(conn)
        .await?;
    Ok(())
}

pub(crate) async fn leader(conn: &mut sqlx::PgConnection, id: &str) -> DbResult<bool> {
    let leader = sqlx::query_scalar!(
        r#"SELECT instance_id = $1 AS "leader!"
             FROM eligible_bot_instances
            ORDER BY active_since, instance_id
            LIMIT 1"#,
        id
    )
    .fetch_optional(conn)
    .await?;
    Ok(leader.unwrap_or(false))
}

pub(crate) async fn heartbeat(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    media: bool,
    confirmed: &[i64],
) -> DbResult<Vec<i64>> {
    let _guard = runtime.publication.lock().await;
    let id = &runtime.config().instance_id;
    // Eligibility, lease renewal and election must all succeed before making
    // this heartbeat visible to another bot or to web routing.
    let mut tx = pool.begin().await?;
    let first_pod_check = runtime.config().pod_name.is_some()
        && !runtime.is_draining()
        && !runtime.admission().activated;
    if first_pod_check {
        lock_for_transaction(&mut tx, BotLock::ColdStart).await?;
    }
    let incumbent = first_pod_check
        && sqlx::query_scalar!(
            r#"SELECT EXISTS (
                 SELECT FROM eligible_bot_instances WHERE instance_id <> $1
               ) AS "exists!""#,
            id
        )
        .fetch_one(&mut *tx)
        .await?;
    let (epoch, eligible) = {
        let mut a = runtime.admission();
        let ready =
            !runtime.is_draining() && a.check(tokio::time::Instant::now(), incumbent, media);
        (a.epoch, ready)
    };
    publish(&mut tx, runtime, eligible).await?;
    let state = if runtime.is_draining() {
        "draining"
    } else {
        "active"
    };
    let rows = sqlx::query_scalar!(
        "UPDATE voice_session_leases
            SET heartbeat_at = now(), state = $2
          WHERE owner_instance_id = $1
            AND guild_id = ANY($3)
            AND heartbeat_at > now() - interval '120 seconds'
         RETURNING guild_id",
        id,
        state,
        confirmed
    )
    .fetch_all(&mut *tx)
    .await?;
    let primary = eligible && leader(&mut tx, id).await?;
    if eligible && runtime.admission().epoch != epoch {
        publish(&mut tx, runtime, false).await?;
    }
    tx.commit().await?;
    let changed = runtime.admission().committed(epoch, eligible, primary);
    if eligible && !runtime.admits_work() {
        publish(&mut *pool.acquire().await?, runtime, false).await?;
    } else if changed {
        runtime.reconcile.notify_one();
        if primary {
            runtime.refresh_shared.notify_one();
        }
    }
    Ok(rows)
}

pub(crate) async fn claim_interaction(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild: Option<GuildId>,
    interaction: i64,
) -> DbResult<bool> {
    // Ownership and the unique insert share one snapshot. No handler may
    // acknowledge or perform an external side effect until this commits.
    // The guild's lease owner may claim only while its own lease is fresh;
    // anything without a live owner goes to any instance admitting work.
    let result = sqlx::query!(
        "INSERT INTO discord_interaction_claims (interaction_id)
         SELECT $1::bigint
          WHERE COALESCE(
                (SELECT owner_instance_id = $2 AND $5::boolean
                   FROM live_voice_owners
                  WHERE guild_id = $3),
                $4::boolean AND EXISTS (
                    SELECT FROM eligible_bot_instances WHERE instance_id = $2))
         ON CONFLICT DO NOTHING",
        interaction,
        runtime.config().instance_id,
        guild.map(|g| g.to_i64()),
        runtime.admits_work(),
        guild.is_some_and(|g| runtime.lease_fresh(g))
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub(crate) async fn prune_interactions(pool: &Pool<Postgres>) -> DbResult<u64> {
    let result = sqlx::query!(
        "DELETE FROM discord_interaction_claims
          WHERE interaction_id IN (
                SELECT interaction_id
                  FROM discord_interaction_claims
                 WHERE claimed_at < now() - interval '1 day'
                 ORDER BY claimed_at
                 LIMIT 1000)"
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn claim_voice_session(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> DbResult<VoiceLeaseClaim> {
    if !runtime.admits_work() {
        return Ok(VoiceLeaseClaim::Closed);
    }
    let mut tx = pool.begin().await?;
    let started = tokio::time::Instant::now();
    if !runtime.admits_work() {
        return Ok(VoiceLeaseClaim::Closed);
    }
    // Take the lease when it is ours already, when its heartbeat is stale, or
    // when its owner stopped or stopped heartbeating.
    let result = sqlx::query!(
        "INSERT INTO voice_session_leases (
            guild_id, channel_id, owner_instance_id, state, heartbeat_at, started_at)
         SELECT $1::bigint, $2::bigint, $3::text, 'active', now(), now()
          WHERE EXISTS (SELECT FROM eligible_bot_instances WHERE instance_id = $3)
         ON CONFLICT (guild_id) DO UPDATE SET
            channel_id = EXCLUDED.channel_id,
            owner_instance_id = EXCLUDED.owner_instance_id,
            state = 'active',
            heartbeat_at = now(),
            started_at = now()
          WHERE voice_session_leases.owner_instance_id = EXCLUDED.owner_instance_id
             OR voice_session_leases.heartbeat_at <= now() - interval '120 seconds'
             OR NOT EXISTS (
                SELECT FROM bot_instances b
                 WHERE b.instance_id = voice_session_leases.owner_instance_id
                   AND b.heartbeat_at > now() - interval '120 seconds'
                   AND b.state <> 'stopped')",
        guild_id.to_i64(),
        channel_id.to_i64(),
        runtime.config().instance_id
    )
    .execute(&mut *tx)
    .await?;
    if !runtime.admits_work() {
        return Ok(VoiceLeaseClaim::Closed);
    }
    tx.commit().await?;
    if result.rows_affected() > 0 {
        runtime.leases.insert(guild_id, started);
        return Ok(VoiceLeaseClaim::Claimed);
    }

    Ok(VoiceLeaseClaim::OwnedByOther(
        active_lease_owner(pool, guild_id)
            .await?
            .unwrap_or_else(|| "unknown".to_string()),
    ))
}

pub async fn release_voice_session(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild_id: GuildId,
) -> DbResult<u64> {
    let result = sqlx::query!(
        "DELETE FROM voice_session_leases
          WHERE guild_id = $1 AND owner_instance_id = $2",
        guild_id.to_i64(),
        runtime.config().instance_id
    )
    .execute(pool)
    .await?;

    runtime.leases.remove(&guild_id);
    Ok(result.rows_affected())
}

pub async fn update_voice_session_channel(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> DbResult<u64> {
    let result = sqlx::query!(
        "UPDATE voice_session_leases
            SET channel_id = $3, updated_at = now()
          WHERE guild_id = $1 AND owner_instance_id = $2",
        guild_id.to_i64(),
        runtime.config().instance_id,
        channel_id.to_i64()
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub async fn active_lease_owner(
    pool: &Pool<Postgres>,
    guild_id: GuildId,
) -> DbResult<Option<String>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT owner_instance_id AS "owner_instance_id!"
             FROM live_voice_owners
            WHERE guild_id = $1"#,
        guild_id.to_i64()
    )
    .fetch_optional(pool)
    .await?)
}

/// Stops the earlier processes of this bot's own pod, which crashed without
/// doing it themselves, and returns how many there were. Kubernetes starts a
/// container again only once the last one has exited, so they are certainly
/// gone: their calls need not wait two minutes for the leases to expire. The
/// bots of other pods may be alive and are left alone.
pub async fn stop_crashed_predecessors(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
) -> DbResult<usize> {
    let Some(pod_name) = &runtime.config().pod_name else {
        return Ok(0);
    };
    let crashed = sqlx::query_scalar!(
        "SELECT instance_id FROM bot_instances
          WHERE pod_name = $1 AND instance_id <> $2 AND state <> 'stopped'",
        pod_name,
        runtime.config().instance_id
    )
    .fetch_all(pool)
    .await?;
    for instance_id in &crashed {
        mark_instance_stopped(pool, instance_id).await?;
    }
    Ok(crashed.len())
}

pub async fn mark_instance_stopped(
    pool: &Pool<Postgres>,
    instance_id: &str,
) -> DbResult<StoppedInstanceCleanup> {
    let leases_deleted = sqlx::query!(
        "DELETE FROM voice_session_leases
          WHERE owner_instance_id = $1",
        instance_id
    )
    .execute(pool)
    .await?
    .rows_affected();
    sqlx::query!(
        "DELETE FROM recorder_heartbeats WHERE owner_instance_id = $1",
        instance_id
    )
    .execute(pool)
    .await?;

    // Close every recording this instance still owns. A stopped instance
    // never measured an end, so `COALESCE(end_ts, start_ts)` used to record a
    // zero-length recording; the source file's last write time is the closest
    // honest estimate of when audio stopped.
    let recordings_root = DataRoots::from_env().recordings_str();
    let open_recordings = sqlx::query!(
        "SELECT id, guild_id, channel_id, year, month, file_name, start_ts
           FROM audio_files
          WHERE recording_owner_instance_id = $1
            AND end_ts IS NULL",
        instance_id
    )
    .fetch_all(pool)
    .await?;
    let mut recordings_closed = 0;
    for recording in open_recordings {
        let key = RecordingKey::new(
            recording.guild_id,
            recording.channel_id,
            recording.year,
            recording.month as u32,
            recording.file_name.clone(),
        );
        let end_ts = recording_end_ts(
            recording.start_ts,
            file_modified_ms(&key.recording_path(&recordings_root)),
        );
        recordings_closed += sqlx::query!(
            "UPDATE audio_files
                SET end_ts = $2,
                    reaped = TRUE,
                    finalize_reason_id = COALESCE(finalize_reason_id, 3)
              WHERE id = $1
                AND end_ts IS NULL
                AND recording_owner_instance_id = $3",
            recording.id,
            end_ts,
            instance_id
        )
        .execute(pool)
        .await?
        .rows_affected();
    }

    sqlx::query!(
        "UPDATE recording_sessions rs
            SET state = 'finalized',
                ended_at = COALESCE(
                    (
                        SELECT to_timestamp(COALESCE(MAX(af.end_ts), MAX(af.start_ts))::double precision / 1000.0)
                          FROM audio_files af
                         WHERE af.recording_session_id = rs.id
                    ),
                    rs.started_at
                ),
                owner_instance_id = NULL,
                end_reason = COALESCE(end_reason, 'instance_stopped'),
                updated_at = now()
          WHERE rs.owner_instance_id = $1 AND rs.state = 'active'",
        instance_id
    )
    .execute(pool)
    .await?;

    sqlx::query!(
        "UPDATE recording_sessions
            SET owner_instance_id = NULL, updated_at = now()
          WHERE owner_instance_id = $1 AND state = 'pending'",
        instance_id
    )
    .execute(pool)
    .await?;

    // Guilds no replacement claimed: their projections become unknown
    // rather than frozen.
    crate::database::projections::release_all(pool, instance_id).await?;

    let instances_updated = sqlx::query!(
        "UPDATE bot_instances
            SET state = 'stopped', accepting_work=NULL, activated_at=NULL, heartbeat_at = now()
          WHERE instance_id = $1",
        instance_id
    )
    .execute(pool)
    .await?
    .rows_affected();

    Ok(StoppedInstanceCleanup {
        leases_deleted,
        recordings_closed,
        instances_updated,
    })
}

#[cfg(test)]
mod tests {
    use super::{file_modified_ms, recording_end_ts};

    #[test]
    fn stopped_recordings_use_the_file_mtime_over_the_start() {
        // The file outlived the start: its last write is the better end.
        assert_eq!(recording_end_ts(Some(1_000), Some(9_000)), Some(9_000));
        // A clock skew that puts the mtime before the start must not produce a
        // negative duration.
        assert_eq!(recording_end_ts(Some(9_000), Some(1_000)), Some(9_000));
    }

    #[test]
    fn missing_files_keep_the_start_as_the_documented_sentinel() {
        assert_eq!(recording_end_ts(Some(1_000), None), Some(1_000));
        assert_eq!(recording_end_ts(None, Some(9_000)), None);
        assert_eq!(recording_end_ts(None, None), None);
    }

    #[test]
    fn file_modified_ms_reads_real_files_only() {
        let dir =
            std::env::temp_dir().join(format!("sakiot-runtime-test-{}", std::process::id() as u64));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("recording.ogg");
        std::fs::write(&path, b"audio").unwrap();
        assert!(file_modified_ms(&path).is_some());
        assert!(file_modified_ms(&dir.join("missing.ogg")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
