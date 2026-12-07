use actix_web::{App, http::StatusCode, test, web};
use serde_json::json;
use sqlx::PgPool;
use web_server::admin::bot_log::get_bot_log;
use web_server::admin::cooldowns::{
    delete_user_override, get_guild_cooldown, list_user_overrides, set_guild_cooldown,
    set_user_override,
};
use web_server::admin::recording_policy::{get_recording_policy, put_recording_policy};
use web_server::admin::voice_settings::{
    delete_voice_settings, get_voice_settings, put_voice_settings,
};
use web_server::audio::{
    get_current_month_permission, get_live_stems, get_session_events, get_session_manifest,
};
use web_server::auth::AuthMiddleware;
use web_server::clips::get_clips;
use web_server::members::get_role_view;
use web_server::permissions::Permissions;
use web_server::recording_deletion::{DeletionPolicy, delete_recording, get_recording_deletion};
use web_server::stamps::get_stamps;

use crate::common::*;
use crate::support;

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn the_bot_log_names_who_it_can_for_managers_only(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    sqlx::query("UPDATE roles SET permission = $1 WHERE role_id = $2")
        .bind(BASE_VOICE_PERMISSIONS | (1_i64 << 5))
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO user_names (user_id, username) VALUES ($1, 'mod')")
        .bind(OTHER_USER_ID)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO bot_voice_log
            (guild_id, kind, channel_id, to_channel_id, actor_id, attribution, occurred_at)
         VALUES ($1, 'deafened', $3, NULL, $4, 'exact', now() - interval '3 minutes'),
                ($1, 'moved', $3, 999, $4, 'likely', now() - interval '2 minutes'),
                ($1, 'disconnected', $3, NULL, NULL, 'no_access', now() - interval '1 minute'),
                ($2, 'disconnected', $5, NULL, NULL, 'unknown', now())",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(FORBIDDEN_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(FORBIDDEN_CHANNEL_ID)
    .execute(&pool)
    .await?;
    let cookie = access_cookie_value()?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(web::scope("/api").wrap(AuthMiddleware).service(get_bot_log)),
    )
    .await;
    let uri = format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/bot-log");

    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", cookie.clone()))
        .to_request();
    let log: serde_json::Value = test::call_and_read_body_json(&app, request).await;
    let kinds: Vec<_> = log
        .as_array()
        .ok_or("the log is a list")?
        .iter()
        .map(|entry| entry["kind"].as_str())
        .collect();
    assert_eq!(
        kinds,
        [Some("disconnected"), Some("moved"), Some("deafened")],
        "newest first, and only this server's"
    );
    assert_eq!(log[0]["attribution"], "no_access");
    assert_eq!(log[0]["actor_name"], serde_json::Value::Null);
    assert_eq!(log[1]["attribution"], "likely");
    assert_eq!(log[1]["channel_name"], "allowed");
    assert_eq!(
        log[1]["to_channel_name"],
        serde_json::Value::Null,
        "a channel that's gone has no name"
    );
    assert_eq!(log[2]["actor_name"], "mod");
    assert_eq!(log[2]["actor_id"], OTHER_USER_ID.to_string());

    sqlx::query("UPDATE roles SET permission = $1 WHERE role_id = $2")
        .bind(BASE_VOICE_PERMISSIONS)
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", cookie))
        .to_request();
    assert_eq!(
        test::call_service(&app, request).await.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn voice_settings_require_manager_and_restore_default(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    // Keep an OAuth-era manager grant in the database. Authorization must use
    // the live role cache below, including after that role permission is revoked.
    sqlx::query("UPDATE user_guilds SET permissions = $1 WHERE id = $2 AND user_id = $3")
        .bind(1_i64 << 5)
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE roles SET permission = $1 WHERE role_id = $2")
        .bind(BASE_VOICE_PERMISSIONS | (1_i64 << 5))
        .bind(ALLOWED_GUILD_ID)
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
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_voice_settings)
                    .service(put_voice_settings)
                    .service(delete_voice_settings),
            ),
    )
    .await;
    let uri = format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/voice-settings");

    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", cookie.clone()))
        .to_request();
    let response: serde_json::Value = test::call_and_read_body_json(&app, request).await;
    assert_eq!(response["pending_cap_seconds"], 21_600);
    assert_eq!(response["is_default"], true);

    let request = test::TestRequest::put()
        .uri(&uri)
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"pending_cap_seconds": 59}))
        .to_request();
    assert_eq!(
        test::call_service(&app, request).await.status(),
        StatusCode::BAD_REQUEST
    );

    let request = test::TestRequest::put()
        .uri(&uri)
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"pending_cap_seconds": 120}))
        .to_request();
    let response: serde_json::Value = test::call_and_read_body_json(&app, request).await;
    assert_eq!(response["pending_cap_seconds"], 120);
    assert_eq!(response["is_default"], false);

    let request = test::TestRequest::delete()
        .uri(&uri)
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .to_request();
    let response: serde_json::Value = test::call_and_read_body_json(&app, request).await;
    assert_eq!(response["pending_cap_seconds"], 21_600);
    assert_eq!(response["is_default"], true);
    let overrides: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM guild_voice_settings WHERE guild_id = $1")
            .bind(ALLOWED_GUILD_ID)
            .fetch_one(&pool)
            .await?;
    assert_eq!(overrides, 0);

    sqlx::query("UPDATE roles SET permission = $1 WHERE role_id = $2")
        .bind(BASE_VOICE_PERMISSIONS)
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", cookie))
        .to_request();
    assert_eq!(
        test::call_service(&app, request).await.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn recording_policy_and_deletion_require_live_manager_permission(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    sqlx::query("UPDATE roles SET permission = $1 WHERE role_id = $2")
        .bind(BASE_VOICE_PERMISSIONS | (1_i64 << 5))
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    let session_id: i64 = sqlx::query_scalar("INSERT INTO recording_sessions (guild_id,user_id,starting_channel_id,state,started_at,ended_at) VALUES ($1,$2,$3,'finalized',now()-interval '2 days',now()-interval '1 day') RETURNING id")
        .bind(ALLOWED_GUILD_ID).bind(USER_ID).bind(ALLOWED_CHANNEL_ID).fetch_one(&pool).await?;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(DeletionPolicy::default()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_recording_policy)
                    .service(put_recording_policy)
                    .service(delete_recording)
                    .service(get_recording_deletion),
            ),
    )
    .await;
    let cookie = access_cookie_value()?;
    let policy_uri = format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/recording-policy");
    let default: serde_json::Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::get()
            .uri(&policy_uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request(),
    )
    .await;
    assert_eq!(default["is_default"], true);
    assert_eq!(default["notice_delivery"], "dm");
    assert!(
        default["channels"]
            .as_array()
            .is_some_and(|channels| !channels.is_empty())
    );
    let invalid = test::TestRequest::put()
        .uri(&policy_uri)
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"excluded_channel_ids":["1","1"]}))
        .to_request();
    let invalid = test::call_service(&app, invalid).await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let invalid: serde_json::Value = test::read_body_json(invalid).await;
    assert_eq!(invalid["code"], 400);
    assert_eq!(invalid["kind"], "invalid_request");

    // Middleware rejections follow the same body contract.
    let anonymous =
        test::call_service(&app, test::TestRequest::get().uri(&policy_uri).to_request()).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let anonymous: serde_json::Value = test::read_body_json(anonymous).await;
    assert_eq!(
        (anonymous["code"].clone(), anonymous["kind"].clone()),
        (json!(401), json!("unauthorized"))
    );
    let forged = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&policy_uri)
            .insert_header(("Cookie", cookie.clone()))
            .set_json(json!({"excluded_channel_ids":[]}))
            .to_request(),
    )
    .await;
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    let forged: serde_json::Value = test::read_body_json(forged).await;
    assert_eq!(forged["kind"], "csrf_rejected");

    let channel_notice: serde_json::Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::put()
            .uri(&policy_uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({"excluded_channel_ids":[],"notice_delivery":"channel"}))
            .to_request(),
    )
    .await;
    assert_eq!(channel_notice["notice_delivery"], "channel");
    // A client that doesn't send the route leaves the guild's choice alone.
    let kept: serde_json::Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::put()
            .uri(&policy_uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({"excluded_channel_ids":[]}))
            .to_request(),
    )
    .await;
    assert_eq!(kept["notice_delivery"], "channel");

    let updated: serde_json::Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::put()
            .uri(&policy_uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .set_json(json!({"excluded_channel_ids":[ALLOWED_CHANNEL_ID.to_string()]}))
            .to_request(),
    )
    .await;
    assert_eq!(
        updated["excluded_channel_ids"][0],
        ALLOWED_CHANNEL_ID.to_string()
    );
    // Retention is the operators': a manager's request cannot set it.
    let limits: i64 = sqlx::query_scalar("SELECT count(*) FROM guild_limits WHERE guild_id=$1")
        .bind(ALLOWED_GUILD_ID)
        .fetch_one(&pool)
        .await?;
    assert_eq!(limits, 0);

    let deletion_uri = format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/recordings/{session_id}");
    let forbidden_permanent = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!("{deletion_uri}?mode=permanent"))
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request(),
    )
    .await;
    assert_eq!(forbidden_permanent.status(), StatusCode::FORBIDDEN);
    let forbidden_permanent: serde_json::Value = test::read_body_json(forbidden_permanent).await;
    assert_eq!(forbidden_permanent["kind"], "forbidden");
    let accepted = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&deletion_uri)
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request(),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let job: serde_json::Value = test::read_body_json(accepted).await;
    assert_eq!(job["recording_session_id"], session_id.to_string());
    let status_uri = job["status_url"].as_str().expect("status url");
    let status: serde_json::Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::get()
            .uri(status_uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request(),
    )
    .await;
    assert_eq!(status["state"], "soft_deleted");
    assert_eq!(status["mode"], "soft");
    let hidden: bool = sqlx::query_scalar(
        "SELECT deletion_requested_at IS NOT NULL FROM recording_sessions WHERE id=$1",
    )
    .bind(session_id)
    .fetch_one(&pool)
    .await?;
    assert!(hidden);
    let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM recording_sessions WHERE id=$1")
        .bind(session_id)
        .fetch_one(&pool)
        .await?;
    assert!(retained > 0);

    let enabled_app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .app_data(web::Data::new(DeletionPolicy {
                allow_permanent: true,
            }))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(delete_recording),
            ),
    )
    .await;
    let explicit: serde_json::Value = test::call_and_read_body_json(
        &enabled_app,
        test::TestRequest::delete()
            .uri(&format!("{deletion_uri}?mode=permanent"))
            .insert_header(("Cookie", cookie.clone()))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request(),
    )
    .await;
    assert_eq!(explicit["id"], job["id"]);
    assert_eq!(explicit["state"], "queued");
    assert_eq!(explicit["mode"], "permanent");

    sqlx::query("UPDATE roles SET permission = $1 WHERE role_id = $2")
        .bind(BASE_VOICE_PERMISSIONS)
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    for uri in [&policy_uri, status_uri] {
        let response = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(uri)
                .insert_header(("Cookie", cookie.clone()))
                .to_request(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&deletion_uri)
            .insert_header(("Cookie", cookie))
            .insert_header(("X-CSRF-Token", CSRF))
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    Ok(())
}

/// `@everyone` may only apply to members. A stranger outside the roster
/// must not inherit the guild's `@everyone` permissions — not even when those
/// include ADMINISTRATOR — while both owner paths keep full access.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn admin_endpoints_deny_everyone_permissions_to_non_members(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    // The most generous possible @everyone: membership alone decides access.
    sqlx::query("UPDATE roles SET permission = $1 WHERE guild_id = $2 AND role_id = $2")
        .bind(Permissions::all().bits())
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_guild_cooldown)
                    .service(set_guild_cooldown),
            ),
    )
    .await;
    let uri = format!("/api/admin/guilds/{ALLOWED_GUILD_ID}/cooldown");

    // Not in the roster: denied on both read and write.
    let stranger = access_cookie_for(USER_ID + 1000)?;
    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", stranger.clone()))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a non-member must not read admin cooldown settings"
    );

    let request = test::TestRequest::put()
        .uri(&uri)
        .insert_header(("Cookie", stranger))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"cooldown_seconds": 30}))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a non-member must not write admin cooldown settings"
    );
    let stored: Option<i32> =
        sqlx::query_scalar("SELECT cooldown_seconds FROM guild_jam_cooldowns WHERE guild_id = $1")
            .bind(ALLOWED_GUILD_ID)
            .fetch_optional(&pool)
            .await?;
    assert!(
        stored.is_none(),
        "a denied write must not change the cooldown"
    );

    // Member without personal roles: @everyone applies, so the write succeeds.
    let request = test::TestRequest::put()
        .uri(&uri)
        .insert_header(("Cookie", access_cookie_value()?))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"cooldown_seconds": 30}))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(
        response.status(),
        StatusCode::NO_CONTENT,
        "a member holding @everyone's bits must still be allowed"
    );

    // Live owner (`guilds.owner_id`) with no membership row: allowed.
    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", access_cookie_for(OTHER_USER_ID)?))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the live guild owner keeps access"
    );

    // Seeded owner flag on an existing membership row: allowed. Clear
    // @everyone first, or this member would pass on those bits alone and the
    // assertion would not exercise the owner flag at all.
    sqlx::query("UPDATE roles SET permission = 0 WHERE guild_id = $1 AND role_id = $1")
        .bind(ALLOWED_GUILD_ID)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE user_guilds SET owner = true WHERE id = $1 AND user_id = $2")
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .execute(&pool)
        .await?;
    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", access_cookie_value()?))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a Discord login's snapshot owner flag grants nothing"
    );
    let request = test::TestRequest::get()
        .uri(&uri)
        .insert_header(("Cookie", dev_access_cookie_for(USER_ID)?))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a dev login keeps the seeded owner grant"
    );
    Ok(())
}

/// Discord snowflakes exceed 2^53, so an override id must travel as a decimal
/// string: as a JSON number the browser rounds it and the delete request would
/// target a different user. It must round-trip through list and DELETE exactly.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn cooldown_overrides_keep_int64_user_ids_exact(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_authorization_data(&pool).await?;
    const SNOWFLAKE: i64 = 9_007_199_254_740_993; // 2^53 + 1
    sqlx::query("UPDATE guilds SET owner_id = $2 WHERE id = $1")
        .bind(ALLOWED_GUILD_ID)
        .bind(USER_ID)
        .execute(&pool)
        .await?;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(list_user_overrides)
                    .service(set_user_override)
                    .service(delete_user_override),
            ),
    )
    .await;
    let cookie = access_cookie_value()?;

    let request = test::TestRequest::put()
        .uri(&format!(
            "/api/admin/guilds/{ALLOWED_GUILD_ID}/cooldown/overrides/{SNOWFLAKE}"
        ))
        .insert_header(("Cookie", cookie.clone()))
        .insert_header(("X-CSRF-Token", CSRF))
        .set_json(json!({"cooldown_seconds": 45}))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let request = test::TestRequest::get()
        .uri(&format!(
            "/api/admin/guilds/{ALLOWED_GUILD_ID}/cooldown/overrides"
        ))
        .insert_header(("Cookie", cookie.clone()))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(response).await;
    let entry = body
        .as_array()
        .expect("override list is an array")
        .first()
        .expect("the override must be listed");
    assert_eq!(
        entry["user_id"],
        json!("9007199254740993"),
        "the id must be a decimal string, not a rounded JSON number"
    );
    assert_eq!(entry["cooldown_seconds"], json!(45));

    let request = test::TestRequest::delete()
        .uri(&format!(
            "/api/admin/guilds/{ALLOWED_GUILD_ID}/cooldown/overrides/{SNOWFLAKE}"
        ))
        .insert_header(("Cookie", cookie))
        .insert_header(("X-CSRF-Token", CSRF))
        .to_request();
    let response = test::call_service(&app, request).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM user_jam_cooldown_overrides WHERE guild_id = $1")
            .bind(ALLOWED_GUILD_ID)
            .fetch_one(&pool)
            .await?;
    assert_eq!(remaining, 0, "the string id must delete the exact row");
    Ok(())
}

// ---- role preview is clipped to the manager's own channels ----

const PRIVATE_CHANNEL_ID: i64 = ALLOWED_CHANNEL_ID + 50;
pub(crate) const INSIDER_ROLE_ID: i64 = 1101;
const MANAGER_ROLE_ID: i64 = 1102;
const ADMIN_ROLE_ID: i64 = 1103;
pub(crate) const MANAGER_ID: i64 = 30;
pub(crate) const ADMIN_ID: i64 = 40;
const MANAGE_GUILD_PERMISSION: i64 = 1 << 5;
const ADMINISTRATOR_PERMISSION: i64 = 1 << 3;

/// Guild 1 gains a private channel P that `@everyone` cannot view and the
/// Insiders role can. A MANAGE_GUILD-only manager cannot view P; an
/// Administrator can. P and the public channel each hold a finalized session,
/// a live stem, a clip and a stamp, and one more session moves from the
/// public channel into P.
pub(crate) async fn seed_role_preview_data(pool: &PgPool) -> Result<(), sqlx::Error> {
    seed_authorization_data(pool).await?;
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 2, 'private')",
    )
    .bind(PRIVATE_CHANNEL_ID)
    .bind(ALLOWED_GUILD_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO roles (guild_id, role_id, permission, name)
         VALUES ($1, $2, 0, 'Insiders'), ($1, $3, $4, 'Managers'), ($1, $5, $6, 'Admins')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(INSIDER_ROLE_ID)
    .bind(MANAGER_ROLE_ID)
    .bind(MANAGE_GUILD_PERMISSION)
    .bind(ADMIN_ROLE_ID)
    .bind(ADMINISTRATOR_PERMISSION)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $2, 'role', 0, $3), ($1, $4, 'role', $3, 0)",
    )
    .bind(PRIVATE_CHANNEL_ID)
    .bind(ALLOWED_GUILD_ID)
    .bind(VIEW_CHANNEL_PERMISSION)
    .bind(INSIDER_ROLE_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO user_guilds (id, user_id, name, icon, owner, permissions, features)
         VALUES ($1, $2, 'allowed guild', NULL, false, 0, ARRAY[]::text[]),
                ($1, $3, 'allowed guild', NULL, false, 0, ARRAY[]::text[])",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(MANAGER_ID)
    .bind(ADMIN_ID)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2), ($3, $4)")
        .bind(MANAGER_ID)
        .bind(MANAGER_ROLE_ID)
        .bind(ADMIN_ID)
        .bind(ADMIN_ROLE_ID)
        .execute(pool)
        .await?;

    // Finalized sessions: one per channel, plus one that moves from the
    // public channel into P.
    for (index, start, fragment, started_at_s) in [
        (0, ALLOWED_CHANNEL_ID, ALLOWED_CHANNEL_ID, 1.0),
        (1, PRIVATE_CHANNEL_ID, PRIVATE_CHANNEL_ID, 11.0),
        (2, ALLOWED_CHANNEL_ID, PRIVATE_CHANNEL_ID, 21.0),
    ] {
        let started_at_ms = (index * 10 + 1) * 1000;
        let session_id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state,
                 started_at, ended_at, end_reason, last_segment_index)
             VALUES ($1, $2, $3, $4, 'finalized',
                     to_timestamp($5), to_timestamp($5 + 2), 'test', 1)
             RETURNING id",
        )
        .bind(ALLOWED_GUILD_ID)
        .bind(OTHER_USER_ID)
        .bind(start)
        .bind(fragment)
        .bind(started_at_s)
        .fetch_one(pool)
        .await?;
        for (segment, channel) in [(0, start), (1, fragment)] {
            sqlx::query(
                "INSERT INTO audio_files
                    (file_name, guild_id, channel_id, user_id, year, month,
                     start_ts, end_ts, recording_session_id, segment_index)
                 VALUES ($1, $2, $3, $4, 1970, 1, $5, $5 + 1000, $6, $7)",
            )
            .bind(format!("session-{index}-{segment}"))
            .bind(ALLOWED_GUILD_ID)
            .bind(channel)
            .bind(OTHER_USER_ID)
            .bind(started_at_ms + i64::from(segment) * 1000)
            .bind(session_id)
            .bind(segment)
            .execute(pool)
            .await?;
        }
    }

    sqlx::query(
        "INSERT INTO bot_instances (instance_id, role, state)
         VALUES ('preview-bot', 'active', 'active')",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO recorder_heartbeats (recorder_id, owner_instance_id, guild_id)
         VALUES ('preview-recorder', 'preview-bot', $1)",
    )
    .bind(ALLOWED_GUILD_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "WITH public_session AS (
            INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state, started_at)
            VALUES ($1, $4, $2, $2, 'active', to_timestamp(1))
            RETURNING id
         ), private_session AS (
            INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state, started_at)
            VALUES ($1, $4, $3, $3, 'active', to_timestamp(1))
            RETURNING id
         )
         INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts,
             recording_owner_instance_id, recorder_id, recording_session_id, segment_index)
         SELECT 'live-public', $1, $2, $4, 2026, 5, 1000, 'preview-bot', 'preview-recorder',
                id, 0
           FROM public_session
         UNION ALL
         SELECT 'live-private', $1, $3, $4, 2026, 5, 1000, 'preview-bot', 'preview-recorder',
                id, 0
           FROM private_session",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(PRIVATE_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO clips
            (clip_id, guild_id, channel_id, channel_ids, speaker_ids, user_id, saved_file_name,
             start_time)
         VALUES ('public-clip', $1, $2, ARRAY[$2::bigint], ARRAY[$4::bigint], $4,
                 '2026/05/public.ogg', 0),
                ('private-clip', $1, $3, ARRAY[$3::bigint], ARRAY[$4::bigint], $4,
                 '2026/05/private.ogg', 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(PRIVATE_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO stamps (guild_id, channel_id, target_user_id, stamper_user_id, stamp_ts, note)
         VALUES ($1, $2, $4, $4, 1000, 'public-stamp'),
                ($1, $3, $4, $4, 1000, 'private-stamp')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(ALLOWED_CHANNEL_ID)
    .bind(PRIVATE_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .execute(pool)
    .await?;
    support::complete_rosters_from_user_guilds(pool).await?;
    Ok(())
}

/// What one viewer's role preview of Insiders exposes on every `as_role` path.
#[derive(Debug, PartialEq)]
struct PreviewExposure {
    /// (file, channel journey, access annotation) per listed recording.
    sessions: Vec<(String, Vec<String>, String)>,
    live_stems: Vec<String>,
    clips: Vec<String>,
    stamps: Vec<String>,
    role_view_channels: Vec<String>,
}

async fn preview_exposure(
    pool: &PgPool,
    viewer: i64,
) -> Result<PreviewExposure, Box<dyn std::error::Error>> {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_live_stems)
                    .service(get_current_month_permission)
                    .service(get_clips)
                    .service(get_stamps)
                    .service(get_role_view),
            ),
    )
    .await;
    let cookie = access_cookie_for(viewer)?;
    let get = async |uri: String| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let request = test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        Ok(test::read_body_json(response).await)
    };
    let as_role = format!("as_role={INSIDER_ROLE_ID}");

    let tree = get(format!("/api/current/{ALLOWED_GUILD_ID}?{as_role}")).await?;
    let mut sessions = Vec::new();
    for channel in tree.as_array().into_iter().flatten() {
        for dir in channel["dirs"].as_array().into_iter().flatten() {
            for files in dir["months"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                for file in files.as_array().into_iter().flatten() {
                    let journey = file["channel_journey"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect();
                    sessions.push((
                        file["file"].as_str().unwrap_or_default().to_string(),
                        journey,
                        file["access"].as_str().unwrap_or_default().to_string(),
                    ));
                }
            }
        }
    }
    sessions.sort();

    let strings = |value: serde_json::Value, field: Option<&str>| -> Vec<String> {
        let mut out: Vec<String> = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| match field {
                Some(field) => item[field].as_str().map(str::to_string),
                None => item.as_str().map(str::to_string),
            })
            .collect();
        out.sort();
        out
    };
    let live_stems = strings(
        get(format!(
            "/api/current/{ALLOWED_GUILD_ID}/live-stems?{as_role}"
        ))
        .await?,
        None,
    );
    let clips = strings(
        get(format!("/api/audio/clips/{ALLOWED_GUILD_ID}?{as_role}")).await?,
        Some("clip_id"),
    );
    let stamps = strings(
        get(format!("/api/stamps/{ALLOWED_GUILD_ID}?{as_role}")).await?,
        Some("note"),
    );
    let role_view = get(format!(
        "/api/admin/guilds/{ALLOWED_GUILD_ID}/roles/{INSIDER_ROLE_ID}/channels"
    ))
    .await?;
    let role_view_channels = strings(role_view["channels"].clone(), Some("channel_id"));

    Ok(PreviewExposure {
        sessions,
        live_stems,
        clips,
        stamps,
        role_view_channels,
    })
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn role_preview_never_shows_channels_the_manager_cannot_view(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_role_preview_data(&pool).await?;
    let public = ALLOWED_CHANNEL_ID.to_string();
    let private = PRIVATE_CHANNEL_ID.to_string();
    let strings = |items: &[&str]| -> Vec<String> { items.iter().map(|s| s.to_string()).collect() };
    let listed = |file: &str, journey: &[&String]| {
        (
            file.to_string(),
            journey.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            "can-listen".to_string(),
        )
    };

    // The MANAGE_GUILD-only manager cannot view P, so nothing from P reaches
    // them, including the session that moved from the public channel into P.
    // (`own-clip` is the seed's public clip.)
    assert_eq!(
        preview_exposure(&pool, MANAGER_ID).await?,
        PreviewExposure {
            sessions: vec![
                listed("live-public.ogg", &[&public]),
                listed("session-0-0.ogg", &[&public]),
            ],
            live_stems: strings(&["live-public"]),
            clips: strings(&["own-clip", "public-clip"]),
            stamps: strings(&["public-stamp"]),
            role_view_channels: vec![public.clone()],
        }
    );

    // An Administrator views every channel, so their preview is unclipped.
    assert_eq!(
        preview_exposure(&pool, ADMIN_ID).await?,
        PreviewExposure {
            sessions: vec![
                listed("live-private.ogg", &[&private]),
                listed("live-public.ogg", &[&public]),
                listed("session-0-0.ogg", &[&public]),
                listed("session-1-0.ogg", &[&private]),
                listed("session-2-0.ogg", &[&public, &private]),
            ],
            live_stems: strings(&["live-private", "live-public"]),
            clips: strings(&["own-clip", "private-clip", "public-clip"]),
            stamps: strings(&["private-stamp", "public-stamp"]),
            role_view_channels: vec![public, private],
        }
    );
    Ok(())
}

// ---- stage channels follow the same visibility as voice channels ----

const STAGE_CHANNEL_ID: i64 = 300;
const STAGE_MUTED_ROLE_ID: i64 = 1201;
const ROLE_DENIED_ID: i64 = 31;
const MEMBER_DENIED_ID: i64 = 32;

/// Guild 1 gains a stage channel (type 13) holding a finalized session with
/// one fragment and a live stem. `@everyone` can view and join it; one member
/// loses CONNECT through a role overwrite and another loses VIEW_CHANNEL
/// through a member overwrite. The guild owner gets a membership row.
async fn seed_stage_channel_data(pool: &PgPool) -> Result<i64, sqlx::Error> {
    seed_authorization_data(pool).await?;
    // No `channel_type` row: that foreign key was dropped so unknown channel
    // types can be cached.
    sqlx::query(
        "INSERT INTO channels (channel_id, guild_id, type, name)
         VALUES ($1, $2, 13, 'stage')",
    )
    .bind(STAGE_CHANNEL_ID)
    .bind(ALLOWED_GUILD_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO roles (guild_id, role_id, permission, name)
         VALUES ($1, $2, 0, 'Stage muted')",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(STAGE_MUTED_ROLE_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO channel_permissions (channel_id, target_id, kind, allow, deny)
         VALUES ($1, $2, 'role', 0, $3), ($1, $4, 'user', 0, $5)",
    )
    .bind(STAGE_CHANNEL_ID)
    .bind(STAGE_MUTED_ROLE_ID)
    .bind(CONNECT_PERMISSION)
    .bind(MEMBER_DENIED_ID)
    .bind(VIEW_CHANNEL_PERMISSION)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO user_guilds (id, user_id, name, icon, owner, permissions, features)
         SELECT $1, user_id, 'allowed guild', NULL, false, 0, ARRAY[]::text[]
           FROM unnest($2::bigint[]) AS user_id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(vec![OTHER_USER_ID, ROLE_DENIED_ID, MEMBER_DENIED_ID])
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(ROLE_DENIED_ID)
        .bind(STAGE_MUTED_ROLE_ID)
        .execute(pool)
        .await?;

    let session_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO recording_sessions
            (guild_id, user_id, starting_channel_id, current_channel_id, state,
             started_at, ended_at, end_reason, last_segment_index)
         VALUES ($1, $2, $3, $3, 'finalized',
                 to_timestamp(1), to_timestamp(3), 'test', 0)
         RETURNING id",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(OTHER_USER_ID)
    .bind(STAGE_CHANNEL_ID)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month,
             start_ts, end_ts, recording_session_id, segment_index)
         VALUES ('stage-fragment', $1, $2, $3, 1970, 1, 1000, 3000, $4, 0)",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(STAGE_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .bind(session_id)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO bot_instances (instance_id, role, state)
         VALUES ('stage-bot', 'active', 'active')",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO recorder_heartbeats (recorder_id, owner_instance_id, guild_id)
         VALUES ('stage-recorder', 'stage-bot', $1)",
    )
    .bind(ALLOWED_GUILD_ID)
    .execute(pool)
    .await?;
    sqlx::query(
        "WITH session AS (
            INSERT INTO recording_sessions
                (guild_id, user_id, starting_channel_id, current_channel_id, state, started_at)
            VALUES ($1, $3, $2, $2, 'active', to_timestamp(5))
            RETURNING id
         )
         INSERT INTO audio_files
            (file_name, guild_id, channel_id, user_id, year, month, start_ts,
             recording_owner_instance_id, recorder_id, recording_session_id, segment_index)
         SELECT 'stage-live', $1, $2, $3, 2026, 5, 5000, 'stage-bot', 'stage-recorder', id, 0
           FROM session",
    )
    .bind(ALLOWED_GUILD_ID)
    .bind(STAGE_CHANNEL_ID)
    .bind(OTHER_USER_ID)
    .execute(pool)
    .await?;
    support::complete_rosters_from_user_guilds(pool).await?;
    Ok(session_id)
}

/// What one viewer can reach of the stage channel's recordings.
#[derive(Debug, PartialEq)]
struct StageExposure {
    /// (file, access annotation) per recording in the stage channel's tree.
    listed: Vec<(String, Option<String>)>,
    live_stems: Vec<String>,
    manifest: StatusCode,
    events: StatusCode,
}

async fn stage_exposure(
    pool: &PgPool,
    session_id: i64,
    viewer: i64,
    as_role: Option<i64>,
) -> Result<StageExposure, Box<dyn std::error::Error>> {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(access_keys()))
            .service(
                web::scope("/api")
                    .wrap(AuthMiddleware)
                    .service(get_current_month_permission)
                    .service(get_live_stems)
                    .service(get_session_manifest)
                    .service(get_session_events),
            ),
    )
    .await;
    let cookie = access_cookie_for(viewer)?;
    let call = async |uri: String| {
        let request = test::TestRequest::get()
            .uri(&uri)
            .insert_header(("Cookie", cookie.clone()))
            .to_request();
        test::call_service(&app, request).await
    };
    let query = as_role.map_or_else(String::new, |role| format!("?as_role={role}"));

    let response = call(format!("/api/current/{ALLOWED_GUILD_ID}{query}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let tree: serde_json::Value = test::read_body_json(response).await;
    let mut listed = Vec::new();
    for channel in tree.as_array().into_iter().flatten() {
        if channel["channel_id"] != json!(STAGE_CHANNEL_ID.to_string()) {
            continue;
        }
        for dir in channel["dirs"].as_array().into_iter().flatten() {
            for files in dir["months"]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                for file in files.as_array().into_iter().flatten() {
                    listed.push((
                        file["file"].as_str().unwrap_or_default().to_string(),
                        file["access"].as_str().map(str::to_string),
                    ));
                }
            }
        }
    }
    listed.sort();

    let response = call(format!("/api/current/{ALLOWED_GUILD_ID}/live-stems{query}")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let live_stems: Vec<String> = test::read_body_json(response).await;

    Ok(StageExposure {
        listed,
        live_stems,
        manifest: call(format!("/api/audio/sessions/{session_id}/manifest"))
            .await
            .status(),
        events: call(format!("/api/audio/sessions/{session_id}/events"))
            .await
            .status(),
    })
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn stage_channel_recordings_follow_view_and_connect(
    pool: PgPool,
) -> Result<(), Box<dyn std::error::Error>> {
    let session_id = seed_stage_channel_data(&pool).await?;
    let entry = |file: &str, access: Option<&str>| (file.to_string(), access.map(str::to_string));
    let visible = StageExposure {
        listed: vec![
            entry("stage-fragment.ogg", None),
            entry("stage-live.ogg", None),
        ],
        live_stems: vec!["stage-live".to_string()],
        manifest: StatusCode::OK,
        events: StatusCode::OK,
    };
    let can_listen = StageExposure {
        listed: vec![
            entry("stage-fragment.ogg", Some("can-listen")),
            entry("stage-live.ogg", Some("can-listen")),
        ],
        live_stems: vec!["stage-live".to_string()],
        manifest: StatusCode::OK,
        events: StatusCode::OK,
    };
    let hidden = StageExposure {
        listed: Vec::new(),
        live_stems: Vec::new(),
        manifest: StatusCode::FORBIDDEN,
        events: StatusCode::FORBIDDEN,
    };

    // A member with VIEW_CHANNEL and CONNECT, and the owner, see the stage
    // channel's recordings like any voice channel's.
    assert_eq!(
        stage_exposure(&pool, session_id, USER_ID, None).await?,
        visible
    );
    assert_eq!(
        stage_exposure(&pool, session_id, OTHER_USER_ID, None).await?,
        visible
    );
    // Role and member denies on the stage channel are honored.
    assert_eq!(
        stage_exposure(&pool, session_id, ROLE_DENIED_ID, None).await?,
        hidden
    );
    assert_eq!(
        stage_exposure(&pool, session_id, MEMBER_DENIED_ID, None).await?,
        hidden
    );

    // Role preview annotates stage recordings: @everyone can listen, and the
    // role denied CONNECT can only see them. Media checks stay on the
    // owner's own access.
    assert_eq!(
        stage_exposure(&pool, session_id, OTHER_USER_ID, Some(ALLOWED_GUILD_ID)).await?,
        can_listen
    );
    assert_eq!(
        stage_exposure(&pool, session_id, OTHER_USER_ID, Some(STAGE_MUTED_ROLE_ID)).await?,
        StageExposure {
            listed: vec![
                entry("stage-fragment.ogg", Some("visible-only")),
                entry("stage-live.ogg", Some("visible-only")),
            ],
            live_stems: Vec::new(),
            manifest: StatusCode::OK,
            events: StatusCode::OK,
        }
    );
    Ok(())
}
