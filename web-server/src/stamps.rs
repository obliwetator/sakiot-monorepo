use actix_web::{HttpResponse, Responder, get, web};
use sakiot_paths::RecordingKey;
use serde::Serialize;
use serde_with::{As, DisplayFromStr};
use sqlx::{Pool, Postgres};

use crate::auth::{Access, Token};
use crate::errors::AppError;
use crate::permissions::{AsRoleQuery, GuildAccess};

type DisplayFromstr = As<DisplayFromStr>;

/// Register guild stamp listing routes.
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(get_stamps);
}

#[derive(Serialize, Debug, utoipa::ToSchema)]
pub struct StampInfo {
    id: i64,
    #[serde(with = "DisplayFromstr")]
    #[schema(value_type = String, example = "146638124288704513")]
    guild_id: i64,
    #[serde(with = "DisplayFromstr")]
    #[schema(value_type = String, example = "146638124288704513")]
    channel_id: i64,
    #[serde(with = "DisplayFromstr")]
    #[schema(value_type = String, example = "146638124288704513")]
    target_user_id: i64,
    #[serde(with = "DisplayFromstr")]
    #[schema(value_type = String, example = "146638124288704513")]
    stamper_user_id: i64,
    stamp_ts: i64,
    offset_ms: i32,
    audio_file_id: Option<i64>,
    note: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
    target_name: Option<String>,
    stamper_name: Option<String>,
    channel_name: Option<String>,
    file_name: Option<String>,
    year: Option<i32>,
    month: Option<i32>,
    start_ts: Option<i64>,
    recording_session_id: Option<String>,
    segment_index: Option<i32>,
    session_started_at_ms: Option<i64>,
    session_fragment_count: Option<i64>,
    audio_url: Option<String>,
    waveform_url: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/stamps/{guild_id}",
    tag = "stamps",
    params(
        ("guild_id" = i64, Path, description = "Discord guild id"),
        ("as_role" = i64, Query, description = "Impersonate a guild role (managers only)"),
    ),
    responses(
        (status = 200, description = "Recent stamps for guild", body = [StampInfo]),
        (status = 401, description = "Missing or invalid access token", body = crate::errors::ApiError),
        (status = 403, description = "Missing guild or channel permission", body = crate::errors::ApiError),
        (status = 404, description = "Role does not exist in this guild", body = crate::errors::ApiError),
        (status = 500, description = "Server error", body = crate::errors::ApiError),
    ),
    security(("access_token" = [])),
)]
#[get("/stamps/{guild_id}")]
pub async fn get_stamps(
    query: web::Query<AsRoleQuery>,
    pool: web::Data<Pool<Postgres>>,
    path: web::Path<i64>,
    token: Option<web::ReqData<Token<Access>>>,
) -> Result<impl Responder, AppError> {
    let guild_id = path.into_inner();
    let token = token.ok_or(AppError::Unauthorized)?;
    let listing = GuildAccess::load(pool.get_ref(), guild_id, token.viewer(), query.as_role)
        .await?
        .listing()?;
    let permitted: Vec<i64> = listing.channels.into_iter().collect();

    #[derive(Debug)]
    struct Row {
        id: i64,
        guild_id: i64,
        channel_id: i64,
        target_user_id: i64,
        stamper_user_id: i64,
        stamp_ts: i64,
        offset_ms: i32,
        audio_file_id: Option<i64>,
        note: Option<String>,
        created_at: chrono::DateTime<chrono::Utc>,
        target_name: Option<String>,
        stamper_name: Option<String>,
        channel_name: Option<String>,
        file_name: Option<String>,
        year: Option<i32>,
        month: Option<i32>,
        start_ts: Option<i64>,
        recording_session_id: Option<i64>,
        segment_index: Option<i32>,
        session_started_at_ms: Option<i64>,
        session_fragment_count: Option<i64>,
    }

    let rows = sqlx::query_as!(
        Row,
        r#"
        SELECT s.id,
               s.guild_id,
               s.channel_id,
               s.target_user_id,
               s.stamper_user_id,
               s.stamp_ts,
               s.offset_ms,
               s.audio_file_id,
               s.note,
               s.created_at,
               COALESCE(tn.nickname, tu.global_name, tu.username) as target_name,
               COALESCE(sn.nickname, su.global_name, su.username) as stamper_name,
               c.name                   as channel_name,
               af.file_name             as "file_name?",
               af.year                  as "year?",
               af.month                 as "month?",
               af.start_ts              as start_ts,
               rs.id                    as "recording_session_id?",
               CASE WHEN rs.id IS NULL THEN NULL ELSE af.segment_index END
                                           as segment_index,
               (EXTRACT(EPOCH FROM rs.started_at) * 1000)::bigint
                                           as session_started_at_ms,
               CASE
                   WHEN rs.id IS NULL THEN NULL
                   ELSE (
                       SELECT COUNT(*)
                         FROM audio_files sibling
                        WHERE sibling.recording_session_id = rs.id
                   )
               END                         as session_fragment_count
        FROM stamps s
        LEFT JOIN user_names      tu ON tu.user_id = s.target_user_id
        LEFT JOIN user_nicknames  tn ON tn.user_id = s.target_user_id  AND tn.guild_id = s.guild_id
        LEFT JOIN user_names      su ON su.user_id = s.stamper_user_id
        LEFT JOIN user_nicknames  sn ON sn.user_id = s.stamper_user_id AND sn.guild_id = s.guild_id
        LEFT JOIN channels        c  ON c.channel_id = s.channel_id
        LEFT JOIN audio_files     af ON af.id = s.audio_file_id
        LEFT JOIN recording_sessions rs
          ON rs.id = COALESCE(s.recording_session_id, af.recording_session_id)
         AND rs.guild_id = s.guild_id
         AND rs.user_id = s.target_user_id
         AND (rs.user_id = $3
              OR NOT EXISTS (
                     SELECT 1
                       FROM audio_files restricted
                      WHERE restricted.recording_session_id = rs.id
                        AND NOT (restricted.channel_id = ANY($2))
                 ))
        WHERE s.guild_id = $1
          -- A stamp is on its target's voice: the viewer's own are theirs,
          -- and no one else's who keeps their recordings private.
          AND ((s.channel_id = ANY($2) AND s.target_user_id <> ALL($4))
               OR s.target_user_id = $3)
          AND NOT EXISTS (
              SELECT 1 FROM recording_sessions hidden
               WHERE hidden.id = COALESCE(s.recording_session_id, af.recording_session_id)
                 AND hidden.deletion_requested_at IS NOT NULL
          )
        ORDER BY s.stamp_ts DESC
        LIMIT 500
        "#,
        guild_id,
        &permitted,
        listing.own,
        &listing.private
    )
    .fetch_all(pool.get_ref())
    .await?;

    let enriched: Vec<StampInfo> = rows
        .into_iter()
        .map(|r| {
            let urls = match (&r.file_name, r.year, r.month) {
                (Some(stem), Some(y), Some(m)) if (1..=12).contains(&m) => {
                    let key = RecordingKey::new(r.guild_id, r.channel_id, y, m as u32, stem);
                    (Some(key.audio_url()), Some(key.waveform_url()))
                }
                _ => (None, None),
            };
            StampInfo {
                id: r.id,
                guild_id: r.guild_id,
                channel_id: r.channel_id,
                target_user_id: r.target_user_id,
                stamper_user_id: r.stamper_user_id,
                stamp_ts: r.stamp_ts,
                offset_ms: r.offset_ms,
                audio_file_id: r.audio_file_id,
                note: r.note,
                created_at: r.created_at,
                target_name: r.target_name,
                stamper_name: r.stamper_name,
                channel_name: r.channel_name,
                file_name: r.file_name,
                year: r.year,
                month: r.month,
                start_ts: r.start_ts,
                recording_session_id: r.recording_session_id.map(|id| id.to_string()),
                segment_index: r.segment_index,
                session_started_at_ms: r.session_started_at_ms,
                session_fragment_count: r.session_fragment_count,
                audio_url: urls.0,
                waveform_url: urls.1,
            }
        })
        .collect();

    Ok(HttpResponse::Ok().json(enriched))
}
