//! Where a recording's file is, and whether the recording is live.

use std::path::PathBuf;

use sakiot_paths::RecordingKey;
use sqlx::{Pool, Postgres};

use crate::audio::paths::recording_path;
use crate::errors::AppError;

pub(super) async fn source_path(k: &RecordingKey) -> Option<PathBuf> {
    let recording_root = recording_path();
    let padded = k.recording_path(&recording_root);
    if tokio::fs::try_exists(&padded).await.unwrap_or(false) {
        return Some(padded);
    }
    let root = recording_root.trim_end_matches('/');
    let unpadded = PathBuf::from(root)
        .join(format!(
            "{}/{}/{}/{}",
            k.guild_id, k.channel_id, k.year, k.month
        ))
        .join(format!("{}.ogg", k.stem));
    if tokio::fs::try_exists(&unpadded).await.unwrap_or(false) {
        Some(unpadded)
    } else {
        None
    }
}

pub(super) struct DbRecordingState {
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
    /// Still being recorded: no end yet, not reaped, and its recorder alive.
    pub live: bool,
}

pub(super) async fn db_state(
    pool: &Pool<Postgres>,
    stem: &str,
) -> Result<DbRecordingState, AppError> {
    let row = sqlx::query!(
        "SELECT af.start_ts,
                af.end_ts,
                (
                    af.end_ts IS NULL
                    AND af.reaped IS FALSE
                    AND EXISTS (SELECT 1 FROM live_audio_files live WHERE live.id = af.id)
                ) AS live
           FROM audio_files af
          WHERE af.file_name = $1",
        stem
    )
    .fetch_optional(pool)
    .await?;
    Ok(row
        .map(|r| DbRecordingState {
            start_ts: r.start_ts,
            end_ts: r.end_ts,
            live: r.live.unwrap_or(false),
        })
        .unwrap_or(DbRecordingState {
            start_ts: None,
            end_ts: None,
            live: false,
        }))
}
