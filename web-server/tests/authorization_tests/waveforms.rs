use std::collections::HashMap;

use actix_web::{App, http::StatusCode, test, web};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::RwLock;
use web_server::audio::{WaveformProgressContainer, get_session_waveform, get_waveform_data};
use web_server::auth::AuthMiddleware;

use crate::common::*;

async fn waveform_app(
    pool: &PgPool,
) -> impl actix_web::dev::Service<
    actix_http::Request,
    Response = actix_web::dev::ServiceResponse,
    Error = actix_web::Error,
> {
    test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(WaveformProgressContainer(RwLock::new(
                HashMap::new(),
            ))))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_waveform_data)
                    .service(get_session_waveform),
            ),
    )
    .await
}

async fn get_json(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse,
        Error = actix_web::Error,
    >,
    uri: &str,
) -> Result<(StatusCode, serde_json::Value), Box<dyn std::error::Error>> {
    let request = test::TestRequest::get()
        .uri(uri)
        .insert_header(("Cookie", access_cookie_value()?))
        .to_request();
    let response = test::call_service(app, request).await;
    let status = response.status();
    Ok((status, test::read_body_json(response).await))
}

async fn media_job_count(pool: &PgPool, kind: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM media_jobs WHERE kind = $1")
        .bind(kind)
        .fetch_one(pool)
        .await
}

/// Peaks frames for a recording or render, written where the server reads
/// them. Callers remove the file afterwards.
fn write_peaks(name: &str, frames: usize) -> Result<std::path::PathBuf, std::io::Error> {
    let path = sakiot_paths::DataRoots::from_env().peaks_path(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let loud = sakiot_peaks::FramePeak { min: -40, max: 50 };
    std::fs::write(&path, sakiot_peaks::encode(&vec![loud; frames]))?;
    Ok(path)
}

/// The recorder writes a recording's peaks as it records, so a live one is
/// served from them. One without peaks is decoded only once it has ended:
/// decoding a live one would leave a snapshot that stops short.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn recordings_are_served_from_their_peaks_and_decoded_only_once_ended(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let (live, with_peaks, ended) = (
        "waveform-live-without-peaks",
        "waveform-live-with-peaks",
        "waveform-ended-without-peaks",
    );
    for (stem, end_ts) in [(live, None), (with_peaks, None), (ended, Some(2_000_i64))] {
        sqlx::query(
            "WITH session AS (
                INSERT INTO recording_sessions
                    (guild_id, user_id, starting_channel_id, current_channel_id, state,
                     started_at, ended_at)
                VALUES ($2, $4, $3, $3,
                        CASE WHEN $5::bigint IS NULL THEN 'active' ELSE 'finalized' END,
                        to_timestamp(1),
                        CASE WHEN $5::bigint IS NULL THEN NULL ELSE to_timestamp(2) END)
                RETURNING id
             )
             INSERT INTO audio_files
                (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts,
                 recording_session_id, segment_index)
             SELECT $1, $2, $3, $4, 2026, 5, 1000, $5, id, 0 FROM session",
        )
        .bind(stem)
        .bind(ALLOWED_GUILD_ID)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(USER_ID)
        .bind(end_ts)
        .execute(&pool)
        .await?;
    }
    let peaks = write_peaks(with_peaks, 3_000)?;
    let app = waveform_app(&pool).await;
    let uri = |stem: &str| {
        format!("/api/audio/waveform/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/2026/5/{stem}")
    };

    let (live_status, live_body) = get_json(&app, &uri(live)).await?;
    let (peaks_status, peaks_body) = get_json(&app, &uri(with_peaks)).await?;
    let (ended_status, ended_body) = get_json(&app, &uri(ended)).await?;
    let (_, ended_again) = get_json(&app, &uri(ended)).await?;
    std::fs::remove_file(peaks)?;

    assert_eq!(live_status, StatusCode::OK);
    assert_eq!(live_body, json!({ "progress": 0, "built": false }));
    assert_eq!(peaks_status, StatusCode::OK);
    assert_eq!(peaks_body["progress"], 100);
    assert!(peaks_body["data"].is_string());
    assert_eq!(ended_status, StatusCode::ACCEPTED);
    assert_eq!(ended_again["id"], ended_body["id"]);
    assert_eq!(media_job_count(&pool, "recording_waveform").await?, 1);
    Ok(())
}

/// A session's waveform is stitched from its recordings' peaks, live or
/// finished. An ended recording without peaks is decoded for them, once.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn session_waveforms_are_stitched_from_their_recordings_peaks(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    // Ids no other test uses: their peaks live in the shared data roots.
    const LIVE: i64 = 9_100_001;
    const FINISHED: i64 = 9_100_002;
    const MISSING: i64 = 9_100_003;
    for (session_id, state, ended_at) in [
        (LIVE, "active", None),
        (FINISHED, "finalized", Some("2026-05-01T01:00:00Z")),
        (MISSING, "finalized", Some("2026-05-01T01:00:00Z")),
    ] {
        sqlx::query(
            "INSERT INTO recording_sessions
                (id, guild_id, user_id, starting_channel_id, current_channel_id, state,
                 started_at, ended_at, last_segment_index)
             VALUES ($1, $2, $3, $4, $4, $5, '2026-05-01T00:00:00Z', $6::timestamptz, 0)",
        )
        .bind(session_id)
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(state)
        .bind(ended_at)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO audio_files
                (file_name, guild_id, channel_id, user_id, year, month,
                 start_ts, end_ts, recording_session_id, segment_index)
             VALUES ($1, $2, $3, $4, 2026, 5, $5, $5 + 1000, $6, 0)",
        )
        .bind(format!("session-waveform-{session_id}"))
        .bind(ALLOWED_GUILD_ID)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(USER_ID)
        // The session's own start, 2026-05-01T00:00:00Z.
        .bind(1_777_593_600_000_i64)
        .bind(session_id)
        .execute(&pool)
        .await?;
    }
    let peaks = [LIVE, FINISHED]
        .map(|session_id| write_peaks(&format!("session-waveform-{session_id}"), 50));
    let app = waveform_app(&pool).await;
    let waveform = |session_id: i64| format!("/api/audio/sessions/{session_id}/waveform");

    let (_, live) = get_json(&app, &waveform(LIVE)).await?;
    let (_, finished) = get_json(&app, &waveform(FINISHED)).await?;
    let (_, missing) = get_json(&app, &waveform(MISSING)).await?;
    let (_, missing_again) = get_json(&app, &waveform(MISSING)).await?;
    for path in peaks {
        std::fs::remove_file(path?)?;
    }

    for stitched in [&live, &finished] {
        assert_eq!(stitched["building"], false);
        assert!(stitched["data"].is_string());
    }
    assert_eq!(missing["building"], true);
    assert_eq!(missing_again["job_id"], missing["job_id"]);
    assert_eq!(media_job_count(&pool, "session_waveform").await?, 1);
    assert_eq!(media_job_count(&pool, "recording_waveform").await?, 0);
    Ok(())
}
