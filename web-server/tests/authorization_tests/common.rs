use jsonwebtoken::{DecodingKey, EncodingKey};
use sakiot_permissions::Capabilities;
use sqlx::PgPool;
use web_server::auth::cookies::ACCESS_TOKEN_COOKIE;
use web_server::auth::{Access, AccessKeys, AuthKind, Token};
use web_server::permissions::{GuildAccess, Viewer};

use crate::support;

pub(crate) const USER_ID: i64 = 10;
pub(crate) const OTHER_USER_ID: i64 = 20;
pub(crate) const ALLOWED_GUILD_ID: i64 = 1;
pub(crate) const FORBIDDEN_GUILD_ID: i64 = 2;
pub(crate) const ALLOWED_CHANNEL_ID: i64 = 100;
pub(crate) const FORBIDDEN_CHANNEL_ID: i64 = 200;
pub(crate) const CONNECT_PERMISSION: i64 = 1 << 20;
pub(crate) const VIEW_CHANNEL_PERMISSION: i64 = 1 << 10;
pub(crate) const BASE_VOICE_PERMISSIONS: i64 = CONNECT_PERMISSION | VIEW_CHANNEL_PERMISSION;
pub(crate) const CSRF: &str = "csrf-test-token";

/// The channels the viewer can listen in.
pub(crate) async fn listening_channels(
    pool: &PgPool,
    guild_id: i64,
    viewer: Viewer,
) -> Result<std::collections::HashSet<i64>, web_server::errors::AppError> {
    GuildAccess::load(pool, guild_id, viewer, None)
        .await?
        .channels(Capabilities::LISTEN_OTHERS)
}

pub(crate) async fn access(
    pool: &PgPool,
    guild_id: i64,
    viewer: Viewer,
) -> Result<sakiot_permissions::Access, web_server::errors::AppError> {
    Ok(GuildAccess::load(pool, guild_id, viewer, None)
        .await?
        .access()?
        .clone())
}

pub(crate) fn access_cookie_value() -> Result<String, Box<dyn std::error::Error>> {
    access_cookie_for(USER_ID)
}

pub(crate) fn dev_access_cookie_for(user_id: i64) -> Result<String, Box<dyn std::error::Error>> {
    let token = Token::<Access>::encode(
        user_id,
        AuthKind::Dev,
        "test-session".into(),
        CSRF.to_string(),
        &EncodingKey::from_secret(b"test_secret"),
    )?;
    Ok(format!("{ACCESS_TOKEN_COOKIE}={token}"))
}

pub(crate) fn access_cookie_for(user_id: i64) -> Result<String, Box<dyn std::error::Error>> {
    let token = Token::<Access>::encode(
        user_id,
        AuthKind::Discord,
        "test-session".into(),
        CSRF.to_string(),
        &EncodingKey::from_secret(b"test_secret"),
    )?;
    Ok(format!("{ACCESS_TOKEN_COOKIE}={token}"))
}

/// The entry for `session_id` in the recording tree `tree`, if listed.
pub(crate) fn tree_entry(tree: &serde_json::Value, session_id: i64) -> Option<serde_json::Value> {
    let session_id = session_id.to_string();
    tree.as_array()?
        .iter()
        .flat_map(|channel| channel["dirs"].as_array().into_iter().flatten())
        .flat_map(|dir| dir["months"].as_object().into_iter().flatten())
        .flat_map(|(_, files)| files.as_array().into_iter().flatten())
        .find(|file| file["recording_session_id"] == session_id.as_str())
        .cloned()
}

pub(crate) fn access_keys() -> AccessKeys {
    AccessKeys {
        access_encode: EncodingKey::from_secret(b"test_secret"),
        refresh_encode: EncodingKey::from_secret(b"test_secret"),
        access_decode: DecodingKey::from_secret(b"test_secret"),
        refresh_decode: DecodingKey::from_secret(b"test_secret"),
    }
}

pub(crate) async fn seed_authorization_data(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query!("INSERT INTO channel_type (id, type) VALUES (2, 'voice')")
        .execute(pool)
        .await?;
    sqlx::query!(
        "INSERT INTO guilds (id, owner_id) VALUES ($1, $2), ($3, $2)",
        ALLOWED_GUILD_ID,
        OTHER_USER_ID,
        FORBIDDEN_GUILD_ID,
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "INSERT INTO roles (guild_id, role_id, permission, name)
         VALUES ($1, $1, $3, '@everyone'), ($2, $2, $3, '@everyone')",
        ALLOWED_GUILD_ID,
        FORBIDDEN_GUILD_ID,
        BASE_VOICE_PERMISSIONS,
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'allowed'), ($3, $4, 2, 'forbidden')",
        ALLOWED_CHANNEL_ID,
        ALLOWED_GUILD_ID,
        FORBIDDEN_CHANNEL_ID,
        FORBIDDEN_GUILD_ID,
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "INSERT INTO user_guilds (id, user_id, name, icon, owner, permissions, features)
         VALUES ($1, $2, 'allowed guild', NULL, false, 0, ARRAY[]::text[])",
        ALLOWED_GUILD_ID,
        USER_ID,
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "WITH session AS (
            INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state, started_at)
            VALUES ($1, $3, $2, $2, 'active', to_timestamp(1))
            RETURNING id
         )
         INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, recording_session_id,
             segment_index)
         SELECT 'forbidden-rec', $1, $2, $3, 2026, 5, id, 0 FROM session",
        FORBIDDEN_GUILD_ID,
        FORBIDDEN_CHANNEL_ID,
        OTHER_USER_ID,
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id, saved_file_name,
             start_time)
         VALUES
            ('forbidden-clip', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint], $3,
             '2026/05/forbidden.ogg', 0),
            ('own-clip', $4, $5, ARRAY[$5::bigint], ARRAY[$3::bigint], $6, '2026/05/own.ogg', 0)",
        FORBIDDEN_GUILD_ID,
        FORBIDDEN_CHANNEL_ID,
        OTHER_USER_ID,
        ALLOWED_GUILD_ID,
        ALLOWED_CHANNEL_ID,
        USER_ID,
    )
    .execute(pool)
    .await?;
    sqlx::query!(
        "INSERT INTO stamps (guild_id, channel_id, target_user_id, stamper_user_id, stamp_ts)
         VALUES ($1, $2, $3, $3, 1000)",
        FORBIDDEN_GUILD_ID,
        FORBIDDEN_CHANNEL_ID,
        OTHER_USER_ID,
    )
    .execute(pool)
    .await?;
    support::complete_rosters_from_user_guilds(pool).await?;
    Ok(())
}
