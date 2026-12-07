use actix_web::{
    HttpMessage, HttpRequest, HttpResponse, delete, get,
    http::header::{ContentDisposition, DispositionType},
    post, put, route, web,
};

use sakiot_permissions::Capabilities;
use serde::{Deserialize, Serialize};

use sqlx::{Pool, Postgres};
use tracing::{error, info, warn};

use crate::permissions::{AsRoleQuery, GuildAccess, require_capability};
use crate::proto::jammer::JamData;
use crate::proto::jammer::jam_response::JamResponseEnum;
use crate::recording_deletion::ErasureSummary;
use crate::{
    auth::{Access, Token},
    errors::AppError,
    fbi_agent_registry::AgentGrpcRegistry,
    grpc_client,
    media_archive::{MediaArchive, RemoteDisposition},
};

pub(crate) fn normalized_clip_name(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= 255).then_some(name)
}

/// Register clip CRUD and voice-playback routes.
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(delete)
        .service(get_clips)
        .service(rename_clip)
        .service(get_clip)
        .service(play_clip);
}

#[derive(Serialize, Debug, utoipa::ToSchema)]
pub struct ClipInfo {
    clip_id: String,
    #[serde(with = "crate::snowflake_serde::SnowflakeAsStr")]
    #[schema(value_type = String, example = "146638124288704513")]
    user_id: i64,
    name: Option<String>,
    original_file_name: Option<String>,
    saved_file_name: Option<String>,
    length: Option<f32>,
    size: Option<i64>,
    #[serde(with = "crate::snowflake_serde::SnowflakeAsStr")]
    #[schema(value_type = String, example = "146638124288704513")]
    guild_id: i64,
    #[serde(with = "crate::snowflake_serde::SnowflakeAsStr")]
    #[schema(value_type = String, example = "146638124288704513")]
    channel_id: i64,
    start_time: f32,
    recording_session_id: Option<String>,
    silence_free: bool,
    /// Serialized clip editor edit for composed clips; re-importable into the
    /// editor. Null for clips cut from a single recording.
    composition: Option<serde_json::Value>,
    /// Whose voices it holds; empty when not known. Each of them may erase
    /// it.
    speaker_ids: Vec<String>,
    /// Only on the viewer's own erasure of the clip, which nobody else sees
    /// it during.
    #[serde(skip_serializing_if = "Option::is_none")]
    erasure: Option<ErasureSummary>,
}

#[utoipa::path(
    get,
    path = "/api/audio/clips/{guild_id}/{clip_id}",
    tag = "clips",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("clip_id" = String, Path, description = "Clip id"),
    ),
    responses(
        (status = 200, description = "Clip audio", content_type = "audio/ogg"),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 404, description = "Clip not found", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[route("/audio/clips/{guild_id}/{clip_id}", method = "GET", method = "HEAD")]
pub async fn get_clip(
    req: HttpRequest,
    pool: web::Data<Pool<Postgres>>,
    path: web::Path<(i64, String)>,
    token: Option<web::ReqData<Token<Access>>>,
    media: web::Data<MediaArchive>,
) -> Result<HttpResponse, AppError> {
    use actix_files::NamedFile;

    let (guild_id, clip_id) = path.into_inner();
    let token = token.ok_or(AppError::Unauthorized)?;

    let row = sqlx::query!(
        "SELECT saved_file_name, channel_ids, speaker_ids
           FROM clips
          WHERE guild_id = $1 AND clip_id = $2
            AND (deleted_at IS NULL
                 -- The speaker's own while they can still undo its erasure.
                 OR EXISTS (SELECT 1 FROM recording_erasures e
                             WHERE e.clip_id = clips.clip_id AND e.state = 'grace'
                               AND e.speaker_id = $3))",
        guild_id,
        clip_id,
        token.user_id
    )
    .fetch_optional(pool.get_ref())
    .await?
    .ok_or(AppError::ClipNotFound)?;
    require_clip(
        &GuildAccess::load(pool.get_ref(), guild_id, token.viewer(), None).await?,
        &row.speaker_ids,
        &row.channel_ids,
    )?;

    let saved_file_name = row.saved_file_name.ok_or(AppError::ClipNotFound)?;
    let full_path = crate::media_archive::clip_local_path(&saved_file_name)?;

    let file = match NamedFile::open(&full_path) {
        Ok(file) => file,
        Err(_) => {
            return media
                .serve_clip(&req, pool.get_ref(), &clip_id, RemoteDisposition::Inline)
                .await;
        }
    };

    let mut res = file
        .use_last_modified(true)
        .set_content_disposition(ContentDisposition {
            disposition: DispositionType::Inline,
            parameters: vec![],
        })
        .into_response(&req);
    res.headers_mut().insert(
        actix_web::http::header::CONTENT_TYPE,
        actix_web::http::header::HeaderValue::from_static("audio/ogg"),
    );
    Ok(res)
}

#[utoipa::path(
    get,
    path = "/api/audio/clips/{guild_id}",
    tag = "clips",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("as_role" = i64, Query, description = "Impersonate a guild role (managers only)"),
    ),
    responses(
        (status = 200, description = "Guild clips", body = [ClipInfo]),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing guild or channel permission", body = crate::errors::ApiError),
        (status = 404, description = "Role does not exist in this guild", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[get("/audio/clips/{guild_id}")]
pub async fn get_clips(
    query: web::Query<AsRoleQuery>,
    pool: web::Data<Pool<Postgres>>,
    path: web::Path<i64>,
    token: Option<web::ReqData<Token<Access>>>,
) -> Result<HttpResponse, AppError> {
    let guild_id = path.into_inner();
    let token = token.ok_or(AppError::Unauthorized)?;
    let listing = GuildAccess::load(pool.get_ref(), guild_id, token.viewer(), query.as_role)
        .await?
        .listing()?;
    let permitted: Vec<i64> = listing.channels.into_iter().collect();

    let rows = sqlx::query!(
        r#"
        SELECT c.clip_id,
        c.user_id,
        c.name,
        c.original_file_name,
        c.saved_file_name,
        c.length,
        c.size,
        c.guild_id,
        c.channel_id,
        c.start_time,
        -- Clips outlive retention: a removed recording cannot be opened.
        CASE WHEN rs.deletion_requested_at IS NULL THEN c.recording_session_id END
            AS recording_session_id,
        c.silence_free,
        c.composition,
        c.speaker_ids,
        e.id AS "erasure_id?",
        e.state AS "erasure_state?",
        (EXTRACT(EPOCH FROM e.purge_at) * 1000)::bigint AS "purge_at_ms?"
        FROM clips c
        LEFT JOIN recording_sessions rs ON rs.id = c.recording_session_id
        -- The viewer's own erasure: they alone still see the clip.
        LEFT JOIN recording_erasures e
          ON e.clip_id = c.clip_id AND e.state <> 'cancelled' AND e.speaker_id = $3
        WHERE c.guild_id = $1
          AND (c.deleted_at IS NULL OR e.id IS NOT NULL)
          -- A clip of only the viewer's own voice is theirs; anyone else's
          -- takes every channel its audio came from, and none of its other
          -- speakers keeping their recordings private.
          AND ((cardinality(c.speaker_ids) > 0 AND c.speaker_ids <@ ARRAY[$3::bigint])
               OR (cardinality(c.channel_ids) > 0 AND c.channel_ids <@ $2
                   AND NOT c.speaker_ids && $4))
        -- Heap order is not stable across imports or VACUUM FULL, so the list
        -- must be ordered explicitly. Sort the way the names read rather than
        -- the way the bytes compare, because this database collates
        -- case-sensitively; clip_id keeps equal names deterministic.
        ORDER BY lower(c.name) NULLS LAST, c.name, c.clip_id
        "#,
        guild_id,
        &permitted,
        listing.own,
        &listing.private,
    )
    .fetch_all(pool.get_ref())
    .await?;
    let result = rows
        .into_iter()
        .map(|row| {
            Ok(ClipInfo {
                clip_id: row.clip_id,
                user_id: row.user_id.unwrap_or_default(),
                name: row.name,
                original_file_name: row.original_file_name,
                saved_file_name: row.saved_file_name,
                length: row.length,
                size: row.size,
                guild_id: row.guild_id.unwrap_or_default(),
                channel_id: row.channel_id.unwrap_or_default(),
                start_time: row.start_time,
                recording_session_id: row
                    .recording_session_id
                    .map(|session_id| session_id.to_string()),
                silence_free: row.silence_free,
                composition: row.composition,
                speaker_ids: row.speaker_ids.iter().map(i64::to_string).collect(),
                erasure: ErasureSummary::from_columns(
                    row.erasure_id,
                    row.erasure_state,
                    row.purge_at_ms,
                ),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(HttpResponse::Ok().json(result))
}
#[derive(Serialize, utoipa::ToSchema)]
pub struct PlayClipResponse {
    /// `queued`: the clip is in the bot's voice queue for the guild.
    pub status: &'static str,
}

#[utoipa::path(
    post,
    path = "/api/audio/clips/{guild_id}/{clip_id}/play",
    tag = "clips",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("clip_id" = String, Path, description = "Clip id"),
    ),
    responses(
        (status = 200, description = "The clip was queued in the bot's voice channel", body = PlayClipResponse),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing access to the clip's source, or `jam` in the bot's voice channel", body = crate::errors::ApiError),
        (status = 404, description = "Clip not found", body = crate::errors::ApiError),
        (status = 409, description = "The bot is not in a voice channel in this guild", body = crate::errors::ApiError),
        (status = 429, description = "The caller played a clip too recently; `retry_after_seconds` says when to retry", body = crate::errors::ApiError),
        (status = 502, description = "The bot could not play the clip", body = crate::errors::ApiError),
        (status = 503, description = "The bot could not be reached", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[post("/audio/clips/{guild_id}/{clip_id}/play")]
pub async fn play_clip(
    path: web::Path<(i64, String)>,
    token: Option<web::ReqData<Token<Access>>>,
    registry: web::Data<AgentGrpcRegistry>,
    pool: web::Data<Pool<Postgres>>,
) -> Result<HttpResponse, AppError> {
    let (guild_id, clip_id) = path.into_inner();
    let token = token.ok_or(AppError::Unauthorized)?;
    let viewer = token.viewer();
    let user_id = viewer.user_id;
    let clip = sqlx::query!(
        "SELECT channel_ids, speaker_ids
           FROM clips
          WHERE guild_id = $1 AND clip_id = $2 AND deleted_at IS NULL",
        guild_id,
        clip_id
    )
    .fetch_optional(pool.get_ref())
    .await?
    .ok_or(AppError::ClipNotFound)?;
    require_clip(
        &GuildAccess::load(pool.get_ref(), guild_id, viewer, None).await?,
        &clip.speaker_ids,
        &clip.channel_ids,
    )?;

    let request = grpc_client::jam_request(
        JamData {
            clip_name: clip_id.clone(),
            guild_id,
            user_id,
        },
        registry.secret(),
    )
    .map_err(|e| {
        error!("FBI_AGENT_REGISTRY_SECRET cannot be sent as gRPC metadata: {e}");
        AppError::InternalError
    })?;

    // Route to the instance that owns this guild's voice connection, which during a
    // blue/green drain is the old instance rather than the active one.
    let target_address =
        crate::fbi_agent_registry::agent_address_for_guild(pool.get_ref(), &registry, guild_id)
            .await;
    let active_address = registry.active_address();

    let connected = match grpc_client::connect_jammer(target_address.clone()).await {
        Ok(connected) => connected,
        // An instance killed outright leaves its lease behind for up to the 120s
        // staleness window, so retry the active one. Safe only here: nothing has been
        // dispatched yet, so there is no risk of playing the clip twice.
        Err(e) if target_address != active_address => {
            grpc_client::record_failure("jammer_connect");
            warn!(
                grpc_address = %target_address,
                "Voice lease owner is unreachable; retrying the active agent: {}",
                e,
            );
            grpc_client::connect_jammer(active_address.clone())
                .await
                .map_err(|e| {
                    grpc_client::record_failure("jammer_connect");
                    error!(
                        grpc_address = %active_address,
                        "Failed to connect to Jammer gRPC service: {}",
                        e,
                    );
                    AppError::BotUnavailable(e.to_string())
                })?
        }
        Err(e) => {
            grpc_client::record_failure("jammer_connect");
            error!(
                grpc_address = %target_address,
                "Failed to connect to Jammer gRPC service: {}",
                e,
            );
            return Err(AppError::BotUnavailable(e.to_string()));
        }
    };
    let (grpc_address, mut client) = connected;

    let started = std::time::Instant::now();
    let response = client.jam_it(request).await;
    grpc_client::record_jam_it(&response, started);
    let response = response
        .map_err(|e| {
            grpc_client::record_failure("jammer_jam_it");
            error!(
                grpc_address = %grpc_address,
                "Failed to jam_it via GRPC: {}",
                e,
            );
            AppError::ClipPlaybackFailed
        })?
        .into_inner();

    let outcome = response.resp();
    info!(guild_id, clip_id = %clip_id, ?outcome, "clip playback requested");
    match outcome {
        JamResponseEnum::Ok => Ok(HttpResponse::Ok().json(PlayClipResponse { status: "queued" })),
        JamResponseEnum::NotPresent => Err(AppError::BotNotInVoice),
        JamResponseEnum::Cooldown => Err(AppError::JamCooldown {
            retry_after_seconds: response.cooldown_remaining_seconds,
        }),
        JamResponseEnum::NotAllowed => Err(AppError::Refused(
            "You may not play clips in the bot's voice channel.".into(),
        )),
        JamResponseEnum::Unknown => Err(AppError::ClipPlaybackFailed),
    }
}

/// Rejects a viewer who may not hear a clip (`GuildAccess::allows_item`):
/// a clip of only their own voice is theirs; anyone else's takes
/// `LISTEN_OTHERS` in every channel its audio came from
/// (`clips.channel_ids`), not in every channel of the session it was cut
/// from, and none of its other speakers keeping their recordings private.
/// Anyone else's clip with no channels is no one's to hear.
pub(crate) fn require_clip(
    guild: &GuildAccess,
    speaker_ids: &[i64],
    channel_ids: &[i64],
) -> Result<(), AppError> {
    if guild.allows_item(speaker_ids, channel_ids.iter().copied())? {
        Ok(())
    } else if channel_ids.is_empty() {
        Err(AppError::ClipNotFound)
    } else {
        Err(AppError::Forbidden)
    }
}

/// What creating a clip answers.
#[derive(Serialize, utoipa::ToSchema)]
pub struct CreateClipResponse {
    pub status: &'static str,
    pub file: String,
    pub id: String,
    pub name: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct RenameClipBody {
    name: String,
}

#[utoipa::path(
    put,
    path = "/api/audio/clips/{guild_id}/{clip_id}",
    tag = "clips",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("clip_id" = String, Path, description = "Clip id"),
    ),
    request_body = RenameClipBody,
    responses(
        (status = 200, description = "Clip renamed"),
        (status = 400, description = "Invalid clip name", body = crate::errors::ApiError),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Not clip owner or guild manager", body = crate::errors::ApiError),
        (status = 404, description = "Clip not found", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = []), ("csrf_token" = [])),
)]
#[put("/audio/clips/{guild_id}/{clip_id}")]
pub async fn rename_clip(
    req: HttpRequest,
    pool: web::Data<Pool<Postgres>>,
    path: web::Path<(i64, String)>,
    body: web::Json<RenameClipBody>,
) -> Result<HttpResponse, AppError> {
    let (guild_id, clip_id) = path.into_inner();
    let user_id = req
        .extensions()
        .get::<Token<Access>>()
        .map(|t| t.user_id)
        .ok_or(AppError::Unauthorized)?;
    let name = normalized_clip_name(&body.name).ok_or_else(|| {
        AppError::BadRequest("Clip name must be between 1 and 255 characters".into())
    })?;

    let row = sqlx::query!(
        "SELECT user_id FROM clips WHERE guild_id = $1 AND clip_id = $2 AND deleted_at IS NULL",
        guild_id,
        clip_id
    )
    .fetch_optional(pool.get_ref())
    .await?
    .ok_or(AppError::ClipNotFound)?;
    if row.user_id != Some(user_id) {
        require_capability(&req, &pool, guild_id, Capabilities::MODERATE_CLIPS).await?;
    }

    let result = sqlx::query!(
        "UPDATE clips SET name = $3 WHERE guild_id = $1 AND clip_id = $2 AND deleted_at IS NULL",
        guild_id,
        clip_id,
        name
    )
    .execute(pool.get_ref())
    .await?;

    if result.rows_affected() != 1 {
        return Err(AppError::ClipNotFound);
    }

    info!(guild_id, clip_id, "clip renamed");
    Ok(HttpResponse::Ok().finish())
}

#[utoipa::path(
    delete,
    path = "/api/audio/clips/{guild_id}/{clip_id}",
    tag = "clips",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("clip_id" = String, Path, description = "Clip id"),
    ),
    responses(
        (status = 200, description = "Clip deleted"),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Not clip owner or guild manager", body = crate::errors::ApiError),
        (status = 404, description = "Clip not found", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = []), ("csrf_token" = [])),
)]
#[delete("/audio/clips/{guild_id}/{clip_id}")]
pub async fn delete(
    req: HttpRequest,
    pool: web::Data<Pool<Postgres>>,
    path: web::Path<(i64, String)>,
) -> Result<HttpResponse, AppError> {
    let (guild_id, clip_id) = path.into_inner();
    let user_id = req
        .extensions()
        .get::<Token<Access>>()
        .map(|t| t.user_id)
        .ok_or(AppError::Unauthorized)?;

    let row = sqlx::query!(
        "SELECT user_id FROM clips WHERE guild_id = $1 AND clip_id = $2 AND deleted_at IS NULL",
        guild_id,
        clip_id
    )
    .fetch_optional(pool.get_ref())
    .await?
    .ok_or(AppError::ClipNotFound)?;
    if row.user_id != Some(user_id) {
        require_capability(&req, &pool, guild_id, Capabilities::MODERATE_CLIPS).await?;
    }

    let result = sqlx::query!(
        r#"
        UPDATE clips
        SET deleted_at = NOW()
        WHERE guild_id = $1 AND clip_id = $2 AND deleted_at IS NULL
        "#,
        guild_id,
        clip_id
    )
    .execute(pool.get_ref())
    .await?;

    if result.rows_affected() != 1 {
        return Err(AppError::ClipNotFound);
    }

    info!("clip soft-deleted: guild={} clip={}", guild_id, clip_id);

    Ok(HttpResponse::Ok().finish())
}

#[cfg(test)]
mod tests {
    use super::normalized_clip_name;

    #[test]
    fn validates_and_trims_clip_names() {
        assert_eq!(
            normalized_clip_name("  renamed clip  "),
            Some("renamed clip")
        );
        assert_eq!(normalized_clip_name("  \n\t"), None);
    }
}
