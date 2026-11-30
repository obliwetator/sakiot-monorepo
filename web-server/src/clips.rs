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
    audio::{clips_path, recording_path, util::is_valid_file_segment},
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
        .service(play_clip)
        .service(create_clip);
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

use crate::audio::StartEnd;
use chrono::Datelike;
use std::path::Path;

#[derive(Serialize, utoipa::ToSchema)]
pub struct CreateClipResponse {
    pub status: &'static str,
    pub file: String,
    pub id: String,
    pub name: String,
}

async fn crop_ffmpeg(
    start: f32,
    end: f32,
    file_path: &str,
    target_path: &str,
) -> Result<(), AppError> {
    let duration = end - start;
    let mut command = tokio::process::Command::new("ffmpeg");
    command
        .arg("-y")
        // seek to
        .args(["-ss", &start.to_string()])
        // input
        .args(["-i", file_path])
        // length
        .args(["-t", &duration.to_string()])
        // copy the codec
        .args(["-c:a", "copy"])
        // output file
        .arg(target_path);
    if let Err(error) = crate::ffmpeg::run_ffmpeg(command).await {
        error!("FFMPEG error: {error}");
        return Err(error);
    }
    Ok(())
}

/// Inclusive clip length bounds, shared by the pre-flight range validation.
const CLIP_DURATION_SECONDS: std::ops::RangeInclusive<f32> = 1.0..=20.0;
/// Allowance for container rounding when checking a requested end against the
/// probed duration of the source recording.
const CLIP_RANGE_TOLERANCE_SECONDS: f64 = 0.05;

/// Reject ranges that can never describe a real clip: non-finite or negative
/// starts, an end at or before the start, and lengths outside 1..=20 seconds.
fn validate_clip_range(start: f32, end: f32) -> Result<(), AppError> {
    if !start.is_finite()
        || !end.is_finite()
        || start < 0.0
        || end <= start
        || !CLIP_DURATION_SECONDS.contains(&(end - start))
    {
        return Err(AppError::BadRequest(
            "Clip duration must be between 1 and 20 seconds".into(),
        ));
    }
    Ok(())
}

/// Reject a range that runs past the end of the source recording. Without this
/// ffmpeg happily writes a header-only Ogg and the clip row claims a length the
/// file does not contain.
fn validate_clip_fits_recording(end: f32, recording_duration: f64) -> Result<(), AppError> {
    if f64::from(end) > recording_duration + CLIP_RANGE_TOLERANCE_SECONDS {
        return Err(AppError::BadRequest(
            "Clip range exceeds the recording duration".into(),
        ));
    }
    Ok(())
}

/// Duration of the localized source recording, in seconds. A source we cannot
/// measure is a bad gateway, not a client error: the request itself may be fine.
async fn probe_source_duration(path: &Path) -> Result<f64, AppError> {
    let probe = crate::ffmpeg::run_ffprobe(path).await?;
    if !probe.status.success() {
        return Err(AppError::MediaInspectionFailed(
            "ffprobe could not read the recording duration".into(),
        ));
    }
    crate::ffmpeg::parse_probe_duration(&probe.stdout)
        .ok_or_else(|| AppError::MediaInspectionFailed("ffprobe returned no audio duration".into()))
}

/// Duration of a clip ffmpeg just wrote. `None` means the output carries no
/// audio (header-only container), which must not be recorded as a clip.
async fn probe_rendered_duration(path: &Path) -> Result<Option<f64>, AppError> {
    let probe = crate::ffmpeg::run_ffprobe(path).await?;
    if !probe.status.success() {
        return Ok(None);
    }
    Ok(crate::ffmpeg::parse_probe_duration(&probe.stdout))
}

async fn discard_clip_output(path: &str) {
    if let Err(error) = tokio::fs::remove_file(path).await {
        warn!("could not remove empty clip output {path}: {error}");
    }
}

/// A clip output is unusable when ffmpeg wrote no bytes at all, or wrote a
/// container that carries no readable audio duration (a header-only Ogg).
fn is_unusable_clip_output(size: u64, rendered_duration: Option<f64>) -> bool {
    size == 0 || rendered_duration.is_none()
}

#[utoipa::path(
    post,
    path = "/api/audio/clips/create/{guild_id}/{channel_id}/{year}/{month}/{file_name}",
    tag = "clips",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("channel_id" = i64, Path, description = "Discord channel id"),
        ("year" = i32, Path, description = "Recording year"),
        ("month" = i32, Path, description = "Recording month"),
        ("file_name" = String, Path, description = "Recording file stem"),
    ),
    request_body = StartEnd,
    responses(
        (status = 200, description = "Clip created", body = CreateClipResponse),
        (status = 400, description = "Invalid clip request", body = crate::errors::ApiError),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing channel permission", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = []), ("csrf_token" = [])),
)]
#[post("/audio/clips/create/{guild_id}/{channel_id}/{year}/{month}/{file_name}")]
pub async fn create_clip(
    req: HttpRequest,
    pool: web::Data<Pool<Postgres>>,
    media: web::Data<MediaArchive>,
    path: web::Path<(i64, i64, i32, i32, String)>,
    clip_duration: web::Json<StartEnd>,
) -> Result<HttpResponse, AppError> {
    let viewer = crate::permissions::request_viewer(&req)?;
    let user_id = viewer.user_id;
    let (guild_id, channel_id, year, month, file_name_from_url) = path.into_inner();
    if !is_valid_file_segment(&file_name_from_url) {
        return Err(AppError::BadRequest("Invalid file name".into()));
    }
    crate::audio::sessions::require_recording_source(
        &pool,
        guild_id,
        channel_id,
        year,
        month,
        &file_name_from_url,
        viewer,
    )
    .await?
    // Hearing your own recording is not enough to make a clip of it.
    .require_channel(channel_id, Capabilities::CREATE_CLIPS)?;
    let start = clip_duration.start.unwrap_or(0.0);
    let end = clip_duration.end.unwrap_or(0.0);
    validate_clip_range(start, end)?;
    let length = end - start;

    let src_path = {
        let dir = crate::audio::util::get_file_path_root(
            &recording_path(),
            &(
                guild_id,
                channel_id,
                year,
                month,
                file_name_from_url.clone(),
            ),
        );
        format!("{}/{}.ogg", dir, file_name_from_url)
    };
    let audio_file_id = crate::media_archive::recording_id(
        pool.get_ref(),
        guild_id,
        channel_id,
        year,
        month,
        &file_name_from_url,
    )
    .await?
    .ok_or(AppError::FileNotFound)?;
    let speaker_id = sqlx::query_scalar!(
        "SELECT user_id FROM audio_files WHERE id = $1",
        audio_file_id
    )
    .fetch_one(pool.get_ref())
    .await?;
    media
        .ensure_recording_local(
            pool.get_ref(),
            audio_file_id,
            std::path::Path::new(&src_path),
        )
        .await?;

    // The recording is local now, so its real length is authoritative: a range
    // that runs past the end would otherwise be stored as an empty clip.
    let source_duration = probe_source_duration(Path::new(&src_path)).await?;
    validate_clip_fits_recording(end, source_duration)?;

    let clip_name = if let Some(ref name) = clip_duration.name {
        name.clone()
    } else {
        file_name_from_url.clone()
    };

    let now = chrono::Utc::now();
    let c_year = now.year();
    let c_month = now.month();

    let clip_id = uuid::Uuid::new_v4().to_string();

    let target_dir = format!("{}{}/{:02}", clips_path(), c_year, c_month);
    let saved_file_name = format!("{}/{:02}/{}.ogg", c_year, c_month, clip_id);
    let full_save_path = format!("{}/{}.ogg", target_dir, clip_id);

    tokio::fs::create_dir_all(&target_dir).await?;

    crop_ffmpeg(start, end, src_path.as_str(), &full_save_path).await?;

    let size = tokio::fs::metadata(&full_save_path)
        .await
        .map_err(|error| {
            error!("clip output missing after ffmpeg: {error}");
            AppError::InternalError
        })?
        .len();
    // A zero-byte or header-only Ogg is not a clip: drop it before the INSERT
    // so the database never advertises audio that does not exist. A probe that
    // cannot run at all must not leave the orphaned output behind either.
    let rendered_duration = if size == 0 {
        None
    } else {
        match probe_rendered_duration(Path::new(&full_save_path)).await {
            Ok(duration) => duration,
            Err(error) => {
                discard_clip_output(&full_save_path).await;
                return Err(error);
            }
        }
    };
    if is_unusable_clip_output(size, rendered_duration) {
        error!("ffmpeg produced an empty clip for {file_name_from_url}");
        discard_clip_output(&full_save_path).await;
        return Err(AppError::InternalError);
    }
    let size = size as i64;

    let insert = sqlx::query!(
        "INSERT INTO clips (clip_id, length, size, channel_id, channel_ids, speaker_ids, guild_id, user_id, original_file_name, saved_file_name, name, start_time) VALUES ($1, $2, $3, $4, ARRAY[$4::bigint], ARRAY[$11::bigint], $5, $6, $7, $8, $9, $10)",
        clip_id,
        length as f32,
        size,
        channel_id,
        guild_id,
        user_id,
        file_name_from_url,
        saved_file_name,
        clip_name,
        start as f32,
        speaker_id
    )
    .execute(pool.get_ref())
    .await;
    if let Err(e) = insert {
        error!("Database error inserting clip: {:?}", e);
        discard_clip_output(&full_save_path).await;
        return Err(AppError::InternalError);
    }

    Ok(HttpResponse::Ok().json(CreateClipResponse {
        status: "success",
        file: saved_file_name,
        id: clip_id,
        name: clip_name,
    }))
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
    use super::{
        is_unusable_clip_output, normalized_clip_name, probe_rendered_duration,
        probe_source_duration, validate_clip_fits_recording, validate_clip_range,
    };
    use crate::errors::AppError;
    use crate::ffmpeg::parse_probe_duration;

    #[test]
    fn validates_and_trims_clip_names() {
        assert_eq!(
            normalized_clip_name("  renamed clip  "),
            Some("renamed clip")
        );
        assert_eq!(normalized_clip_name("  \n\t"), None);
        assert!(normalized_clip_name(&"x".repeat(255)).is_some());
        assert_eq!(normalized_clip_name(&"x".repeat(256)), None);
    }

    #[test]
    fn accepts_clip_ranges_inside_the_allowed_window() {
        assert!(validate_clip_range(0.0, 1.0).is_ok());
        assert!(validate_clip_range(12.5, 32.5).is_ok());
        assert!(validate_clip_range(0.0, 20.0).is_ok());
    }

    #[test]
    fn rejects_invalid_clip_ranges() {
        // Negative start, non-finite bounds, inverted range, and lengths
        // outside 1..=20 seconds must all be refused before any media work.
        for (start, end) in [
            (-5.0_f32, 0.0_f32),
            (0.0, 0.0),
            (2.0, 1.0),
            (0.0, 0.5),
            (0.0, 20.5),
            (f32::NAN, 5.0),
            (0.0, f32::NAN),
            (f32::NEG_INFINITY, 5.0),
            (0.0, f32::INFINITY),
        ] {
            let error = validate_clip_range(start, end)
                .expect_err(&format!("range {start}..{end} must be rejected"));
            assert!(
                matches!(error, AppError::BadRequest(_)),
                "range {start}..{end} must be a 400"
            );
        }
    }

    #[test]
    fn rejects_ranges_that_run_past_the_recording() {
        assert!(validate_clip_fits_recording(10.0, 10.0).is_ok());
        // Container rounding is tolerated up to the documented slack.
        assert!(validate_clip_fits_recording(10.04, 10.0).is_ok());
        assert!(validate_clip_fits_recording(10.06, 10.0).is_err());
        assert!(validate_clip_fits_recording(99.0, 10.0).is_err());
    }

    #[test]
    fn parses_only_usable_ffprobe_durations() {
        assert_eq!(parse_probe_duration(b"2.006500\n"), Some(2.006500));
        assert_eq!(parse_probe_duration(b"  12  "), Some(12.0));
        for unusable in [&b""[..], b"N/A", b"0", b"-1", b"nan", b"inf", b"garbage"] {
            assert_eq!(
                parse_probe_duration(unusable),
                None,
                "{:?} must not be a duration",
                String::from_utf8_lossy(unusable)
            );
        }
    }

    #[test]
    fn rejects_empty_clip_outputs_before_inserting() {
        // Zero bytes, or a container with no readable audio, must never become
        // a clip row; a real rendered duration is the only acceptable output.
        assert!(is_unusable_clip_output(0, None));
        assert!(is_unusable_clip_output(0, Some(2.0)));
        assert!(is_unusable_clip_output(18_229, None));
        assert!(!is_unusable_clip_output(18_229, Some(2.0065)));
    }

    /// Whether a media tool is installed. CI has no FFmpeg, so tests that
    /// need one skip rather than fail (same convention as the mix fixtures).
    async fn media_tool_available(tool: &str) -> bool {
        tokio::process::Command::new(tool)
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }

    #[tokio::test]
    async fn probes_real_audio_and_reports_unreadable_sources() {
        if !media_tool_available("ffmpeg").await || !media_tool_available("ffprobe").await {
            return;
        }
        let dir = tempfile::tempdir().expect("temp dir");
        let ogg = dir.path().join("tone.ogg");
        let generated = std::process::Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
            .args(["-c:a", "libopus"])
            .arg(&ogg)
            .status()
            .expect("ffmpeg must be installed to exercise clip probing");
        assert!(generated.success(), "ffmpeg failed to generate the fixture");

        let duration = probe_source_duration(&ogg)
            .await
            .expect("a generated Ogg has a duration");
        assert!(
            (duration - 2.0).abs() < 0.1,
            "unexpected duration {duration}"
        );
        assert!(probe_rendered_duration(&ogg).await.unwrap().is_some());

        // A file ffprobe cannot decode is a bad gateway for the source probe,
        // and "no audio" (never a server error) for a rendered clip.
        let junk = dir.path().join("junk.ogg");
        std::fs::write(&junk, b"not an ogg stream").expect("write junk");
        assert!(matches!(
            probe_source_duration(&junk).await,
            Err(AppError::MediaInspectionFailed(_))
        ));
        assert_eq!(probe_rendered_duration(&junk).await.unwrap(), None);
    }
}
