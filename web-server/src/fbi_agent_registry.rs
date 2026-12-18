use std::sync::Arc;

use actix_web::{HttpRequest, HttpResponse, get, post, web};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use sakiot_proto::INTERNAL_SECRET_HEADER;
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Postgres};
use subtle::ConstantTimeEq;
use tracing::{info, warn};

use crate::errors::AppError;

#[derive(Clone)]
pub struct AgentGrpcRegistry {
    state: Arc<RwLock<AgentGrpcState>>,
    /// `FBI_AGENT_REGISTRY_SECRET`: presented on every call to an agent, and
    /// required from the deploy engine when it publishes here.
    secret: Option<Arc<str>>,
}

/// Register internal agent gRPC endpoint registry routes.
pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.service(register_agent_grpc_endpoints)
        .service(get_agent_grpc_endpoints);
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentGrpcState {
    pub active: String,
    pub draining: Vec<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct RegisterAgentGrpcRequest {
    pub active: String,
    #[serde(default)]
    pub draining: Vec<String>,
}

impl AgentGrpcRegistry {
    pub fn new(initial_active: &str, secret: Option<String>) -> Self {
        Self {
            state: Arc::new(RwLock::new(AgentGrpcState {
                active: normalize_grpc_address(initial_active),
                draining: Vec::new(),
                updated_at: None,
            })),
            secret: secret.map(Into::into),
        }
    }

    pub fn secret(&self) -> Option<&str> {
        self.secret.as_deref()
    }

    pub fn active_address(&self) -> String {
        self.state.read().active.clone()
    }

    fn snapshot(&self) -> AgentGrpcState {
        self.state.read().clone()
    }

    fn register(&self, req: RegisterAgentGrpcRequest) -> AgentGrpcState {
        let state = AgentGrpcState {
            active: normalize_grpc_address(&req.active),
            draining: req
                .draining
                .iter()
                .filter(|addr| !addr.trim().is_empty())
                .map(|addr| normalize_grpc_address(addr))
                .collect(),
            updated_at: Some(Utc::now()),
        };
        *self.state.write() = state.clone();
        state
    }
}

/// Address of the agent holding `guild_id`'s voice connection.
///
/// During a blue/green handoff the draining instance keeps the voice connection it
/// already had, so the newly active instance cannot play into that channel. The
/// `voice_session_leases` row records who actually owns the guild — the same signal
/// `should_skip_interaction` uses on the bot to route slash commands.
///
/// Every agent heartbeats its own `GRPC_ADDR` into `bot_instances` every 10s, so this
/// resolves the current port even though the deploy engine hands each release a fresh
/// one. The in-memory registry is only the last resort: it is empty after a web server
/// restart until the next deploy republishes it.
pub async fn agent_address_for_guild(
    pool: &Pool<Postgres>,
    registry: &AgentGrpcRegistry,
    guild_id: i64,
) -> Result<String, AppError> {
    let lookup_failed = |err: sqlx::Error| {
        warn!(guild_id, error=%err, "could not establish voice ownership");
        AppError::BotUnavailable("Agent lookup failed".into())
    };
    let address = agent_grpc_address_for_guild(pool, guild_id)
        .await
        .map_err(lookup_failed)?;
    // Only legacy installations without a database-advertised endpoint
    // need the systemd registry. Never send a request to a warming pod.
    if address.is_none()
        && agents_advertise_themselves(pool)
            .await
            .map_err(lookup_failed)?
    {
        return Err(AppError::BotUnavailable("No eligible agent".into()));
    }
    Ok(resolve_agent_address(
        address.as_deref(),
        &registry.active_address(),
    ))
}

/// Pure routing decision, split out so the fallback is testable without a database.
fn resolve_agent_address(resolved_address: Option<&str>, registry_address: &str) -> String {
    match resolved_address {
        Some(address) if !address.trim().is_empty() => normalize_grpc_address(address),
        _ => registry_address.to_string(),
    }
}

/// The guild's voice lease owner, else the newest live active instance. Both come from
/// the agents' own heartbeats, so neither depends on the deploy engine having published
/// anything to this process.
async fn agent_grpc_address_for_guild(
    pool: &Pool<Postgres>,
    guild_id: i64,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT COALESCE(
            (SELECT grpc_address FROM live_voice_owners WHERE guild_id = $1),
            (SELECT grpc_address
               FROM eligible_bot_instances
              WHERE grpc_address IS NOT NULL
              ORDER BY active_since DESC, instance_id
              LIMIT 1))",
        guild_id
    )
    .fetch_one(pool)
    .await
}

/// Whether any agent has published its own endpoint or admission state, which
/// every agent since the k3s handover does.
async fn agents_advertise_themselves(pool: &Pool<Postgres>) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (
             SELECT FROM bot_instances
              WHERE grpc_address IS NOT NULL OR accepting_work IS NOT NULL
           ) AS "exists!""#
    )
    .fetch_one(pool)
    .await
}

#[post("/internal/fbi-agent/grpc-endpoints")]
pub async fn register_agent_grpc_endpoints(
    req: HttpRequest,
    body: web::Json<RegisterAgentGrpcRequest>,
    registry: web::Data<AgentGrpcRegistry>,
) -> Result<HttpResponse, AppError> {
    if !authorized_internal_request(&req, &registry) {
        return Err(AppError::Unauthorized);
    }

    if body.active.trim().is_empty() {
        return Err(AppError::BadRequest(
            "active gRPC address is required".into(),
        ));
    }

    let state = registry.register(body.into_inner());
    info!(
        active = %state.active,
        draining = ?state.draining,
        "registered FBI agent gRPC endpoints"
    );
    Ok(HttpResponse::Ok().json(state))
}

#[get("/internal/fbi-agent/grpc-endpoints")]
pub async fn get_agent_grpc_endpoints(
    req: HttpRequest,
    registry: web::Data<AgentGrpcRegistry>,
) -> Result<HttpResponse, AppError> {
    if !authorized_internal_request(&req, &registry) {
        return Err(AppError::Unauthorized);
    }

    Ok(HttpResponse::Ok().json(registry.snapshot()))
}

/// A configured secret is the only credential: production, staging and every
/// preview slot share the host's loopback, so a local peer proves nothing.
/// Without one (local development) only loopback callers get in.
fn authorized_internal_request(req: &HttpRequest, registry: &AgentGrpcRegistry) -> bool {
    match registry.secret() {
        Some(expected) => header_matches(req, expected),
        None => req.peer_addr().is_some_and(|addr| addr.ip().is_loopback()),
    }
}

fn header_matches(req: &HttpRequest, expected: &str) -> bool {
    req.headers()
        .get(INTERNAL_SECRET_HEADER)
        .is_some_and(|actual| actual.as_bytes().ct_eq(expected.as_bytes()).into())
}

fn normalize_grpc_address(address: &str) -> String {
    let trimmed = address.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AgentGrpcRegistry, agent_grpc_address_for_guild, authorized_internal_request,
        resolve_agent_address,
    };
    use actix_web::test::TestRequest;
    use sakiot_proto::INTERNAL_SECRET_HEADER;
    use sqlx::PgPool;

    const GUILD: i64 = 4242;

    /// Mid-handoff: the old instance is draining but still owns the guild's voice
    /// connection, and the new one is active with nothing to play into.
    async fn seed_handoff(pool: &PgPool) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO bot_instances (instance_id, role, state, grpc_address, heartbeat_at, started_at)
             VALUES
                ('old', 'drain', 'draining', '127.0.0.1:40000', now(), now() - interval '1 hour'),
                ('new', 'active', 'active', '127.0.0.1:40123', now(), now())",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO voice_session_leases
                (guild_id, channel_id, owner_instance_id, state, heartbeat_at, started_at)
             VALUES ($1, 99, 'old', 'draining', now(), now())",
        )
        .bind(GUILD)
        .execute(pool)
        .await?;
        Ok(())
    }

    fn internal_request(peer: &str, secret: Option<&str>) -> actix_web::HttpRequest {
        let request = TestRequest::get().peer_addr(peer.parse().unwrap());
        match secret {
            Some(secret) => request.insert_header((INTERNAL_SECRET_HEADER, secret)),
            None => request,
        }
        .to_http_request()
    }

    #[test]
    fn a_configured_secret_is_required_even_from_loopback() {
        let registry = AgentGrpcRegistry::new("127.0.0.1:50052", Some("s3cret".into()));

        assert!(authorized_internal_request(
            &internal_request("127.0.0.1:40000", Some("s3cret")),
            &registry
        ));
        for (peer, secret) in [
            ("127.0.0.1:40000", None),
            ("[::1]:40000", Some("wrong")),
            ("203.0.113.9:40000", None),
        ] {
            assert!(
                !authorized_internal_request(&internal_request(peer, secret), &registry),
                "{peer} presenting {secret:?}"
            );
        }
    }

    #[test]
    fn without_a_secret_only_loopback_callers_get_in() {
        let registry = AgentGrpcRegistry::new("127.0.0.1:50052", None);

        assert!(authorized_internal_request(
            &internal_request("[::1]:40000", None),
            &registry
        ));
        assert!(!authorized_internal_request(
            &internal_request("203.0.113.9:40000", Some("anything")),
            &registry
        ));
    }

    #[test]
    fn registry_normalizes_host_port_addresses() {
        let registry = AgentGrpcRegistry::new("127.0.0.1:59877", None);

        assert_eq!(registry.active_address(), "http://127.0.0.1:59877");
    }

    #[test]
    fn heartbeated_address_wins_over_the_registry() {
        assert_eq!(
            resolve_agent_address(Some("127.0.0.1:40000"), "http://127.0.0.1:40123"),
            "http://127.0.0.1:40000"
        );
    }

    #[test]
    fn falls_back_to_the_registry_without_a_usable_address() {
        let registry = "http://127.0.0.1:40123";

        assert_eq!(resolve_agent_address(None, registry), registry);
        assert_eq!(resolve_agent_address(Some("   "), registry), registry);
    }

    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn warming_never_receives_a_jam_even_if_registered(
        pool: PgPool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        seed_handoff(&pool).await?;
        sqlx::query("UPDATE bot_instances SET accepting_work=false, activated_at=CASE WHEN instance_id='old' THEN now() END").execute(&pool).await?;
        let registry = AgentGrpcRegistry::new("127.0.0.1:40123", None);
        assert_eq!(
            super::agent_address_for_guild(&pool, &registry, GUILD).await?,
            "http://127.0.0.1:40000"
        );
        assert!(
            super::agent_address_for_guild(&pool, &registry, GUILD + 1)
                .await
                .is_err()
        );
        sqlx::query("UPDATE bot_instances SET accepting_work=true,activated_at=now() WHERE instance_id='new'").execute(&pool).await?;
        assert_eq!(
            super::agent_address_for_guild(&pool, &registry, GUILD + 1).await?,
            "http://127.0.0.1:40123"
        );
        assert_eq!(
            super::agent_address_for_guild(&pool, &registry, GUILD).await?,
            "http://127.0.0.1:40000"
        );
        pool.close().await;
        assert!(
            super::agent_address_for_guild(&pool, &registry, GUILD)
                .await
                .is_err()
        );
        Ok(())
    }

    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn draining_lease_owner_beats_the_active_instance(
        pool: PgPool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        seed_handoff(&pool).await?;

        assert_eq!(
            agent_grpc_address_for_guild(&pool, GUILD).await?,
            Some("127.0.0.1:40000".to_owned())
        );
        Ok(())
    }

    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn guild_without_a_lease_uses_the_newest_active_instance(
        pool: PgPool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        seed_handoff(&pool).await?;

        assert_eq!(
            agent_grpc_address_for_guild(&pool, GUILD + 1).await?,
            Some("127.0.0.1:40123".to_owned())
        );
        Ok(())
    }

    /// A lease left behind by an instance that died is not a routing target — the
    /// drain finished, so the active instance owns the guild now.
    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn stale_lease_owner_is_ignored(pool: PgPool) -> Result<(), Box<dyn std::error::Error>> {
        seed_handoff(&pool).await?;
        sqlx::query("UPDATE bot_instances SET state = 'stopped' WHERE instance_id = 'old'")
            .execute(&pool)
            .await?;

        assert_eq!(
            agent_grpc_address_for_guild(&pool, GUILD).await?,
            Some("127.0.0.1:40123".to_owned())
        );

        sqlx::query(
            "UPDATE bot_instances
                SET state = 'draining', heartbeat_at = now() - interval '10 minutes'
              WHERE instance_id = 'old'",
        )
        .execute(&pool)
        .await?;

        assert_eq!(
            agent_grpc_address_for_guild(&pool, GUILD).await?,
            Some("127.0.0.1:40123".to_owned())
        );
        Ok(())
    }

    /// An instance that predates `bot_instances.grpc_address` cannot be dialled, so
    /// routing has to fall through rather than return NULL.
    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn lease_owner_without_an_address_falls_through(
        pool: PgPool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        seed_handoff(&pool).await?;
        sqlx::query("UPDATE bot_instances SET grpc_address = NULL WHERE instance_id = 'old'")
            .execute(&pool)
            .await?;

        assert_eq!(
            agent_grpc_address_for_guild(&pool, GUILD).await?,
            Some("127.0.0.1:40123".to_owned())
        );
        Ok(())
    }

    #[sqlx::test(migrations = "../sakiot-db/migrations")]
    async fn no_live_instance_resolves_to_nothing(
        pool: PgPool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(agent_grpc_address_for_guild(&pool, GUILD).await?, None);
        Ok(())
    }
}
