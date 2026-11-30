use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use actix_web::{App, http::StatusCode, test, web};
use sakiot_proto::INTERNAL_SECRET_HEADER;
use sakiot_proto::fbi_agent::jam_response::JamResponseEnum;
use sakiot_proto::fbi_agent::jammer_server::{Jammer, JammerServer};
use sakiot_proto::fbi_agent::{JamData, JamResponse};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::RwLock;
use web_server::audio::{WaveformProgressContainer, create_session_clip};
use web_server::auth::AuthMiddleware;
use web_server::clip_editor::compose_clip;
use web_server::clips::{create_clip, get_clip, get_clips, play_clip};
use web_server::fbi_agent_registry::AgentGrpcRegistry;

use crate::common::*;

/// Stands in for the bot's Jammer service: answers with scripted responses in
/// order and records every request it receives, with the internal secret it
/// presented.
#[derive(Clone, Default)]
struct ScriptedBot {
    responses: Arc<Mutex<VecDeque<JamResponse>>>,
    requests: Arc<Mutex<Vec<JamData>>>,
    secrets: Arc<Mutex<Vec<Option<String>>>>,
}

#[tonic::async_trait]
impl Jammer for ScriptedBot {
    async fn jam_it(
        &self,
        request: tonic::Request<JamData>,
    ) -> Result<tonic::Response<JamResponse>, tonic::Status> {
        fn poisoned<T>(_: std::sync::PoisonError<T>) -> tonic::Status {
            tonic::Status::internal("scripted bot state poisoned")
        }
        let secret = request
            .metadata()
            .get(INTERNAL_SECRET_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        self.secrets.lock().map_err(poisoned)?.push(secret);
        self.requests
            .lock()
            .map_err(poisoned)?
            .push(request.into_inner());
        let response = self
            .responses
            .lock()
            .map_err(poisoned)?
            .pop_front()
            .ok_or_else(|| tonic::Status::internal("no scripted response left"))?;
        Ok(tonic::Response::new(response))
    }
}

/// Serves `bot` on an ephemeral loopback port and returns its gRPC address.
async fn serve_bot(bot: ScriptedBot) -> Result<String, Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(JammerServer::new(bot))
            .serve_with_incoming(tonic::transport::server::TcpIncoming::from(listener)),
    );
    Ok(address)
}

fn play_request(uri: &str) -> Result<test::TestRequest, Box<dyn std::error::Error>> {
    Ok(test::TestRequest::post()
        .uri(uri)
        .insert_header(("Cookie", access_cookie_value()?))
        .insert_header(("X-CSRF-Token", CSRF)))
}

/// The status, `Retry-After` header, and JSON body of a playback response.
async fn play_outcome(
    resp: actix_web::dev::ServiceResponse,
) -> (StatusCode, Option<String>, serde_json::Value) {
    let status = resp.status();
    let retry_after = resp
        .headers()
        .get(actix_web::http::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    (status, retry_after, test::read_body_json(resp).await)
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn clip_playback_reports_every_bot_outcome_through_the_contract(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let bot = ScriptedBot::default();
    let outcomes = [
        (JamResponseEnum::Ok, 0),
        (JamResponseEnum::NotPresent, 0),
        (JamResponseEnum::Cooldown, 12),
        (JamResponseEnum::NotAllowed, 0),
        (JamResponseEnum::Unknown, 0),
    ];
    bot.responses
        .lock()
        .unwrap()
        .extend(outcomes.map(|(resp, seconds)| JamResponse {
            resp: resp.into(),
            cooldown_remaining_seconds: seconds,
        }));
    let address = serve_bot(bot.clone()).await?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(AgentGrpcRegistry::new(
                &address,
                Some("registry-secret".into()),
            )))
            .service(web::scope("/api").wrap(AuthMiddleware).service(play_clip)),
    )
    .await;
    let uri = format!("/api/audio/clips/{ALLOWED_GUILD_ID}/own-clip/play");

    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "status": "queued" }));

    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["kind"], "bot_not_in_voice");

    let (status, retry_after, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["kind"], "jam_cooldown");
    assert_eq!(body["retry_after_seconds"], 12);
    assert_eq!(retry_after.as_deref(), Some("12"));

    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["kind"], "forbidden");
    assert_eq!(
        body["message"],
        "You may not play clips in the bot's voice channel."
    );

    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["kind"], "clip_playback_failed");

    let requests = bot.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), outcomes.len());
    for request in requests {
        assert_eq!(
            (
                request.clip_name.as_str(),
                request.guild_id,
                request.user_id
            ),
            ("own-clip", ALLOWED_GUILD_ID, USER_ID),
            "the bot receives the resolved clip id and the caller"
        );
    }
    assert_eq!(
        *bot.secrets.lock().unwrap(),
        vec![Some("registry-secret".to_owned()); outcomes.len()],
        "every call presents the configured internal secret"
    );
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn clip_playback_rejects_unplayable_requests_before_reaching_the_bot(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    let bot = ScriptedBot::default();
    let address = serve_bot(bot.clone()).await?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(AgentGrpcRegistry::new(&address, None)))
            .service(web::scope("/api").wrap(AuthMiddleware).service(play_clip)),
    )
    .await;

    // A clip name is not a clip id: playback never falls back to a name lookup.
    let uri = format!("/api/audio/clips/{ALLOWED_GUILD_ID}/no-such-clip/play");
    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["kind"], "clip_not_found");

    let uri = format!("/api/audio/clips/{FORBIDDEN_GUILD_ID}/forbidden-clip/play");
    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["kind"], "forbidden");

    assert!(
        bot.requests.lock().unwrap().is_empty(),
        "rejected requests must not reach the bot"
    );
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn clip_playback_reports_an_unreachable_bot(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    // Nothing listens on a port that was bound and immediately released.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(AgentGrpcRegistry::new(
                &format!("http://{closed}"),
                None,
            )))
            .service(web::scope("/api").wrap(AuthMiddleware).service(play_clip)),
    )
    .await;

    let uri = format!("/api/audio/clips/{ALLOWED_GUILD_ID}/own-clip/play");
    let (status, _, body) =
        play_outcome(test::call_service(&app, play_request(&uri)?.to_request()).await).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["kind"], "bot_unavailable");
    Ok(())
}

/// A clip needs only the channels its own audio came from. Here a session
/// went through a channel the viewer may listen in and then one they may
/// not: a clip cut from the first part is theirs to hear, while a clip
/// that reaches into the second part, or lies wholly in it, is not, even
/// though every clip of the session names its starting channel.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_clip_needs_only_the_channels_its_audio_came_from(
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
        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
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
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('first-part', $1, $2, $4, 1970, 1, 1000, 2000, $5, 0),
                ('second-part', $1, $3, $4, 1970, 1, 2000, 3000, $5, 1)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(denied_channel_id)
    .bind(OTHER_USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id,
             saved_file_name, start_time, recording_session_id)
         VALUES ('first-part-clip', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $4,
                 'channels-test/first.ogg', 0, $5),
                ('second-part-clip', $1, $2, ARRAY[$3::bigint], ARRAY[$4::bigint], $4,
                 'channels-test/second.ogg', 1, $5),
                ('both-parts-clip', $1, $2, ARRAY[$2::bigint, $3::bigint], ARRAY[$4::bigint], $4,
                 'channels-test/both.ogg', 0.5, $5)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(denied_channel_id)
    .bind(OTHER_USER_ID)
    .bind(session_id)
    .execute(&pool)
    .await?;

    let bot = ScriptedBot::default();
    bot.responses.lock().unwrap().push_back(JamResponse {
        resp: JamResponseEnum::Ok.into(),
        cooldown_remaining_seconds: 0,
    });
    let address = serve_bot(bot.clone()).await?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(
                web_server::media_archive::MediaArchive::disabled(),
            ))
            .app_data(web::Data::new(AgentGrpcRegistry::new(&address, None)))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_clips)
                    .service(get_clip)
                    .service(play_clip)
                    .service(compose_clip),
            ),
    )
    .await;
    let cookie = access_cookie_value()?;

    let request = test::TestRequest::get()
        .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}"))
        .insert_header(("Cookie", cookie.clone()))
        .to_request();
    let listed: Vec<serde_json::Value> = test::call_and_read_body_json(&app, request).await;
    let mut listed: Vec<&str> = listed
        .iter()
        .filter_map(|clip| clip["clip_id"].as_str())
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, ["first-part-clip", "own-clip"]);

    // Allowed: the request gets past authorization to the missing file.
    for (clip_id, expected) in [
        ("first-part-clip", StatusCode::NOT_FOUND),
        ("second-part-clip", StatusCode::FORBIDDEN),
        ("both-parts-clip", StatusCode::FORBIDDEN),
    ] {
        let request = test::TestRequest::get()
            .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}/{clip_id}"))
            .insert_header(("Cookie", cookie.clone()))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), expected, "get {clip_id}");
    }

    for (clip_id, expected) in [
        ("second-part-clip", StatusCode::FORBIDDEN),
        ("both-parts-clip", StatusCode::FORBIDDEN),
        ("first-part-clip", StatusCode::OK),
    ] {
        let uri = format!("/api/audio/clips/{ALLOWED_GUILD_ID}/{clip_id}/play");
        let response = test::call_service(&app, play_request(&uri)?.to_request()).await;
        assert_eq!(response.status(), expected, "play {clip_id}");
    }
    let played: Vec<String> = bot
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.clip_name.clone())
        .collect();
    assert_eq!(played, ["first-part-clip"]);

    // The clip editor takes a source on the same terms.
    for (clip_id, expected) in [
        ("first-part-clip", StatusCode::ACCEPTED),
        ("second-part-clip", StatusCode::FORBIDDEN),
        ("both-parts-clip", StatusCode::FORBIDDEN),
    ] {
        let request = test::TestRequest::post()
            .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}/compose"))
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .insert_header(("Idempotency-Key", format!("compose-{clip_id}")))
            .set_json(json!({"master_volume_db": 0, "segments": [{
                "source": "clip", "source_id": clip_id, "source_in": 0, "source_out": 1,
                "timeline_start": 0, "track": 0,
                "effects": {"volume_db": 0, "pitch_cents": 0, "rate": 1,
                            "bass_db": 0, "mid_db": 0, "treble_db": 0}
            }]}))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), expected, "compose from {clip_id}");
    }
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn clip_list_is_ordered_by_name_case_insensitively(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    // Inserted out of order, and with mixed case, so this fails if the endpoint
    // ever falls back to heap order. seed_authorization_data's own clip has a
    // null name, which must sort last.
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id, saved_file_name,
             start_time, name)
         VALUES
            ('clip-zeta', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $3, '2026/05/zeta.ogg', 0, 'zeta'),
            ('clip-alpha', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $3, '2026/05/alpha.ogg', 0, 'Alpha'),
            ('clip-beta', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $3, '2026/05/beta.ogg', 0, 'beta'),
            ('clip-alpha-two', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $3, '2026/05/alpha2.ogg', 0, 'alpha 2')",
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
            .service(web::scope("/api").wrap(AuthMiddleware).service(get_clips)),
    )
    .await;

    let req = test::TestRequest::get()
        .uri(&format!("/api/audio/clips/{ALLOWED_GUILD_ID}"))
        .insert_header(("Cookie", access_cookie_value()?))
        .to_request();
    let body: serde_json::Value = test::call_and_read_body_json(&app, req).await;
    let names: Vec<Option<&str>> = body
        .as_array()
        .expect("clip list is an array")
        .iter()
        .map(|clip| clip["name"].as_str())
        .collect();

    assert_eq!(
        names,
        vec![
            Some("Alpha"),
            Some("alpha 2"),
            Some("beta"),
            Some("zeta"),
            None
        ],
        "clips must come back in case-insensitive name order, unnamed last"
    );
    Ok(())
}

/// An unclippable range must be refused with 400 and must not leave a clip row
/// behind. These ranges are rejected before any media work, so the recording
/// need not exist on disk.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn create_clip_rejects_invalid_ranges_without_storing_a_clip(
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
            .app_data(web::Data::new(WaveformProgressContainer(RwLock::new(
                HashMap::new(),
            ))))
            .service(web::scope("/api").wrap(AuthMiddleware).service(create_clip)),
    )
    .await;
    let uri = format!(
        "/api/audio/clips/create/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/2026/5/p0-1-range-check"
    );
    let clips_before: i64 = sqlx::query_scalar("SELECT count(*) FROM clips")
        .fetch_one(&pool)
        .await?;

    for range in [
        json!({"start": -5.0, "end": 1.0}),
        json!({"start": 0.0, "end": 0.0}),
        json!({"start": 0.0, "end": 0.5}),
        json!({"start": 0.0, "end": 25.0}),
        json!({"start": 2.0, "end": 1.0}),
    ] {
        let request = test::TestRequest::post()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .insert_header(("Idempotency-Key", "clip-range-test"))
            .set_json(range.clone())
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{range}");
    }

    let clips_after: i64 = sqlx::query_scalar("SELECT count(*) FROM clips")
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        clips_before, clips_after,
        "rejected ranges must not insert clip rows"
    );
    Ok(())
}

/// Whether a media tool is installed. CI has no FFmpeg, so the tests that
/// need one skip rather than fail (same convention as the mix fixtures).
fn media_tool_available(tool: &str) -> bool {
    std::process::Command::new(tool)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Write a recording fixture where `create_clip` resolves recordings (the
/// `SAKIOT_DATA_DIR` roots) and return its path. Callers remove it afterwards.
fn recording_fixture_path(stem: &str) -> Result<String, Box<dyn std::error::Error>> {
    let roots = web_server::audio::recording_path();
    let dir = web_server::audio::util::get_file_path_root(
        &roots,
        &(
            ALLOWED_GUILD_ID,
            ALLOWED_CHANNEL_ID,
            2026,
            5,
            stem.to_string(),
        ),
    );
    std::fs::create_dir_all(&dir)?;
    Ok(format!("{dir}/{stem}.ogg"))
}

/// Generate a real Ogg of `seconds` length at the handler's recording path.
fn generated_recording_fixture(
    stem: &str,
    seconds: u32,
) -> Result<String, Box<dyn std::error::Error>> {
    let path = recording_fixture_path(stem)?;
    let generated = std::process::Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args([
            "-f",
            "lavfi",
            "-i",
            &format!("sine=frequency=440:duration={seconds}"),
        ])
        .args(["-c:a", "libopus"])
        .arg(&path)
        .status()?;
    assert!(generated.success(), "ffmpeg must generate the fixture");
    Ok(path)
}

async fn seed_recording_row(pool: &PgPool, stem: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO audio_files (file_name, guild_id, channel_id, user_id, year, month)
         VALUES ($1, $2, $3, $4, 2026, 5)",
    )
    .bind(stem)
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(USER_ID)
    .execute(pool)
    .await?;
    Ok(())
}

/// A range that starts inside a real recording but ends past its probed
/// duration must be refused after localization, and must not insert a row.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn create_clip_rejects_ranges_past_the_recording_duration(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !media_tool_available("ffmpeg") || !media_tool_available("ffprobe") {
        return Ok(());
    }
    seed_authorization_data(&pool).await?;
    let stem = "p0-1-duration-check";
    let source = generated_recording_fixture(stem, 2)?;
    seed_recording_row(&pool, stem).await?;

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
            .service(web::scope("/api").wrap(AuthMiddleware).service(create_clip)),
    )
    .await;
    let request = test::TestRequest::post()
        .uri(&format!(
            "/api/audio/clips/create/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/2026/5/{stem}"
        ))
        .insert_header(("Cookie", access_cookie_value()?))
        .insert_header(("X-CSRF-Token", CSRF))
        .insert_header(("Idempotency-Key", "clip-duration-test"))
        .set_json(json!({"start": 0.0, "end": 10.0}))
        .to_request();
    let response = test::call_service(&app, request).await;
    let status = response.status();
    std::fs::remove_file(&source)?;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a range past the recording end must be rejected"
    );
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM clips WHERE original_file_name = $1")
            .bind(stem)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 0, "an over-long range must not insert a clip row");
    Ok(())
}

/// A recording ffprobe cannot read is an upstream media failure: the request
/// itself was valid, so the handler must answer 502 and store nothing.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn create_clip_reports_bad_gateway_when_the_recording_cannot_be_probed(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !media_tool_available("ffprobe") {
        return Ok(());
    }
    seed_authorization_data(&pool).await?;
    let stem = "p0-1-unprobeable";
    let source = recording_fixture_path(stem)?;
    std::fs::write(&source, b"not an ogg stream")?;
    seed_recording_row(&pool, stem).await?;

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
            .service(web::scope("/api").wrap(AuthMiddleware).service(create_clip)),
    )
    .await;
    let request = test::TestRequest::post()
        .uri(&format!(
            "/api/audio/clips/create/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/2026/5/{stem}"
        ))
        .insert_header(("Cookie", access_cookie_value()?))
        .insert_header(("X-CSRF-Token", CSRF))
        .insert_header(("Idempotency-Key", "clip-probe-test"))
        .set_json(json!({"start": 0.0, "end": 1.0}))
        .to_request();
    let response = test::call_service(&app, request).await;
    let status = response.status();
    std::fs::remove_file(&source)?;

    assert_eq!(
        status,
        StatusCode::BAD_GATEWAY,
        "an unprobeable recording must be a bad gateway"
    );
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM clips WHERE original_file_name = $1")
            .bind(stem)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 0, "an unprobeable recording must not insert a row");
    Ok(())
}

/// The happy path still works after the new checks: a valid range inside the
/// recording produces a row whose length matches a non-empty file on disk.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn create_clip_stores_a_real_clip_for_a_valid_range(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !media_tool_available("ffmpeg") || !media_tool_available("ffprobe") {
        return Ok(());
    }
    seed_authorization_data(&pool).await?;
    let stem = "p0-1-valid-range";
    let source = generated_recording_fixture(stem, 2)?;
    seed_recording_row(&pool, stem).await?;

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
            .service(web::scope("/api").wrap(AuthMiddleware).service(create_clip)),
    )
    .await;
    let request = test::TestRequest::post()
        .uri(&format!(
            "/api/audio/clips/create/{ALLOWED_GUILD_ID}/{ALLOWED_CHANNEL_ID}/2026/5/{stem}"
        ))
        .insert_header(("Cookie", access_cookie_value()?))
        .insert_header(("X-CSRF-Token", CSRF))
        .insert_header(("Idempotency-Key", "clip-valid-test"))
        .set_json(json!({"start": 0.5, "end": 1.5, "name": "valid clip"}))
        .to_request();
    let response = test::call_service(&app, request).await;
    let status = response.status();
    let body: serde_json::Value = test::read_body_json(response).await;
    std::fs::remove_file(&source)?;
    assert_eq!(
        status,
        StatusCode::OK,
        "valid range must create a clip: {body}"
    );

    let clip_id = body["id"]
        .as_str()
        .expect("clip id in response")
        .to_string();
    let stored_length: f32 = sqlx::query_scalar("SELECT length FROM clips WHERE clip_id = $1")
        .bind(&clip_id)
        .fetch_one(&pool)
        .await?;
    assert!(
        (stored_length - 1.0).abs() < 0.01,
        "stored length {stored_length} must match the requested 1s"
    );

    let saved = body["file"].as_str().expect("saved file in response");
    let clip_path = format!("{}{saved}", web_server::audio::clips_path());
    let clip_size = std::fs::metadata(&clip_path)?.len();
    assert!(clip_size > 0, "a stored clip must have bytes on disk");
    // The stored length must describe the audio that is actually there, not
    // just the requested range.
    let probed = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(&clip_path)
        .output()?;
    let rendered: f64 = String::from_utf8_lossy(&probed.stdout)
        .trim()
        .parse()
        .expect("ffprobe must report the rendered clip duration");
    assert!(
        (rendered - 1.0).abs() < 0.1,
        "rendered clip is {rendered}s, expected the requested 1s"
    );
    std::fs::remove_file(&clip_path)?;
    Ok(())
}

/// A clip cut from a session records the channels of the recordings its
/// range covers, which is what hearing it then takes.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_session_clip_records_the_channels_its_range_covers(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !media_tool_available("ffmpeg") || !media_tool_available("ffprobe") {
        return Ok(());
    }
    seed_authorization_data(&pool).await?;
    let second_channel_id = ALLOWED_CHANNEL_ID + 1;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'second')",
    )
    .bind(second_channel_id)
    .bind(ALLOWED_GUILD_ID)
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
    .bind(second_channel_id)
    .fetch_one(&pool)
    .await?;
    let mut fixtures = Vec::new();
    for (index, channel_id) in [ALLOWED_CHANNEL_ID, second_channel_id]
        .into_iter()
        .enumerate()
    {
        let stem = format!("channels-test-part-{index}");
        let dir = web_server::audio::util::get_file_path_root(
            &web_server::audio::recording_path(),
            &(ALLOWED_GUILD_ID, channel_id, 1970, 1, stem.clone()),
        );
        std::fs::create_dir_all(&dir)?;
        let path = format!("{dir}/{stem}.ogg");
        let generated = std::process::Command::new("ffmpeg")
            .args(["-y", "-hide_banner", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"])
            .args(["-c:a", "libopus"])
            .arg(&path)
            .status()?;
        assert!(generated.success(), "ffmpeg must generate the fixture");
        fixtures.push(path);
        let start_ts = 1000 * (index as i64 + 1);
        sqlx::query(
            "INSERT INTO audio_files
                (file_name, guild_id, channel_id, user_id, year, month,
                 start_ts, end_ts, recording_session_id, segment_index)
             VALUES ($1, $2, $3, $4, 1970, 1, $5, $6, $7, $8)",
        )
        .bind(&stem)
        .bind(ALLOWED_GUILD_ID)
        .bind(channel_id)
        .bind(OTHER_USER_ID)
        .bind(start_ts)
        .bind(start_ts + 1000)
        .bind(session_id)
        .bind(index as i32)
        .execute(&pool)
        .await?;
    }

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
                    .service(create_session_clip),
            ),
    )
    .await;
    let mut created = Vec::new();
    let mut outcomes = Vec::new();
    for (start, end) in [(0.0, 1.0), (1.0, 2.0), (0.5, 1.5)] {
        let request = test::TestRequest::post()
            .uri(&format!("/api/audio/sessions/{session_id}/clips"))
            .insert_header(("Cookie", access_cookie_for(OTHER_USER_ID)?))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({"start": start, "end": end}))
            .to_request();
        let response = test::call_service(&app, request).await;
        let status = response.status();
        let body: serde_json::Value = test::read_body_json(response).await;
        assert_eq!(status, StatusCode::OK, "{start}..{end}: {body}");
        let clip_id = body["id"].as_str().expect("clip id").to_owned();
        let channels: Vec<i64> =
            sqlx::query_scalar("SELECT channel_ids FROM clips WHERE clip_id = $1")
                .bind(&clip_id)
                .fetch_one(&pool)
                .await?;
        outcomes.push(channels);
        created.push(format!(
            "{}{}",
            web_server::audio::clips_path(),
            body["file"].as_str().expect("saved file")
        ));
    }
    for path in fixtures.iter().chain(&created) {
        std::fs::remove_file(path)?;
    }
    assert_eq!(
        outcomes,
        [
            vec![ALLOWED_CHANNEL_ID],
            vec![second_channel_id],
            vec![ALLOWED_CHANNEL_ID, second_channel_id],
        ]
    );
    Ok(())
}
