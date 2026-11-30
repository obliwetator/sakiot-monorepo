//! Live HLS for a recording the bot is still writing.
//!
//! Every response is built on request from the recording's Ogg/Opus file by
//! `sakiot-hls`: the playlist from an index of the file's pages, `init.mp4`
//! from its `OpusHead`, and each 2 s segment by copying its Opus packets into
//! fMP4. Nothing is decoded, and nothing is written to disk. [`LiveIndexes`]
//! keeps the index of each recording being listened to and brings it up to
//! date on every request, so the first playlist already covers the whole
//! recording.
//!
//! The same functions serve both route families: these, addressed by guild,
//! channel, month and stem, and the session ones in `sessions/manifest.rs`,
//! addressed by session and fragment.

use std::fs::File;
use std::path::Path;

use actix_web::middleware::Compress;
use actix_web::{HttpResponse, get, http::header, web};
use sakiot_hls::{MediaName, OggIndex, SegmentError, playlist};
use sakiot_paths::RecordingKey;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Postgres};
use tracing::error;

use crate::auth::{Access, Token};
use crate::errors::AppError;

use super::util::is_valid_file_segment;

mod indexes;
mod source;

pub use indexes::LiveIndexes;
use source::{db_state, source_path};

const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";
const MEDIA_TYPE: &str = "audio/mp4";
/// A live playlist changes with every page the recorder writes.
const LIVE_PLAYLIST_CACHE: &str = "no-cache";
const COMPLETE_PLAYLIST_CACHE: &str = "private, max-age=300";
/// `init.mp4` and every segment are built from pages, which never change once
/// written, so a name always gets the same bytes.
const MEDIA_CACHE: &str = "private, max-age=31536000, immutable";

#[derive(Serialize, utoipa::ToSchema)]
pub struct StateResponse {
    pub live: bool,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// The query of a live playlist request. Anything else, such as hls.js's
/// `_HLS_msn`, is ignored.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
pub struct PlaylistQuery {
    /// `YES` asks for a delta update, which lists only the last 24 seconds
    /// of a live playlist.
    #[serde(rename = "_HLS_skip")]
    #[param(rename = "_HLS_skip")]
    skip: Option<String>,
}

impl PlaylistQuery {
    pub(crate) fn delta(&self) -> bool {
        self.skip.as_deref() == Some("YES")
    }
}

/// The playlist of the recording `key`.
pub(crate) async fn playlist_response(
    indexes: &LiveIndexes,
    pool: &Pool<Postgres>,
    key: &RecordingKey,
    delta: bool,
) -> Result<HttpResponse, AppError> {
    let source = source_path(key).await.ok_or(AppError::FileNotFound)?;
    // Before the index reads the file: the bot finishes the file before its
    // row stops being live, so a row read as finished means every page is
    // there.
    let live = db_state(pool, &key.stem).await?.live;
    reply_playlist(indexes, &source, !live, delta).await
}

/// The playlist of the recording in `source`. `complete` says its recorder
/// has stopped; its last page says so too.
async fn reply_playlist(
    indexes: &LiveIndexes,
    source: &Path,
    complete: bool,
    delta: bool,
) -> Result<HttpResponse, AppError> {
    let text = indexes
        .read(source, move |index, _| Ok(playlist(index, complete, delta)))
        .await?;
    let cache = if text.ends_with("#EXT-X-ENDLIST\n") {
        COMPLETE_PLAYLIST_CACHE
    } else {
        LIVE_PLAYLIST_CACHE
    };
    Ok(HttpResponse::Ok()
        .content_type(PLAYLIST_TYPE)
        .insert_header((header::CACHE_CONTROL, cache))
        .body(text))
}

/// `init.mp4` or a media segment of the recording `key`.
pub(crate) async fn media_response(
    indexes: &LiveIndexes,
    pool: &Pool<Postgres>,
    key: &RecordingKey,
    name: MediaName,
) -> Result<HttpResponse, AppError> {
    let source = source_path(key).await.ok_or(AppError::FileNotFound)?;
    reply_media(indexes, &source, name, async {
        Ok(db_state(pool, &key.stem).await?.live)
    })
    .await
}

/// `name` from the recording in `source`. `live` is asked only for a segment
/// the index does not list while the recording grows: the shorter last one
/// is listed once the recorder has stopped, even if it never wrote its last
/// page.
async fn reply_media(
    indexes: &LiveIndexes,
    source: &Path,
    name: MediaName,
    live: impl Future<Output = Result<bool, AppError>>,
) -> Result<HttpResponse, AppError> {
    let mut bytes = indexes
        .read(source, move |index, file| media(index, file, name, false))
        .await?;
    if bytes.is_none() && !live.await? {
        bytes = indexes
            .read(source, move |index, file| media(index, file, name, true))
            .await?;
    }
    let bytes = bytes.ok_or(AppError::FileNotFound)?;
    Ok(HttpResponse::Ok()
        .content_type(MEDIA_TYPE)
        .insert_header((header::CACHE_CONTROL, MEDIA_CACHE))
        .body(bytes))
}

/// `name` built from `index`, or `None` if the playlist does not list it.
fn media(
    index: &OggIndex,
    file: &File,
    name: MediaName,
    complete: bool,
) -> Result<Option<Vec<u8>>, AppError> {
    let built = match name {
        MediaName::Init => index.init_segment(),
        MediaName::Segment(k) => index.media_segment(file, k, complete),
    };
    match built {
        Ok(bytes) => Ok(Some(bytes)),
        Err(SegmentError::NotListed) => Ok(None),
        Err(SegmentError::Io(error)) => Err(AppError::IoError(error)),
        Err(error @ (SegmentError::Corrupt { .. } | SegmentError::TooLarge)) => {
            error!(%name, %error, "live media segment could not be built");
            Err(AppError::InternalError)
        }
    }
}

/// The name of a live media file, from the request path.
pub(crate) fn media_name(name: &str) -> Result<MediaName, AppError> {
    MediaName::parse(name).ok_or_else(|| AppError::BadRequest("Invalid HLS segment name".into()))
}

fn validate_stem(s: &str) -> Result<(), AppError> {
    if is_valid_file_segment(s) {
        Ok(())
    } else {
        Err(AppError::BadRequest("Invalid stem".into()))
    }
}

/// The recording a legacy live route names, once the viewer may hear it.
async fn authorized_key(
    pool: &web::Data<Pool<Postgres>>,
    token: Option<web::ReqData<Token<Access>>>,
    (guild_id, channel_id, year, month, stem): (i64, i64, i32, u32, String),
) -> Result<RecordingKey, AppError> {
    let token = token.ok_or(AppError::Unauthorized)?;
    let month_i32 = i32::try_from(month)
        .map_err(|_| AppError::InvalidParam("invalid recording month".to_owned()))?;
    super::sessions::require_recording_access(
        pool,
        guild_id,
        channel_id,
        year,
        month_i32,
        &stem,
        token.viewer(),
    )
    .await?;
    Ok(RecordingKey::new(guild_id, channel_id, year, month, stem))
}

#[utoipa::path(
    get,
    path = "/api/audio/live/{guild_id}/{channel_id}/{year}/{month}/{stem}/playlist.m3u8",
    tag = "audio",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("channel_id" = i64, Path, description = "Discord channel id"),
        ("year" = i32, Path, description = "Recording year"),
        ("month" = u32, Path, description = "Recording month"),
        ("stem" = String, Path, description = "Recording file stem"),
        PlaylistQuery,
    ),
    responses(
        (status = 200, description = "HLS playlist of the recording so far, built from its file; live and empty until its first audio is written, and ended once it is complete", content_type = "application/vnd.apple.mpegurl"),
        (status = 400, description = "Invalid stem, or the recording is not Opus", body = crate::errors::ApiError),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing channel permission", body = crate::errors::ApiError),
        (status = 404, description = "The recording's file is not on this server", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[get(
    "/audio/live/{guild_id}/{channel_id}/{year}/{month}/{stem}/playlist.m3u8",
    wrap = "Compress::default()"
)]
pub async fn live_playlist(
    path: web::Path<(i64, i64, i32, u32, String)>,
    query: web::Query<PlaylistQuery>,
    indexes: web::Data<LiveIndexes>,
    pool: web::Data<Pool<Postgres>>,
    token: Option<web::ReqData<Token<Access>>>,
) -> Result<HttpResponse, AppError> {
    let path = path.into_inner();
    validate_stem(&path.4)?;
    let key = authorized_key(&pool, token, path).await?;
    playlist_response(&indexes, &pool, &key, query.delta()).await
}

#[utoipa::path(
    get,
    path = "/api/audio/live/{guild_id}/{channel_id}/{year}/{month}/{stem}/state",
    tag = "audio",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("channel_id" = i64, Path, description = "Discord channel id"),
        ("year" = i32, Path, description = "Recording year"),
        ("month" = u32, Path, description = "Recording month"),
        ("stem" = String, Path, description = "Recording file stem"),
    ),
    responses(
        (status = 200, description = "Live recording state", body = StateResponse),
        (status = 400, description = "Invalid stem", body = crate::errors::ApiError),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing channel permission", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[get("/audio/live/{guild_id}/{channel_id}/{year}/{month}/{stem}/state")]
pub async fn live_state(
    path: web::Path<(i64, i64, i32, u32, String)>,
    pool: web::Data<Pool<Postgres>>,
    token: Option<web::ReqData<Token<Access>>>,
) -> Result<HttpResponse, AppError> {
    let path = path.into_inner();
    validate_stem(&path.4)?;
    let key = authorized_key(&pool, token, path).await?;
    let db = db_state(&pool, &key.stem).await?;
    // A finalized recording with no end timestamp has an unknown end. Falling
    // back to the start timestamp reported every such recording as zero
    // seconds long, which the UI showed as an empty timeline.
    Ok(HttpResponse::Ok().json(StateResponse {
        live: db.live,
        started_at: db.start_ts,
        ended_at: db.end_ts,
    }))
}

#[utoipa::path(
    get,
    path = "/api/audio/live/{guild_id}/{channel_id}/{year}/{month}/{stem}/{seg}",
    tag = "audio",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("channel_id" = i64, Path, description = "Discord channel id"),
        ("year" = i32, Path, description = "Recording year"),
        ("month" = u32, Path, description = "Recording month"),
        ("stem" = String, Path, description = "Recording file stem"),
        ("seg" = String, Path, description = "`init.mp4`, or a media segment `seg_{n}.m4s` the playlist lists"),
    ),
    responses(
        (status = 200, description = "fMP4 initialization or media segment, built from the recording's file", content_type = "audio/mp4"),
        (status = 400, description = "Invalid stem or segment name, or the recording is not Opus", body = crate::errors::ApiError),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing channel permission", body = crate::errors::ApiError),
        (status = 404, description = "The playlist does not list that segment, or the recording's file is not on this server", body = crate::errors::ApiError),
        (status = 500, description = "Server error, such as a damaged page in the recording", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[get("/audio/live/{guild_id}/{channel_id}/{year}/{month}/{stem}/{seg}")]
pub async fn live_segment(
    path: web::Path<(i64, i64, i32, u32, String, String)>,
    indexes: web::Data<LiveIndexes>,
    pool: web::Data<Pool<Postgres>>,
    token: Option<web::ReqData<Token<Access>>>,
) -> Result<HttpResponse, AppError> {
    let (guild_id, channel_id, year, month, stem, seg) = path.into_inner();
    validate_stem(&stem)?;
    let name = media_name(&seg)?;
    let key = authorized_key(&pool, token, (guild_id, channel_id, year, month, stem)).await?;
    media_response(&indexes, &pool, &key, name).await
}

#[cfg(test)]
mod tests;
