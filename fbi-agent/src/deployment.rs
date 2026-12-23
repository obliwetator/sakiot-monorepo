use serenity::model::id::{ChannelId, GuildId};
use sqlx::{Pool, Postgres};

use tracing::debug;

use crate::database::{self, DbResult};
use crate::runtime::RuntimeState;

pub use database::runtime::VoiceLeaseClaim;

pub async fn upsert_instance(pool: &Pool<Postgres>, runtime: &RuntimeState) -> DbResult<()> {
    database::runtime::upsert_instance(pool, runtime).await
}

// Admin transitions must publish immediately without renewing unconfirmed leases.
pub async fn heartbeat_instance_and_leases(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
) -> DbResult<()> {
    upsert_instance(pool, runtime).await?;
    runtime.check_now.notify_one();
    Ok(())
}

pub async fn claim_voice_session(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> DbResult<VoiceLeaseClaim> {
    database::runtime::claim_voice_session(pool, runtime, guild_id, channel_id).await
}

pub async fn release_voice_session(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild_id: GuildId,
) -> DbResult<()> {
    let rows = database::runtime::release_voice_session(pool, runtime, guild_id).await?;
    debug!(guild_id = guild_id.get(), rows, "voice lease released");
    Ok(())
}

pub async fn update_voice_session_channel(
    pool: &Pool<Postgres>,
    runtime: &RuntimeState,
    guild_id: GuildId,
    channel_id: ChannelId,
) -> DbResult<()> {
    let rows = database::runtime::update_voice_session_channel(pool, runtime, guild_id, channel_id)
        .await?;
    if rows == 1 {
        Ok(())
    } else {
        Err(crate::database::DbError::UnexpectedRows {
            operation: "update voice lease channel",
            expected: 1,
            actual: rows,
        })
    }
}

pub async fn active_lease_owner(
    pool: &Pool<Postgres>,
    guild_id: GuildId,
) -> DbResult<Option<String>> {
    database::runtime::active_lease_owner(pool, guild_id).await
}

pub async fn mark_instance_stopped(pool: &Pool<Postgres>, runtime: &RuntimeState) -> DbResult<()> {
    let cleanup =
        database::runtime::mark_instance_stopped(pool, &runtime.config().instance_id).await?;
    debug!(
        leases_deleted = cleanup.leases_deleted,
        recordings_closed = cleanup.recordings_closed,
        instances_updated = cleanup.instances_updated,
        "instance stopped cleanup complete"
    );
    Ok(())
}
