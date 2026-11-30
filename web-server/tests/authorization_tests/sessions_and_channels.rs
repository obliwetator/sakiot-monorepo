use std::collections::HashMap;

use actix_web::{App, http::StatusCode, test, web};
use sakiot_permissions::{Capabilities, Membership};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::RwLock;
use web_server::audio::{
    LiveIndexes, SilenceJobContainer, WaveformProgressContainer, create_session_clip,
    download_audio, download_session, generate_session_channel_mix, get_audio,
    get_clip_waveform_data, get_current_month_permission, get_recording_events,
    get_session_channel_mix, get_session_channel_mix_media, get_session_events,
    get_session_listing_entry, get_session_manifest, get_session_segment, get_session_silence_free,
    get_session_silence_free_waveform, get_session_silence_removal_status, get_session_waveform,
    get_waveform_data, live_playlist, live_segment, live_state,
    rebuild_session_silence_free_waveform, rebuild_session_waveform, remove_session_silence,
    remove_silence, session_live_playlist, session_live_segment,
};
use web_server::auth::AuthMiddleware;
use web_server::clips::{create_clip, delete as delete_clip, get_clip, get_clips, rename_clip};
use web_server::permissions::Viewer;
use web_server::stamps::get_stamps;

use crate::admin_and_previews::{ADMIN_ID, INSIDER_ROLE_ID, MANAGER_ID, seed_role_preview_data};
use crate::common::*;

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn one_inaccessible_fragment_denies_every_session_endpoint(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    // One denied fragment must fail the session atomically: never return a
    // permitted subset of its audio, metadata, or derived media.
    seed_authorization_data(&pool).await?;
    let denied_channel_id = ALLOWED_CHANNEL_ID + 1;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'denied-in-session')",
    )
    .bind(denied_channel_id)
    .bind(ALLOWED_GUILD_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO channel_permissions
            (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $2, 'user', 0, $3)",
    )
    .bind(denied_channel_id)
    .bind(USER_ID)
    .bind(CONNECT_PERMISSION)
    .execute(&pool)
    .await?;

    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $4, 'finalized',
                 to_timestamp(1), to_timestamp(3), 'test', 1)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(OTHER_USER_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(denied_channel_id)
    .fetch_one(&pool)
    .await?;
    let first_audio_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('session-allowed-fragment', $1, $2, $3, 1970, 1,
                 1000, 2000, $4, 0)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(session_id)
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('session-denied-fragment', $1, $2, $3, 1970, 1,
                 2000, 3000, $4, 1)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(denied_channel_id)
    .bind(OTHER_USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;

    let cookie = access_cookie_value()?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .app_data(web::Data::new(WaveformProgressContainer(RwLock::new(
                HashMap::new(),
            ))))
            .app_data(web::Data::new(LiveIndexes::default()))
            .app_data(web::Data::new(SilenceJobContainer::default()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_session_manifest)
                    .service(get_session_events)
                    .service(get_session_channel_mix)
                    .service(generate_session_channel_mix)
                    .service(get_session_channel_mix_media)
                    .service(get_session_waveform)
                    .service(rebuild_session_waveform)
                    .service(download_session)
                    .service(create_session_clip)
                    .service(get_session_silence_removal_status)
                    .service(remove_session_silence)
                    .service(get_session_silence_free)
                    .service(get_session_silence_free_waveform)
                    .service(rebuild_session_silence_free_waveform)
                    .service(session_live_playlist)
                    .service(session_live_segment)
                    .service(get_session_segment)
                    .service(get_audio)
                    .service(download_audio)
                    .service(get_waveform_data)
                    .service(get_recording_events)
                    .service(remove_silence)
                    .service(live_playlist)
                    .service(live_state)
                    .service(live_segment)
                    .service(create_clip),
            ),
    )
    .await;

    let forbidden_gets = [
        format!("/api/audio/sessions/{session_id}/manifest"),
        format!("/api/audio/sessions/{session_id}/events"),
        format!("/api/audio/sessions/{session_id}/channel-mix"),
        format!("/api/audio/sessions/{session_id}/channel-mix/media"),
        format!("/api/audio/sessions/{session_id}/silence-free"),
        format!("/api/audio/sessions/{session_id}/silence-free/waveform"),
        format!("/api/audio/sessions/{session_id}/remove-silence"),
        format!("/api/audio/sessions/{session_id}/channel-mix"),
        format!("/api/audio/sessions/{session_id}/waveform"),
        format!("/api/audio/sessions/{session_id}/download"),
        format!("/api/audio/sessions/{session_id}/segments/{first_audio_id}"),
        format!("/api/audio/sessions/{session_id}/live/{first_audio_id}/playlist.m3u8"),
        format!("/api/audio/sessions/{session_id}/live/{first_audio_id}/seg_00000.m4s"),
        format!(
            "/api/audio/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment"
        ),
        format!(
            "/api/download/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment"
        ),
        format!(
            "/api/audio/waveform/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment"
        ),
        format!(
            "/api/audio/events/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment"
        ),
        format!(
            "/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment/playlist.m3u8"
        ),
        format!(
            "/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment/state"
        ),
        format!(
            "/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment/seg_00000.m4s"
        ),
    ];
    for uri in forbidden_gets {
        let request = test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }

    for uri in [
        format!("/api/audio/sessions/{session_id}/waveform/rebuild"),
        format!("/api/audio/sessions/{session_id}/silence-free/waveform/rebuild"),
        format!("/api/audio/sessions/{session_id}/clips"),
        format!("/api/audio/sessions/{session_id}/remove-silence"),
        format!(
            "/api/audio/clips/create/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment"
        ),
        format!(
            "/api/audio/remove-silence/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/session-allowed-fragment"
        ),
    ] {
        let request = test::TestRequest::post()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .insert_header(("Idempotency-Key", "session-auth-test"))
            .set_json(json!({"start": 0.0, "end": 1.0}))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{uri}");
    }
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn traversal_file_names_are_rejected_by_every_audio_handler(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    // Segment validation runs before authorization or any filesystem access,
    // so no seed data is needed: a traversal-shaped name must answer 400 no
    // matter what exists on disk or in the database. `%2F`/`%5C` matter
    // because actix percent-decodes captured path parameters, so the handlers
    // really receive `..`-with-separators here.
    let cookie = access_cookie_value()?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .app_data(web::Data::new(WaveformProgressContainer(RwLock::new(
                HashMap::new(),
            ))))
            .app_data(web::Data::new(LiveIndexes::default()))
            .app_data(web::Data::new(SilenceJobContainer::default()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_audio)
                    .service(download_audio)
                    .service(get_waveform_data)
                    .service(get_clip_waveform_data)
                    .service(get_recording_events)
                    .service(remove_silence)
                    .service(live_playlist)
                    .service(live_state)
                    .service(live_segment)
                    .service(create_clip),
            ),
    )
    .await;

    for name in [
        "..%2F..%2Fsecret",
        "..",
        "..%5Csecret",
        "bad%27name",
        "bad%00name",
    ] {
        let get_uris = [
            format!("/api/audio/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}"),
            format!("/api/download/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}"),
            format!("/api/audio/waveform/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}"),
            format!("/api/audio/events/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}"),
            format!(
                "/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}/playlist.m3u8"
            ),
            format!("/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}/state"),
            format!(
                "/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}/seg_00000.m4s"
            ),
        ];
        for uri in get_uris {
            let request = test::TestRequest::get()
                .uri(&uri)
                .insert_header(("Cookie", cookie.clone()))
                .to_request();
            let response = test::call_service(&app, request).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }

        let post_uris = [
            format!(
                "/api/audio/remove-silence/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}"
            ),
            format!(
                "/api/audio/clips/create/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/{name}"
            ),
        ];
        for uri in post_uris {
            let request = test::TestRequest::post()
                .uri(&uri)
                .insert_header(("Cookie", cookie.clone()))
                .insert_header(("X-CSRF-Token", CSRF))
                .insert_header(("Idempotency-Key", "traversal-test"))
                .set_json(json!({"start": 0.0, "end": 1.0}))
                .to_request();
            let response = test::call_service(&app, request).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{uri}");
        }
    }

    // Clip ids are interpolated into derived-artifact paths too.
    let request = test::TestRequest::get()
        .uri(&format!(
            "/api/audio/clips/waveform/{ALLOWED_GUILD_ID}/..%2F..%2Fsecret"
        ))
        .insert_header(("Cookie", cookie.clone()))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn both_timelines_show_when_the_bot_was_deafened(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $3, 'finalized',
                 to_timestamp(100), to_timestamp(200), 'test', 0)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(USER_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('deafened-file', $1, $2, $3, 1970, 1, 100000, 200000, $4, 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;
    // Already deafened when the session began, and undeafened 20 s into it.
    let actor_id = 777_777_i64;
    sqlx::query(
        "INSERT INTO bot_voice_log
            (guild_id, kind, channel_id, actor_id, attribution, occurred_at)
         VALUES ($1, 'deafened', $2, $3, 'exact', to_timestamp(90)),
                ($1, 'undeafened', $2, $3, 'exact', to_timestamp(120))",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(actor_id)
    .execute(&pool)
    .await?;
    let cookie = access_cookie_value()?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_session_events)
                    .service(get_recording_events),
            ),
    )
    .await;

    for uri in [
        format!("/api/audio/sessions/{session_id}/events"),
        format!("/api/audio/events/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/1970/1/deafened-file"),
    ] {
        let request = test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request();
        let events: serde_json::Value = test::call_and_read_body_json(&app, request).await;
        let spans: Vec<_> = events
            .as_array()
            .ok_or("events are a list")?
            .iter()
            .map(|event| (event["event_type"].as_str(), event["offset_ms"].as_i64()))
            .filter(|(event_type, _)| event_type.is_some_and(|name| name.starts_with("bot_")))
            .collect();
        assert_eq!(
            spans,
            [
                (Some("bot_deafened"), Some(0)),
                (Some("bot_undeafened"), Some(20_000))
            ],
            "{uri}"
        );
        assert!(
            !events.to_string().contains(&actor_id.to_string()),
            "who did it stays in the managers' log: {events}"
        );
    }
    Ok(())
}

/// A channel mix holds every track the viewer may hear and leaves out the
/// rest, rather than refusing the whole mix: someone else's voice counts
/// from the channel the track's audio came from, as a clip's does, and a
/// removed session is no one's to hear.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_channel_mix_leaves_out_only_the_tracks_the_viewer_may_not_hear(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let lost = ALLOWED_CHANNEL_ID + 1;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name) VALUES ($1, $2, 2, 'lost')",
    )
    .bind(lost)
    .bind(ALLOWED_GUILD_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $2, 'user', 0, $3)",
    )
    .bind(lost)
    .bind(USER_ID)
    .bind(CONNECT_PERMISSION)
    .execute(&pool)
    .await?;
    // A session of `speaker` with one recording per (channel, start, end).
    let record = |speaker: i64, parts: Vec<(i64, i64, i64)>| {
        let pool = pool.clone();
        async move {
            let session_id = sqlx::query_scalar::<_, i64>(
                "INSERT INTO recording_sessions
                    (guild_id, user_id, starting_channel_id, current_channel_id, state,
                     started_at, ended_at, end_reason, last_segment_index)
                 VALUES ($1, $2, $3, $3, 'finalized', to_timestamp(1), to_timestamp(4),
                         'test', $4)
                 RETURNING id",
            )
            .bind(ALLOWED_GUILD_ID)
            .bind(speaker)
            .bind(parts[0].0)
            .bind(i32::try_from(parts.len())? - 1)
            .fetch_one(&pool)
            .await?;
            for (index, (channel_id, start, end)) in parts.into_iter().enumerate() {
                sqlx::query(
                    "INSERT INTO audio_files
                        (file_name, guild_id, channel_id, user_id, year, month,
                         start_ts, end_ts, recording_session_id, segment_index)
                     VALUES ($1, $2, $3, $4, 1970, 1, $5, $6, $7, $8)",
                )
                .bind(format!("mix-{speaker}-{index}"))
                .bind(ALLOWED_GUILD_ID)
                .bind(channel_id)
                .bind(speaker)
                .bind(start)
                .bind(end)
                .bind(session_id)
                .bind(i32::try_from(index)?)
                .execute(&pool)
                .await?;
            }
            Ok::<i64, Box<dyn std::error::Error>>(session_id)
        }
    };
    let anchor = record(OTHER_USER_ID, vec![(ALLOWED_CHANNEL_ID, 1000, 3000)]).await?;
    // Talking in the allowed channel, then moving to the lost one.
    record(
        31,
        vec![(ALLOWED_CHANNEL_ID, 1000, 2000), (lost, 2000, 3000)],
    )
    .await?;
    let removed = record(32, vec![(ALLOWED_CHANNEL_ID, 1000, 3000)]).await?;
    sqlx::query("UPDATE recording_sessions SET deletion_requested_at = now() WHERE id = $1")
        .bind(removed)
        .execute(&pool)
        .await?;
    // The viewer's own session in the lost channel, with someone else there.
    let own = record(USER_ID, vec![(lost, 1000, 3000)]).await?;
    record(33, vec![(lost, 1000, 3000)]).await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_session_channel_mix),
            ),
    )
    .await;
    let participants = |session_id: i64, user_id: i64| {
        let app = &app;
        async move {
            let request = test::TestRequest::get()
                .uri(&format!("/api/audio/sessions/{session_id}/channel-mix"))
                .insert_header(("Cookie", access_cookie_for(user_id)?))
                .to_request();
            let response = test::call_service(app, request).await;
            assert_eq!(response.status(), StatusCode::OK, "mix of {session_id}");
            let mix: serde_json::Value = test::read_body_json(response).await;
            let mut users: Vec<String> = mix["participants"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|participant| participant["user_id"].as_str().map(str::to_owned))
                .collect();
            users.sort_unstable();
            Ok::<Vec<String>, Box<dyn std::error::Error>>(users)
        }
    };
    assert_eq!(
        participants(anchor, USER_ID).await?,
        [OTHER_USER_ID.to_string(), "31".to_string()]
    );
    // Their own session's mix: their voice, without the one they may not hear.
    assert_eq!(participants(own, USER_ID).await?, [USER_ID.to_string()]);
    // A speaker who keeps their recordings private leaves the mix.
    sqlx::query("INSERT INTO recording_private (guild_id, user_id) VALUES ($1, 31)")
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    assert_eq!(
        participants(anchor, USER_ID).await?,
        [OTHER_USER_ID.to_string()]
    );
    Ok(())
}

/// Without a mix to fall back on, the status shows the viewer's last failed
/// render, so they can read why and retry it.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_failed_channel_mix_render_is_reported(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let mut sessions = Vec::new();
    for speaker in [OTHER_USER_ID, USER_ID] {
        let session_id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state,
                 started_at, ended_at, end_reason, last_segment_index)
             VALUES ($1, $2, $3, $3, 'finalized', to_timestamp(1), to_timestamp(4), 'test', 0)
             RETURNING id",
        )
        .bind(ALLOWED_GUILD_ID)
        .bind(speaker)
        .bind(ALLOWED_CHANNEL_ID)
        .fetch_one(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO audio_files
                (file_name, guild_id, channel_id, user_id, year, month,
                 start_ts, end_ts, recording_session_id, segment_index)
             VALUES ($1, $2, $3, $4, 1970, 1, 1000, 3000, $5, 0)",
        )
        .bind(format!("failed-mix-{speaker}"))
        .bind(ALLOWED_GUILD_ID)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(speaker)
        .bind(session_id)
        .execute(&pool)
        .await?;
        sessions.push(session_id);
    }
    let anchor = sessions[0];

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_session_channel_mix),
            ),
    )
    .await;
    let mix = || async {
        let request = test::TestRequest::get()
            .uri(&format!("/api/audio/sessions/{anchor}/channel-mix"))
            .insert_header(("Cookie", access_cookie_for(USER_ID)?))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let mix: serde_json::Value = test::read_body_json(response).await;
        Ok::<serde_json::Value, Box<dyn std::error::Error>>(mix)
    };
    assert_eq!(mix().await?["status"], "idle");

    sqlx::query(
        "INSERT INTO media_jobs
            (id, kind, guild_id, user_id, idempotency_key, resource_key, request, state, error)
         VALUES ('failed-mix', 'session_mix', $1, $2, 'key', $3, '{}', 'failed', 'ffmpeg exited')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(USER_ID)
    .bind(format!("session-mix:{anchor}:all_recordings"))
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO media_job_viewers (job_id, user_id) VALUES ('failed-mix', $1)")
        .bind(USER_ID)
        .execute(&pool)
        .await?;

    let failed = mix().await?;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["reason"]["code"], "render_failed");
    assert_eq!(failed["job_id"], "failed-mix");
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn view_channel_deny_hides_voice_channel_with_inherited_connect(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let hidden_channel_id = ALLOWED_CHANNEL_ID + 1;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'hidden')",
    )
    .bind(hidden_channel_id)
    .bind(ALLOWED_GUILD_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $2, 'role', 0, $3)",
    )
    .bind(hidden_channel_id)
    .bind(ALLOWED_GUILD_ID)
    .bind(VIEW_CHANNEL_PERMISSION)
    .execute(&pool)
    .await?;

    let pool = web::Data::new(pool);
    let visible = listening_channels(&pool, ALLOWED_GUILD_ID, Viewer::discord(USER_ID)).await?;
    assert!(visible.contains(&ALLOWED_CHANNEL_ID));
    assert!(!visible.contains(&hidden_channel_id));

    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn the_login_owner_flag_grants_owner_rights_only_to_dev_logins(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    // The seeding tools grant the dev account `owner = true` in user_guilds
    // for guilds imported from production, whose real owner is someone else.
    sqlx::query("UPDATE user_guilds SET owner = true WHERE id = $1 AND user_id = $2")
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE roles SET permission = 0 WHERE guild_id = $1 AND role_id = $1")
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;

    let pool = web::Data::new(pool);
    let dev = Viewer {
        user_id: USER_ID,
        dev: true,
    };
    let owner = access(&pool, ALLOWED_GUILD_ID, dev).await?;
    assert_eq!(owner.membership, Membership::Owner);
    assert_eq!(owner.guild, Capabilities::MANAGEMENT);
    // A Discord login's owner rights come from the bot (`guilds.owner_id`)
    // only; the login snapshot's flag counts for nothing.
    let member = access(&pool, ALLOWED_GUILD_ID, Viewer::discord(USER_ID)).await?;
    assert_eq!(member.membership, Membership::Member);
    assert_eq!(member.guild, Capabilities::empty());

    // Without the flag, the dev login is a plain member too.
    sqlx::query("UPDATE user_guilds SET owner = false WHERE id = $1 AND user_id = $2")
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .execute(pool.get_ref())
        .await?;
    let member = access(&pool, ALLOWED_GUILD_ID, dev).await?;
    assert_eq!(member.membership, Membership::Member);
    assert_eq!(member.guild, Capabilities::empty());
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn stamps_include_only_fully_accessible_logical_sessions(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let denied_channel_id = ALLOWED_CHANNEL_ID + 1;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'denied-in-session')",
    )
    .bind(denied_channel_id)
    .bind(ALLOWED_GUILD_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO channel_permissions
            (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $2, 'user', 0, $3)",
    )
    .bind(denied_channel_id)
    .bind(USER_ID)
    .bind(CONNECT_PERMISSION)
    .execute(&pool)
    .await?;

    let accessible_session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $3, 'finalized',
                 to_timestamp(1), to_timestamp(3), 'test', 1)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(OTHER_USER_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('accessible-first', $1, $2, $3, 1970, 1,
                 1000, 2000, $4, 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(accessible_session_id)
    .execute(&pool)
    .await?;
    let accessible_audio_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('accessible-second', $1, $2, $3, 1970, 1,
                 2000, 3000, $4, 1)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(accessible_session_id)
    .fetch_one(&pool)
    .await?;

    let restricted_session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $4, 'finalized',
                 to_timestamp(4), to_timestamp(6), 'test', 1)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(OTHER_USER_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(denied_channel_id)
    .fetch_one(&pool)
    .await?;
    let restricted_audio_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('restricted-allowed-fragment', $1, $2, $3, 1970, 1,
                 4000, 5000, $4, 0)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(restricted_session_id)
    .fetch_one(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('restricted-denied-fragment', $1, $2, $3, 1970, 1,
                 5000, 6000, $4, 1)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(denied_channel_id)
    .bind(OTHER_USER_ID)
    .bind(restricted_session_id)
    .execute(&pool)
    .await?;

    sqlx::query(
        "INSERT INTO stamps
            (guild_id, channel_id, target_user_id, stamper_user_id,
             stamp_ts, offset_ms, audio_file_id, recording_session_id, note)
         VALUES
            ($1, $2, $3, $3, 2500, 100, $4, $5, 'accessible-session'),
            ($1, $2, $3, $3, 4500, 0, $6, $7, 'restricted-session'),
            ($1, $2, $3, $3, 2600, 0, NULL, $5, 'session-without-fragment')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(accessible_audio_id)
    .bind(accessible_session_id)
    .bind(restricted_audio_id)
    .bind(restricted_session_id)
    .execute(&pool)
    .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool))
            .app_data(web::Data::new(access_keys()))
            .service(web::scope("/api").wrap(AuthMiddleware).service(get_stamps)),
    )
    .await;
    let request = test::TestRequest::get()
        .uri("/api/stamps/1")
        .insert_header(("Cookie", access_cookie_value()?))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Vec<serde_json::Value> = test::read_body_json(response).await;

    let accessible = body
        .iter()
        .find(|stamp| stamp["note"] == "accessible-session")
        .expect("accessible stamp");
    assert_eq!(
        accessible["recording_session_id"],
        accessible_session_id.to_string()
    );
    assert_eq!(accessible["segment_index"], 1);
    assert_eq!(accessible["session_started_at_ms"], 1000);
    assert_eq!(accessible["session_fragment_count"], 2);

    let without_fragment = body
        .iter()
        .find(|stamp| stamp["note"] == "session-without-fragment")
        .expect("session-only stamp");
    assert_eq!(
        without_fragment["recording_session_id"],
        accessible_session_id.to_string()
    );
    assert!(without_fragment["audio_file_id"].is_null());
    assert!(without_fragment["segment_index"].is_null());
    assert_eq!(without_fragment["session_started_at_ms"], 1000);
    assert_eq!(without_fragment["session_fragment_count"], 2);

    let restricted = body
        .iter()
        .find(|stamp| stamp["note"] == "restricted-session")
        .expect("restricted stamp");
    assert!(restricted["recording_session_id"].is_null());
    assert!(restricted["session_started_at_ms"].is_null());
    assert!(restricted["session_fragment_count"].is_null());
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn forbidden_cross_guild_requests_are_rejected(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let cookie = access_cookie_value()?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .app_data(web::Data::new(SilenceJobContainer::default()))
            .app_data(web::Data::new(WaveformProgressContainer(RwLock::new(
                HashMap::new(),
            ))))
            .app_data(web::Data::new(LiveIndexes::default()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_audio)
                    .service(download_audio)
                    .service(get_waveform_data)
                    .service(remove_silence)
                    .service(live_playlist)
                    .service(live_state)
                    .service(live_segment)
                    .service(get_clips)
                    .service(create_clip)
                    .service(rename_clip)
                    .service(get_clip)
                    .service(delete_clip)
                    .service(get_stamps),
            ),
    )
    .await;

    let forbidden_gets = [
        "/api/audio/2/200/2026/5/forbidden-rec.ogg",
        "/api/download/2/200/2026/5/forbidden-rec.ogg",
        "/api/audio/waveform/2/200/2026/5/forbidden-rec",
        "/api/audio/live/2/200/2026/5/forbidden-rec/playlist.m3u8",
        "/api/audio/live/2/200/2026/5/forbidden-rec/state",
        "/api/audio/live/2/200/2026/5/forbidden-rec/seg_00000.m4s",
        "/api/audio/clips/2",
        "/api/audio/clips/2/forbidden-clip",
        "/api/stamps/2",
    ];

    for uri in forbidden_gets {
        let req = test::TestRequest::get()
            .uri(uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("Idempotency-Key", "forbidden-test"))
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }

    let req = test::TestRequest::post()
        .uri("/api/audio/remove-silence/2/200/2026/5/forbidden-rec")
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .insert_header(("Idempotency-Key", "forbidden-test"))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let req = test::TestRequest::post()
        .uri("/api/audio/clips/create/2/200/2026/5/forbidden-rec")
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"start": 0.0, "end": 2.0, "name": "forbidden"}))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let req = test::TestRequest::delete()
        .uri("/api/audio/clips/2/forbidden-clip")
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let req = test::TestRequest::put()
        .uri("/api/audio/clips/2/forbidden-clip")
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"name": "not allowed"}))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let req = test::TestRequest::put()
        .uri("/api/audio/clips/1/own-clip")
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"name": "  renamed clip  "}))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let name = sqlx::query_scalar::<_, Option<String>>(
        "SELECT name FROM clips WHERE guild_id = $1 AND clip_id = 'own-clip'",
    )
    .bind(ALLOWED_GUILD_ID)
    .fetch_one(&pool)
    .await?;
    assert_eq!(name.as_deref(), Some("renamed clip"));

    let req = test::TestRequest::delete()
        .uri("/api/audio/clips/1/own-clip")
        .insert_header(("Cookie", cookie))
        .insert_header(("X-CSRF-Token", CSRF))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let row = sqlx::query!(
        "SELECT deleted_at FROM clips WHERE guild_id = $1 AND clip_id = 'own-clip'",
        ALLOWED_GUILD_ID
    )
    .fetch_one(&pool)
    .await?;
    assert!(row.deleted_at.is_some());

    Ok(())
}

/// A finalized recording with no end timestamp has an unknown end. Falling
/// back to the start timestamp made it look zero seconds long.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn live_state_reports_no_end_for_a_finalized_recording_without_one(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let stem = "no-end-timestamp";
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts, end_ts)
         VALUES ($1, $2, $3, $4, 2026, 5, 1000, NULL)",
    )
    .bind(stem)
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .execute(&pool)
    .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(web::scope("/api").wrap(AuthMiddleware).service(live_state)),
    )
    .await;
    let request = test::TestRequest::get()
        .uri(&format!(
            "/api/audio/live/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/2026/5/{stem}/state"
        ))
        .insert_header(("Cookie", access_cookie_value()?))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(response).await;
    assert_eq!(body["started_at"], json!(1000));
    assert_eq!(
        body["ended_at"],
        serde_json::Value::Null,
        "an unknown end must stay unknown, not become the start timestamp"
    );
    Ok(())
}

// ---- each authorization result reads one consistent snapshot ----

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn authorization_never_mixes_two_committed_states(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    // Two cache states that both let the member join the channel: in one the
    // member's role grants VIEW_CHANNEL guild-wide; in the other it does not,
    // but a channel overwrite for the role allows it. Reading the role's
    // guild bits from the second state and the overwrites from the first
    // denies access, so any denial is a mixed read.
    seed_authorization_data(&pool).await?;
    let role_id: i64 = 1301;
    sqlx::query("UPDATE roles SET permission = $2 WHERE role_id = $1")
        .bind(ALLOWED_GUILD_ID)
        .bind(CONNECT_PERMISSION)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO roles (guild_id, role_id, permission, name)
         VALUES ($1, $2, $3, 'Viewers')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(role_id)
    .bind(VIEW_CHANNEL_PERMISSION)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(USER_ID)
        .bind(role_id)
        .execute(&pool)
        .await?;

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let pool = pool.clone();
        let stop = std::sync::Arc::clone(&stop);
        tokio::spawn(async move {
            let mut overwrite = false;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                overwrite = !overwrite;
                let mut transaction = pool.begin().await?;
                sqlx::query("UPDATE roles SET permission = $2 WHERE role_id = $1")
                    .bind(role_id)
                    .bind(if overwrite {
                        0
                    } else {
                        VIEW_CHANNEL_PERMISSION
                    })
                    .execute(&mut *transaction)
                    .await?;
                if overwrite {
                    sqlx::query(
                        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
                         VALUES ($1, $2, 'role', $3, 0)",
                    )
                    .bind(ALLOWED_CHANNEL_ID)
                    .bind(role_id)
                    .bind(VIEW_CHANNEL_PERMISSION)
                    .execute(&mut *transaction)
                    .await?;
                } else {
                    sqlx::query("DELETE FROM channel_permissions WHERE target_id = $1")
                        .bind(role_id)
                        .execute(&mut *transaction)
                        .await?;
                }
                transaction.commit().await?;
            }
            Ok::<_, sqlx::Error>(())
        })
    };

    let pool = web::Data::new(pool);
    let mut denied = 0;
    for _ in 0..400 {
        let visible = listening_channels(&pool, ALLOWED_GUILD_ID, Viewer::discord(USER_ID)).await?;
        if !visible.contains(&ALLOWED_CHANNEL_ID) {
            denied += 1;
        }
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    writer.await??;
    assert_eq!(denied, 0, "mixed reads denied access {denied} times");
    Ok(())
}

// ---- the targeted session entry matches the full listing ----

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn session_entry_equals_the_listing_entry_for_every_view(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_role_preview_data(&pool).await?;
    let session_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM recording_sessions")
        .fetch_all(&pool)
        .await?;
    // A deleted session is never listed or returned.
    let deleted: i64 = sqlx::query_scalar(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, deletion_requested_at)
         VALUES ($1, $2, $3, $3, 'finalized', to_timestamp(50), now())
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(OTHER_USER_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .fetch_one(&pool)
    .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_session_listing_entry)
                    .service(get_current_month_permission),
            ),
    )
    .await;
    let get =
        async |viewer: i64, uri: String| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
            let request = test::TestRequest::get()
                .uri(&uri)
                .insert_header(("Cookie", access_cookie_for(viewer)?))
                .to_request();
            let response = test::call_service(&app, request).await;
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            Ok(test::read_body_json(response).await)
        };

    let views = [
        (USER_ID, None),
        (MANAGER_ID, None),
        (MANAGER_ID, Some(INSIDER_ROLE_ID)),
        (MANAGER_ID, Some(ALLOWED_GUILD_ID)),
        (ADMIN_ID, None),
        (ADMIN_ID, Some(INSIDER_ROLE_ID)),
    ];
    let mut checked = 0;
    for (viewer, as_role) in views {
        let query = as_role.map_or_else(String::new, |role| format!("?as_role={role}"));
        let tree = get(viewer, format!("/api/current/{ALLOWED_GUILD_ID}{query}")).await?;

        // Every listed session, narrowed to itself, is what the endpoint returns.
        let mut expected: HashMap<String, serde_json::Value> = HashMap::new();
        for channel in tree.as_array().into_iter().flatten() {
            for dir in channel["dirs"].as_array().into_iter().flatten() {
                for (month, files) in dir["months"].as_object().into_iter().flatten() {
                    for file in files.as_array().into_iter().flatten() {
                        let Some(id) = file["recording_session_id"].as_str() else {
                            continue;
                        };
                        expected.insert(
                            id.to_string(),
                            json!({
                                "channel_id": channel["channel_id"],
                                "dirs": [{ "year": dir["year"], "months": { month: [file] } }],
                            }),
                        );
                    }
                }
            }
        }
        for id in session_ids.iter().chain([&deleted]) {
            let entry = get(
                viewer,
                format!("/api/current/{ALLOWED_GUILD_ID}/sessions/{id}{query}"),
            )
            .await?;
            let want = expected
                .get(&id.to_string())
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            assert_eq!(
                entry, want,
                "viewer {viewer}, as_role {as_role:?}, session {id}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, views.len() * (session_ids.len() + 1));
    Ok(())
}
