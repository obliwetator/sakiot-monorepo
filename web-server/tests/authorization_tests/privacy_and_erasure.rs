use std::collections::HashMap;

use actix_web::{App, http::StatusCode, test, web};
use sakiot_permissions::Membership;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::RwLock;
use web_server::admin::voice_settings::get_voice_settings;
use web_server::audio::{
    WaveformProgressContainer, create_session_clip, get_audio, get_current_month_permission,
    get_live_stems, get_session_channel_mix, get_session_listing_entry, get_session_manifest,
};
use web_server::auth::AuthMiddleware;
use web_server::clip_editor::compose_clip;
use web_server::clips::{create_clip, get_clip, get_clips};
use web_server::permissions::Viewer;
use web_server::recording_deletion::{
    DeletionPolicy, delete_recording, get_erasure, request_clip_erasure, request_session_erasure,
    undo_erasure,
};
use web_server::recording_opt_out::{get_recording_opt_out, put_recording_opt_out};
use web_server::recording_privacy::{get_recording_privacy, put_recording_privacy};
use web_server::stamps::get_stamps;

use crate::common::*;
use crate::support;

/// A member's own voice stays theirs in a channel they can no longer listen
/// in: their sessions, recordings, clips and stamps are listed and playable
/// there, while anyone else's, or one mixing in anyone else's voice, stays
/// hidden. Hearing your own voice is not making something new of it:
/// clipping it still takes `create_clips` there.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_members_own_voice_stays_theirs_in_a_channel_they_lost(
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
    // Each speaker's session: a second in the allowed channel, then one in
    // the lost one.
    let mut sessions = Vec::new();
    for (speaker, name) in [(USER_ID, "own"), (OTHER_USER_ID, "theirs")] {
        let session_id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state,
                 started_at, ended_at, end_reason, last_segment_index)
             VALUES ($1, $2, $3, $4, 'finalized', to_timestamp(1), to_timestamp(3), 'test', 1)
             RETURNING id",
        )
        .bind(ALLOWED_GUILD_ID)
        .bind(speaker)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(lost)
        .fetch_one(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO audio_files
                (file_name, guild_id, channel_id, user_id, year, month,
                 start_ts, end_ts, recording_session_id, segment_index)
             VALUES ($1 || '-first', $2, $3, $5, 1970, 1, 1000, 2000, $6, 0),
                    ($1 || '-second', $2, $4, $5, 1970, 1, 2000, 3000, $6, 1),
                    ($1 || '-alone', $2, $4, $5, 1970, 1, 5000, 6000, NULL, NULL)",
        )
        .bind(name)
        .bind(ALLOWED_GUILD_ID)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(lost)
        .bind(speaker)
        .bind(session_id)
        .execute(&pool)
        .await?;
        sessions.push(session_id);
    }
    let [own_session, their_session] = sessions[..] else {
        unreachable!("two sessions");
    };
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id,
             saved_file_name, start_time)
         VALUES ('own-clip-in-lost', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint], $4,
                 'own/own.ogg', 0),
                ('their-clip-in-lost', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $4,
                 'own/theirs.ogg', 0),
                ('both-voices-in-lost', $1, $2, ARRAY[$2::bigint],
                 ARRAY[$3::bigint, $4::bigint], $3, 'own/both.ogg', 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(lost)
    .bind(USER_ID)
    .bind(OTHER_USER_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO stamps
            (guild_id, channel_id, target_user_id, stamper_user_id, stamp_ts, note,
             recording_session_id)
         VALUES ($1, $2, $3, $4, 2500, 'on me', $5), ($1, $2, $4, $3, 2500, 'on them', $6)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(lost)
    .bind(USER_ID)
    .bind(OTHER_USER_ID)
    .bind(own_session)
    .bind(their_session)
    .execute(&pool)
    .await?;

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
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_current_month_permission)
                    .service(get_session_listing_entry)
                    .service(get_session_manifest)
                    .service(get_audio)
                    .service(get_clips)
                    .service(get_clip)
                    .service(get_stamps)
                    .service(create_session_clip)
                    .service(create_clip)
                    .service(compose_clip),
            ),
    )
    .await;
    let cookie = access_cookie_value()?;
    let get = |uri: String| {
        test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request()
    };

    let tree: serde_json::Value =
        test::call_and_read_body_json(&app, get(format!("/api/current/{ALLOWED_GUILD_ID}"))).await;
    let tree = tree.to_string();
    assert!(tree.contains(&format!("\"{own_session}\"")), "{tree}");
    assert!(!tree.contains(&format!("\"{their_session}\"")), "{tree}");
    assert!(
        tree.contains("own-alone") && !tree.contains("theirs-alone"),
        "{tree}"
    );
    for (session_id, listed) in [(own_session, true), (their_session, false)] {
        let entry: serde_json::Value = test::call_and_read_body_json(
            &app,
            get(format!(
                "/api/current/{ALLOWED_GUILD_ID}/sessions/{session_id}"
            )),
        )
        .await;
        assert_eq!(!entry.is_null(), listed, "entry of {session_id}");
    }

    for (uri, allowed) in [
        (format!("/api/audio/sessions/{own_session}/manifest"), true),
        (
            format!("/api/audio/sessions/{their_session}/manifest"),
            false,
        ),
        (
            format!("/api/audio/{ALLOWED_GUILD_ID}/{lost}/1970/1/own-alone"),
            true,
        ),
        (
            format!("/api/audio/{ALLOWED_GUILD_ID}/{lost}/1970/1/theirs-alone"),
            false,
        ),
        (
            format!("/api/audio/clips/{ALLOWED_GUILD_ID}/own-clip-in-lost"),
            true,
        ),
        (
            format!("/api/audio/clips/{ALLOWED_GUILD_ID}/their-clip-in-lost"),
            false,
        ),
        (
            format!("/api/audio/clips/{ALLOWED_GUILD_ID}/both-voices-in-lost"),
            false,
        ),
    ] {
        let response = test::call_service(&app, get(uri.clone())).await;
        // Allowed requests get past authorization, to the audio that is not
        // on disk here.
        assert_eq!(
            response.status() != StatusCode::FORBIDDEN,
            allowed,
            "{uri}: {}",
            response.status()
        );
    }

    let clips: Vec<serde_json::Value> =
        test::call_and_read_body_json(&app, get(format!("/api/audio/clips/{ALLOWED_GUILD_ID}")))
            .await;
    let mut clips: Vec<&str> = clips
        .iter()
        .filter_map(|clip| clip["clip_id"].as_str())
        .collect();
    clips.sort_unstable();
    assert_eq!(clips, ["own-clip", "own-clip-in-lost"]);

    let stamps: Vec<serde_json::Value> =
        test::call_and_read_body_json(&app, get(format!("/api/stamps/{ALLOWED_GUILD_ID}"))).await;
    let notes: Vec<&str> = stamps
        .iter()
        .filter_map(|stamp| stamp["note"].as_str())
        .collect();
    assert_eq!(notes, ["on me"]);
    // The stamp is on the viewer's own session, so it links to it.
    assert_eq!(
        stamps[0]["recording_session_id"],
        json!(own_session.to_string())
    );

    // Clipping the part of their session from the allowed channel gets past
    // authorization; the part from the lost one, or their recording there,
    // does not.
    for (uri, range, allowed) in [
        (
            format!("/api/audio/sessions/{own_session}/clips"),
            (0.0, 1.0),
            true,
        ),
        (
            format!("/api/audio/sessions/{own_session}/clips"),
            (1.0, 2.0),
            false,
        ),
        (
            format!("/api/audio/clips/create/{ALLOWED_GUILD_ID}/{lost}/1970/1/own-alone"),
            (0.0, 1.0),
            false,
        ),
    ] {
        let request = test::TestRequest::post()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({"start": range.0, "end": range.1}))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(
            response.status() != StatusCode::FORBIDDEN,
            allowed,
            "{uri} {range:?}: {}",
            response.status()
        );
    }
    // Nor can it be a source of a new clip there.
    let request = test::TestRequest::post()
        .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}/compose"))
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .insert_header(("Idempotency-Key", "compose-own-clip-in-lost"))
        .set_json(json!({"master_volume_db": 0, "segments": [{
            "source": "clip", "source_id": "own-clip-in-lost", "source_in": 0, "source_out": 1,
            "timeline_start": 0, "track": 0,
            "effects": {"volume_db": 0, "pitch_cents": 0, "rate": 1,
                        "bass_db": 0, "mid_db": 0, "treble_db": 0}
        }]}))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "compose");
    Ok(())
}

/// Someone who left the guild keeps the recordings of their own voice, to
/// list and play, and reaches nothing else: not anyone else's recordings,
/// clips or stamps, not making clips, not the guild's settings.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_former_member_reaches_only_their_own_recordings(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let mut sessions = Vec::new();
    for speaker in [USER_ID, OTHER_USER_ID] {
        let session_id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state,
                 started_at, ended_at, end_reason, last_segment_index)
             VALUES ($1, $2, $3, $3, 'finalized', to_timestamp(1), to_timestamp(2), 'test', 0)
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
             VALUES ('former-' || $2, $1, $3, $2, 1970, 1, 1000, 2000, $4, 0)",
        )
        .bind(ALLOWED_GUILD_ID)
        .bind(speaker)
        .bind(ALLOWED_CHANNEL_ID)
        .bind(session_id)
        .execute(&pool)
        .await?;
        sessions.push(session_id);
    }
    let [own_session, their_session] = sessions[..] else {
        unreachable!("two sessions");
    };
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id,
             saved_file_name, start_time)
         VALUES ('former-own', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint], $3,
                 'former/own.ogg', 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO stamps
            (guild_id, channel_id, target_user_id, stamper_user_id, stamp_ts, note)
         VALUES ($1, $2, $3, $4, 1500, 'on me'), ($1, $2, $4, $3, 1500, 'on them')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(OTHER_USER_ID)
    .execute(&pool)
    .await?;
    support::leave_guild(&pool, ALLOWED_GUILD_ID, USER_ID).await?;
    assert_eq!(
        access(&pool, ALLOWED_GUILD_ID, Viewer::discord(USER_ID))
            .await?
            .membership,
        Membership::Former
    );

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_current_month_permission)
                    .service(get_live_stems)
                    .service(get_session_manifest)
                    .service(get_clips)
                    .service(get_clip)
                    .service(get_stamps)
                    .service(create_session_clip)
                    .service(get_voice_settings)
                    .service(get_recording_opt_out),
            ),
    )
    .await;
    let cookie = access_cookie_value()?;
    let get = |uri: String| {
        test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request()
    };

    let tree: serde_json::Value =
        test::call_and_read_body_json(&app, get(format!("/api/current/{ALLOWED_GUILD_ID}"))).await;
    let tree = tree.to_string();
    assert!(tree.contains(&format!("\"{own_session}\"")), "{tree}");
    assert!(!tree.contains(&format!("\"{their_session}\"")), "{tree}");
    let clips: Vec<serde_json::Value> =
        test::call_and_read_body_json(&app, get(format!("/api/audio/clips/{ALLOWED_GUILD_ID}")))
            .await;
    let clips: Vec<&str> = clips
        .iter()
        .filter_map(|clip| clip["clip_id"].as_str())
        .collect();
    // Not even the clip they made of someone else's voice.
    assert_eq!(clips, ["former-own"]);
    let stamps: Vec<serde_json::Value> =
        test::call_and_read_body_json(&app, get(format!("/api/stamps/{ALLOWED_GUILD_ID}"))).await;
    let notes: Vec<&str> = stamps
        .iter()
        .filter_map(|stamp| stamp["note"].as_str())
        .collect();
    assert_eq!(notes, ["on me"]);
    let live: Vec<String> = test::call_and_read_body_json(
        &app,
        get(format!("/api/current/{ALLOWED_GUILD_ID}/live-stems")),
    )
    .await;
    assert!(live.is_empty());

    for (uri, allowed) in [
        (format!("/api/audio/sessions/{own_session}/manifest"), true),
        (
            format!("/api/audio/sessions/{their_session}/manifest"),
            false,
        ),
        (
            format!("/api/audio/clips/{ALLOWED_GUILD_ID}/former-own"),
            true,
        ),
        (
            format!("/api/audio/clips/{ALLOWED_GUILD_ID}/own-clip"),
            false,
        ),
        (
            format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/voice-settings"),
            false,
        ),
        (
            format!("/api/users/current/guilds/{ALLOWED_GUILD_ID}/recording-opt-out"),
            false,
        ),
    ] {
        let response = test::call_service(&app, get(uri.clone())).await;
        assert_eq!(
            response.status() != StatusCode::FORBIDDEN,
            allowed,
            "{uri}: {}",
            response.status()
        );
    }
    let request = test::TestRequest::post()
        .uri(&format!("/api/audio/sessions/{own_session}/clips"))
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"start": 0.0, "end": 1.0}))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "clipping");
    Ok(())
}

/// During a speaker's erasure their session is theirs alone: listed and
/// playable to them, and to nobody else, the guild's owner and the maker of
/// a clip of it included; it makes no mixes or clips. A session the server
/// removed stays listed to its speaker, unplayable, and erasing then
/// undoing returns it to that.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn during_an_erasure_only_the_speaker_sees_the_session(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $3, 'finalized', to_timestamp(1), to_timestamp(2), 'test', 0)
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
         VALUES ('erasing', $1, $2, $3, 1970, 1, 1000, 2000, $4, 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;
    // The owner's clip of the speaker's voice.
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id,
             saved_file_name, start_time, recording_session_id)
         VALUES ('of-the-speaker', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint], $4,
                 'erasing/of-the-speaker.ogg', 0, $5)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(OTHER_USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(DeletionPolicy::default()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_current_month_permission)
                    .service(get_session_listing_entry)
                    .service(get_session_manifest)
                    .service(get_session_channel_mix)
                    .service(create_session_clip)
                    .service(get_clips)
                    .service(delete_recording)
                    .service(request_session_erasure)
                    .service(get_erasure)
                    .service(undo_erasure),
            ),
    )
    .await;
    let speaker = access_cookie_value()?;
    let owner = access_cookie_for(OTHER_USER_ID)?;
    let get = |uri: String, cookie: &str| {
        test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.to_owned()))
            .to_request()
    };
    let write = |request: test::TestRequest, uri: String, cookie: &str| {
        request
            .uri(&uri)
            .insert_header(("Cookie", cookie.to_owned()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request()
    };
    let erasure_uri =
        format!("/api/users/current/guilds/{ALLOWED_GUILD_ID}/recordings/{session_id}/erasure");
    let tree_uri = format!("/api/current/{ALLOWED_GUILD_ID}");
    let entry_uri = format!("/api/current/{ALLOWED_GUILD_ID}/sessions/{session_id}");
    let manifest_uri = format!("/api/audio/sessions/{session_id}/manifest");
    let clips_uri = format!("/api/audio/clips/{ALLOWED_GUILD_ID}");

    // Only the speaker may erase it.
    let refused = test::call_service(
        &app,
        write(test::TestRequest::post(), erasure_uri.clone(), &owner),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let response = test::call_service(
        &app,
        write(test::TestRequest::post(), erasure_uri.clone(), &speaker),
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let erasure: serde_json::Value = test::read_body_json(response).await;
    assert_eq!(erasure["state"], "grace");
    assert_eq!(erasure["recording_session_id"], session_id.to_string());
    let erasure_id = erasure["id"].as_str().expect("erasure id").to_owned();
    let status_uri = format!("/api/users/current/guilds/{ALLOWED_GUILD_ID}/erasures/{erasure_id}");

    // The speaker still lists and plays it, and sees how it is going.
    let tree: serde_json::Value =
        test::call_and_read_body_json(&app, get(tree_uri.clone(), &speaker)).await;
    let entry = tree_entry(&tree, session_id).expect("listed to the speaker");
    assert_eq!(entry["removal"]["erasure"]["id"], erasure_id.as_str());
    assert_eq!(entry["removal"]["erasure"]["state"], "grace");
    assert_eq!(entry["removal"]["playable"], true);
    let response = test::call_service(&app, get(manifest_uri.clone(), &speaker)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = test::call_service(&app, get(status_uri.clone(), &speaker)).await;
    assert_eq!(response.status(), StatusCode::OK);
    // But makes nothing more of it.
    let response = test::call_service(
        &app,
        get(
            format!("/api/audio/sessions/{session_id}/channel-mix"),
            &speaker,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND, "mix");
    let clip = test::TestRequest::post()
        .uri(&format!("/api/audio/sessions/{session_id}/clips"))
        .insert_header(("Cookie", speaker.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"start": 0.0, "end": 1.0}))
        .to_request();
    assert_eq!(
        test::call_service(&app, clip).await.status(),
        StatusCode::NOT_FOUND,
        "clipping"
    );

    // Nobody else sees a thing: not the owner, nor the clip they made.
    let tree: serde_json::Value =
        test::call_and_read_body_json(&app, get(tree_uri.clone(), &owner)).await;
    assert_eq!(tree_entry(&tree, session_id), None);
    let entry: serde_json::Value =
        test::call_and_read_body_json(&app, get(entry_uri.clone(), &owner)).await;
    assert_eq!(entry, serde_json::Value::Null);
    let response = test::call_service(&app, get(manifest_uri.clone(), &owner)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let clips: serde_json::Value =
        test::call_and_read_body_json(&app, get(clips_uri.clone(), &owner)).await;
    assert!(!clips.to_string().contains("of-the-speaker"), "{clips}");
    let response = test::call_service(&app, get(status_uri.clone(), &owner)).await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "the speaker's status"
    );

    // Undone, everyone sees it again.
    let response = test::call_service(
        &app,
        write(test::TestRequest::delete(), status_uri.clone(), &speaker),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let undone: serde_json::Value = test::read_body_json(response).await;
    assert_eq!(undone["state"], "cancelled");
    let tree: serde_json::Value =
        test::call_and_read_body_json(&app, get(tree_uri.clone(), &owner)).await;
    let entry = tree_entry(&tree, session_id).expect("listed again");
    assert_eq!(entry.get("removal"), None);
    let clips: serde_json::Value =
        test::call_and_read_body_json(&app, get(clips_uri.clone(), &owner)).await;
    assert!(clips.to_string().contains("of-the-speaker"), "{clips}");

    // Removed by the server: still listed to its speaker, not playable.
    let response = test::call_service(
        &app,
        write(
            test::TestRequest::delete(),
            format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/recordings/{session_id}"),
            &owner,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let removed_by_server = || async {
        let tree: serde_json::Value =
            test::call_and_read_body_json(&app, get(tree_uri.clone(), &speaker)).await;
        tree_entry(&tree, session_id).expect("listed to the speaker")["removal"].clone()
    };
    assert_eq!(removed_by_server().await, json!({ "playable": false }));
    let response = test::call_service(&app, get(manifest_uri.clone(), &speaker)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // Erased, it stays unplayable; undone, it is removed by the server again.
    let erasure: serde_json::Value = test::call_and_read_body_json(
        &app,
        write(test::TestRequest::post(), erasure_uri.clone(), &speaker),
    )
    .await;
    let removal = removed_by_server().await;
    assert_eq!(removal["erasure"]["state"], "grace");
    assert_eq!(removal["playable"], false);
    let response = test::call_service(&app, get(manifest_uri.clone(), &speaker)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = test::call_service(
        &app,
        write(
            test::TestRequest::delete(),
            format!(
                "/api/users/current/guilds/{ALLOWED_GUILD_ID}/erasures/{}",
                erasure["id"].as_str().expect("erasure id")
            ),
            &speaker,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(removed_by_server().await, json!({ "playable": false }));
    let tree: serde_json::Value =
        test::call_and_read_body_json(&app, get(tree_uri.clone(), &owner)).await;
    assert_eq!(tree_entry(&tree, session_id), None);

    // A former member may still erase what is theirs.
    support::leave_guild(&pool, ALLOWED_GUILD_ID, USER_ID).await?;
    let response = test::call_service(
        &app,
        write(test::TestRequest::post(), erasure_uri.clone(), &speaker),
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    Ok(())
}

/// A member who keeps their recordings private is heard by nobody else, the
/// owner included: their sessions, the clips and stamps of their voice leave
/// every other listing, and their sessions refuse to play. The owner, who may
/// delete recordings, sees the session redacted and can remove it; a role
/// preview shows nothing of it. Clips of unknown voices cannot ask, and stay.
/// The setting is the member's own, a former member's too.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_private_voice_is_heard_by_its_speaker_alone(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    const LISTENER_ID: i64 = 50;
    seed_authorization_data(&pool).await?;
    sqlx::query(
        "INSERT INTO user_guilds (id, user_id, name, icon, owner, permissions, features)
         VALUES ($1, $2, 'allowed guild', NULL, false, 0, ARRAY[]::text[])",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(LISTENER_ID)
    .execute(&pool)
    .await?;
    support::complete_rosters_from_user_guilds(&pool).await?;
    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $3, 'finalized', to_timestamp(1), to_timestamp(2), 'test', 0)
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
         VALUES ('private-voice', $1, $2, $3, 1970, 1, 1000, 2000, $4, 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id,
             saved_file_name, start_time, recording_session_id)
         VALUES ('of-the-speaker', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint], $4,
                 'private-voice/of-the-speaker.ogg', 0, $5),
                ('of-unknown-voices', $1, $2, ARRAY[$2::bigint], '{}', $4,
                 'unknown.ogg', 0, NULL)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(LISTENER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO stamps
            (guild_id, channel_id, target_user_id, stamper_user_id, stamp_ts,
             recording_session_id)
         VALUES ($1, $2, $3, $4, 1500, $5)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(LISTENER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;
    // Their voice, live right now.
    sqlx::query(
        "INSERT INTO bot_instances (instance_id, role, state) VALUES ('bot', 'active', 'active')",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO recorder_heartbeats (recorder_id, owner_instance_id, guild_id)
         VALUES ('recorder', 'bot', $1)",
    )
    .bind(ALLOWED_GUILD_ID)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts,
             recording_owner_instance_id, recorder_id)
         VALUES ('live-voice', $1, $2, $3, 2026, 5, 1000, 'bot', 'recorder')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .execute(&pool)
    .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(DeletionPolicy::default()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_current_month_permission)
                    .service(get_session_listing_entry)
                    .service(get_session_manifest)
                    .service(get_clips)
                    .service(get_stamps)
                    .service(get_live_stems)
                    .service(delete_recording)
                    .service(get_recording_privacy)
                    .service(put_recording_privacy),
            ),
    )
    .await;
    let speaker = access_cookie_value()?;
    let owner = access_cookie_for(OTHER_USER_ID)?;
    let listener = access_cookie_for(LISTENER_ID)?;
    let get = |uri: &str, cookie: &str| {
        test::TestRequest::get()
            .uri(uri)
            .insert_header(("Cookie", cookie.to_owned()))
            .to_request()
    };
    let privacy_uri = format!("/api/users/current/guilds/{ALLOWED_GUILD_ID}/recording-privacy");
    let set_private = |private: bool| {
        test::TestRequest::put()
            .uri(&privacy_uri)
            .insert_header(("Cookie", speaker.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({ "private": private }))
            .to_request()
    };
    let tree_uri = format!("/api/current/{ALLOWED_GUILD_ID}");
    let entry_uri = format!("/api/current/{ALLOWED_GUILD_ID}/sessions/{session_id}");
    let manifest_uri = format!("/api/audio/sessions/{session_id}/manifest");
    let clips_uri = format!("/api/audio/clips/{ALLOWED_GUILD_ID}");
    let stamps_uri = format!("/api/stamps/{ALLOWED_GUILD_ID}");
    let live_uri = format!("/api/current/{ALLOWED_GUILD_ID}/live-stems");
    // What a viewer finds: the session's tree entry, whether its manifest
    // plays, the clips listed, and how many stamps and live recordings.
    let finds = |cookie: String| {
        let app = &app;
        let (tree_uri, manifest_uri, clips_uri, stamps_uri, live_uri) =
            (&tree_uri, &manifest_uri, &clips_uri, &stamps_uri, &live_uri);
        async move {
            let tree: serde_json::Value =
                test::call_and_read_body_json(app, get(tree_uri, &cookie)).await;
            let plays = test::call_service(app, get(manifest_uri, &cookie))
                .await
                .status();
            let clips: serde_json::Value =
                test::call_and_read_body_json(app, get(clips_uri, &cookie)).await;
            let mut clips: Vec<String> = clips
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|clip| clip["clip_id"].as_str().map(str::to_owned))
                .collect();
            clips.sort();
            let stamps: serde_json::Value =
                test::call_and_read_body_json(app, get(stamps_uri, &cookie)).await;
            let live: Vec<String> =
                test::call_and_read_body_json(app, get(live_uri, &cookie)).await;
            (
                tree_entry(&tree, session_id),
                plays,
                clips,
                (stamps.as_array().map_or(0, Vec::len), live.len()),
            )
        }
    };
    let all_clips = vec![
        "of-the-speaker".to_owned(),
        "of-unknown-voices".to_owned(),
        "own-clip".to_owned(),
    ];

    // Shared by default: everyone who may listen there hears it.
    let initial: serde_json::Value =
        test::call_and_read_body_json(&app, get(&privacy_uri, &speaker)).await;
    assert_eq!(initial, json!({ "private": false }));
    let (entry, plays, clips, stamps) = finds(listener.clone()).await;
    assert!(
        entry.is_some_and(|entry| entry.get("redacted").is_none()),
        "listed in full"
    );
    assert_eq!(
        (plays, &clips, stamps),
        (StatusCode::OK, &all_clips, (1, 1))
    );

    // Private: a write, so it takes the CSRF token like every other one.
    let forged = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&privacy_uri)
            .insert_header(("Cookie", speaker.clone()))
            .set_json(json!({ "private": true }))
            .to_request(),
    )
    .await;
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    for _ in 0..2 {
        let stored: serde_json::Value =
            test::call_and_read_body_json(&app, set_private(true)).await;
        assert_eq!(stored, json!({ "private": true }));
    }
    let stored: serde_json::Value =
        test::call_and_read_body_json(&app, get(&privacy_uri, &speaker)).await;
    assert_eq!(stored, json!({ "private": true }));

    // Another member finds nothing of their voice; clips of unknown voices
    // and of others' stay.
    let others_clips = vec!["of-unknown-voices".to_owned(), "own-clip".to_owned()];
    let (entry, plays, clips, stamps) = finds(listener.clone()).await;
    assert_eq!(entry, None);
    assert_eq!(
        (plays, &clips, stamps),
        (StatusCode::FORBIDDEN, &others_clips, (0, 0))
    );
    let entry: serde_json::Value =
        test::call_and_read_body_json(&app, get(&entry_uri, &listener)).await;
    assert_eq!(entry, serde_json::Value::Null);

    // The owner hears it no more than anyone, but may delete recordings, so
    // sees who spoke, where and when.
    let (entry, plays, clips, stamps) = finds(owner.clone()).await;
    let entry = entry.expect("redacted for the owner");
    assert_eq!(entry["redacted"], true);
    assert_eq!(entry["user_id"], USER_ID.to_string());
    assert_eq!(
        (plays, &clips, stamps),
        (StatusCode::FORBIDDEN, &others_clips, (0, 0))
    );
    let single: serde_json::Value =
        test::call_and_read_body_json(&app, get(&entry_uri, &owner)).await;
    assert_eq!(tree_entry(&json!([single]), session_id), Some(entry));
    // A preview shows what the role could hear: none of it.
    let preview: serde_json::Value = test::call_and_read_body_json(
        &app,
        get(&format!("{tree_uri}?as_role={ALLOWED_GUILD_ID}"), &owner),
    )
    .await;
    assert_eq!(tree_entry(&preview, session_id), None);

    // The speaker hears all of it, as before.
    let (entry, plays, clips, stamps) = finds(speaker.clone()).await;
    assert!(
        entry.is_some_and(|entry| entry.get("redacted").is_none()),
        "listed in full"
    );
    assert_eq!(
        (plays, &clips, stamps),
        (StatusCode::OK, &all_clips, (1, 1))
    );

    // Shared again, everyone who may listen hears it again.
    let stored: serde_json::Value = test::call_and_read_body_json(&app, set_private(false)).await;
    assert_eq!(stored, json!({ "private": false }));
    let (entry, plays, clips, stamps) = finds(listener.clone()).await;
    assert!(entry.is_some());
    assert_eq!(
        (plays, &clips, stamps),
        (StatusCode::OK, &all_clips, (1, 1))
    );

    // The owner removes the redacted session, which is all it offers.
    test::call_and_read_body_json::<_, _, serde_json::Value>(&app, set_private(true)).await;
    let response = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/api/admin/guilds/{ALLOWED_GUILD_ID}/recordings/{session_id}"
            ))
            .insert_header(("Cookie", owner.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let (entry, ..) = finds(owner.clone()).await;
    assert_eq!(entry, None);

    // A former member keeps their setting in their hands; an outsider has
    // none to read or change.
    support::leave_guild(&pool, ALLOWED_GUILD_ID, USER_ID).await?;
    let stored: serde_json::Value = test::call_and_read_body_json(&app, set_private(false)).await;
    assert_eq!(stored, json!({ "private": false }));
    let foreign_uri = format!("/api/users/current/guilds/{FORBIDDEN_GUILD_ID}/recording-privacy");
    let response = test::call_service(&app, get(&foreign_uri, &speaker)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&foreign_uri)
            .insert_header(("Cookie", speaker.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({ "private": true }))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recording_private WHERE guild_id = $1")
            .bind(FORBIDDEN_GUILD_ID)
            .fetch_one(&pool)
            .await?;
    assert_eq!(rows, 0);
    Ok(())
}

/// Each voice in a clip may erase it, and only theirs; the clip, and every
/// clip made from it, is then theirs alone until the purge or an undo.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_speaker_erases_a_clip_of_their_voice(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id,
             saved_file_name, start_time, composition)
         VALUES ('their-voice', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint], $4,
                 'erasing/their-voice.ogg', 0, NULL),
                ('made-from-it', $1, $2, ARRAY[$2::bigint], ARRAY[$3::bigint, $4::bigint], $4,
                 'compositions/made-from-it.ogg', 0,
                 '{\"segments\":[{\"source_id\":\"their-voice\"}]}'::jsonb)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .bind(OTHER_USER_ID)
    .execute(&pool)
    .await?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_clips)
                    .service(get_clip)
                    .service(request_clip_erasure)
                    .service(undo_erasure),
            ),
    )
    .await;
    let speaker = access_cookie_value()?;
    let maker = access_cookie_for(OTHER_USER_ID)?;
    let listed = |cookie: String| {
        let app = &app;
        async move {
            let clips: Vec<serde_json::Value> = test::call_and_read_body_json(
                app,
                test::TestRequest::get()
                    .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}"))
                    .insert_header(("Cookie", cookie))
                    .to_request(),
            )
            .await;
            clips
                .into_iter()
                .filter(|clip| clip["clip_id"] != "own-clip")
                .map(|clip| {
                    (
                        clip["clip_id"].as_str().unwrap_or_default().to_owned(),
                        clip,
                    )
                })
                .collect::<HashMap<_, _>>()
        }
    };
    let erase = |clip_id: &str, cookie: &str| {
        test::TestRequest::post()
            .uri(&format!(
                "/api/users/current/guilds/{ALLOWED_GUILD_ID}/clips/{clip_id}/erasure"
            ))
            .insert_header(("Cookie", cookie.to_owned()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request()
    };
    assert_eq!(
        listed(speaker.clone()).await["their-voice"]["speaker_ids"],
        json!([USER_ID.to_string()])
    );

    // Not the maker's voice: they may delete it, not erase it.
    let response = test::call_service(&app, erase("their-voice", &maker)).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = test::call_service(&app, erase("their-voice", &speaker)).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let erasure: serde_json::Value = test::read_body_json(response).await;
    assert_eq!(erasure["clip_id"], "their-voice");

    let mine = listed(speaker.clone()).await;
    assert_eq!(mine["their-voice"]["erasure"]["state"], "grace");
    assert!(!mine.contains_key("made-from-it"));
    assert!(listed(maker.clone()).await.is_empty());
    // The speaker can still play it.
    let media = format!("{}erasing/their-voice.ogg", web_server::audio::clips_path());
    std::fs::create_dir_all(
        std::path::Path::new(&media)
            .parent()
            .expect("clip directory"),
    )?;
    std::fs::write(&media, b"clip")?;
    let mut statuses = Vec::new();
    for cookie in [&speaker, &maker] {
        let response = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}/their-voice"))
                .insert_header(("Cookie", cookie.clone()))
                .to_request(),
        )
        .await;
        statuses.push(response.status());
    }
    std::fs::remove_file(&media)?;
    assert_eq!(statuses, [StatusCode::OK, StatusCode::NOT_FOUND]);

    let response = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/api/users/current/guilds/{ALLOWED_GUILD_ID}/erasures/{}",
                erasure["id"].as_str().expect("erasure id")
            ))
            .insert_header(("Cookie", speaker.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let theirs = listed(maker).await;
    assert!(theirs.contains_key("their-voice") && theirs.contains_key("made-from-it"));
    assert_eq!(theirs["their-voice"].get("erasure"), None);
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn members_manage_only_their_own_recording_opt_out(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_recording_opt_out)
                    .service(put_recording_opt_out),
            ),
    )
    .await;
    let cookie = access_cookie_value()?;
    let uri = format!("/api/users/current/guilds/{ALLOWED_GUILD_ID}/recording-opt-out");

    // Recording is on by default.
    let initial: serde_json::Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request(),
    )
    .await;
    assert_eq!(initial, json!({"opted_out": false}));

    // A change is a write, so it needs the CSRF token like every other one.
    let forged = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .set_json(json!({"opted_out": true}))
            .to_request(),
    )
    .await;
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);

    // Setting the same value twice is harmless.
    for opted_out in [true, true, false] {
        let stored: serde_json::Value = test::call_and_read_body_json(
            &app,
            test::TestRequest::put()
                .uri(&uri)
                .insert_header(("Cookie", cookie.clone()))
                .insert_header(("X-CSRF-Token", CSRF))
                .set_json(json!({ "opted_out": opted_out }))
                .to_request(),
        )
        .await;
        assert_eq!(stored, json!({ "opted_out": opted_out }));
        let rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM recording_opt_outs WHERE guild_id = $1 AND user_id = $2",
        )
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .fetch_one(&pool)
        .await?;
        assert_eq!(rows, i64::from(opted_out));
    }

    // A server the user is not a member of is off limits either way.
    let foreign_uri = format!("/api/users/current/guilds/{FORBIDDEN_GUILD_ID}/recording-opt-out");
    let foreign_get = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&foreign_uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request(),
    )
    .await;
    assert_eq!(foreign_get.status(), StatusCode::FORBIDDEN);
    let foreign_put = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&foreign_uri)
            .insert_header(("Cookie", cookie))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({"opted_out": true}))
            .to_request(),
    )
    .await;
    assert_eq!(foreign_put.status(), StatusCode::FORBIDDEN);
    let foreign_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM recording_opt_outs WHERE guild_id = $1")
            .bind(FORBIDDEN_GUILD_ID)
            .fetch_one(&pool)
            .await?;
    assert_eq!(foreign_rows, 0);
    Ok(())
}
