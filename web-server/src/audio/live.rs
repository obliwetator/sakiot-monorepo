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
//! The routes are the session ones in `sessions/manifest.rs`, addressed by
//! session and fragment.

use std::fs::File;
use std::path::Path;

use actix_web::{HttpResponse, http::header};
use sakiot_hls::{MediaName, OggIndex, SegmentError, playlist};
use sakiot_paths::RecordingKey;
use serde::Deserialize;
use sqlx::{Pool, Postgres};
use tracing::error;

use crate::errors::AppError;

mod indexes;
mod source;

pub use indexes::LiveIndexes;
use source::{is_live, source_path};

const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";
const MEDIA_TYPE: &str = "audio/mp4";
/// A live playlist changes with every page the recorder writes.
const LIVE_PLAYLIST_CACHE: &str = "no-cache";
const COMPLETE_PLAYLIST_CACHE: &str = "private, max-age=300";
/// `init.mp4` and every segment are built from pages, which never change once
/// written, so a name always gets the same bytes.
const MEDIA_CACHE: &str = "private, max-age=31536000, immutable";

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
    let live = is_live(pool, &key.stem).await?;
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
        is_live(pool, &key.stem).await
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

#[cfg(test)]
mod tests;
