use std::{env, str::FromStr};

const DEFAULT_GRPC_ADDRESS: &str = "http://[::1]:50052";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    Missing(&'static str),
    #[error("env {key} is not a valid {ty}: {value}")]
    Parse {
        key: &'static str,
        ty: &'static str,
        value: String,
    },
}

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub access_secret: String,
    pub refresh_secret: String,
    pub dev_account_id: i64,
    pub dev_login_secret: Option<String>,
    pub cors_allowed_origin: String,
    pub oauth_allowed_opener_origins: Vec<String>,
    pub oauth_allowed_opener_host_suffixes: Vec<String>,
    pub discord_redirect_uri: String,
    pub grpc_address: String,
    pub fbi_agent_registry_secret: Option<String>,
    pub host: String,
    pub port: u16,
    pub db_max_connections: u32,
    pub recording_permanent_delete_enabled: bool,
    /// Return each request's timing breakdown as a `Server-Timing` header.
    pub server_timing_header: bool,
    /// Serve the OpenAPI document and the Scalar viewer (`/scalar`).
    pub api_docs: bool,
}

fn require(key: &'static str) -> Result<String, ConfigError> {
    env::var(key).map_err(|_| ConfigError::Missing(key))
}

fn optional(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

fn optional_nonempty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|s| !s.trim().is_empty())
}

fn csv_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn optional_csv(key: &str) -> Vec<String> {
    env::var(key).ok().map(|v| csv_list(&v)).unwrap_or_default()
}

fn parse<T: FromStr>(key: &'static str, default: T) -> Result<T, ConfigError> {
    match env::var(key) {
        Ok(v) => v.parse().map_err(|_| ConfigError::Parse {
            key,
            ty: std::any::type_name::<T>(),
            value: v,
        }),
        Err(_) => Ok(default),
    }
}

#[cfg(feature = "loadtest")]
pub fn loadtest_enabled() -> Result<bool, ConfigError> {
    parse("SAKIOT_LOADTEST_ENABLED", true)
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        let cors_allowed_origin = optional("CORS_ALLOWED_ORIGIN", "http://localhost:3000");
        let mut oauth_allowed_opener_origins = optional_csv("OAUTH_ALLOWED_OPENER_ORIGINS");
        if oauth_allowed_opener_origins.is_empty() {
            oauth_allowed_opener_origins.push(cors_allowed_origin.clone());
        }

        Ok(Self {
            database_url: require("DATABASE_URL")?,
            client_id: require("DISCORD_CLIENT_ID")?,
            client_secret: require("DISCORD_CLIENT_SECRET")?,
            access_secret: require("JWT_ACCESS_SECRET")?,
            refresh_secret: require("JWT_REFRESH_SECRET")?,
            dev_account_id: parse("DEV_ACCOUNT_ID", 0)?,
            dev_login_secret: env::var("DEV_LOGIN_SECRET").ok().filter(|s| !s.is_empty()),
            cors_allowed_origin,
            oauth_allowed_opener_origins,
            oauth_allowed_opener_host_suffixes: optional_csv("OAUTH_ALLOWED_OPENER_HOST_SUFFIXES"),
            discord_redirect_uri: optional(
                "DISCORD_REDIRECT_URI",
                "http://localhost:8900/api/discord_login",
            ),
            grpc_address: optional("GRPC_ADDRESS", DEFAULT_GRPC_ADDRESS),
            fbi_agent_registry_secret: optional_nonempty("FBI_AGENT_REGISTRY_SECRET"),
            host: optional("HOST", "127.0.0.1"),
            port: parse("PORT", 8900u16)?,
            db_max_connections: parse("DB_MAX_CONNECTIONS", 20u32)?,
            recording_permanent_delete_enabled: parse(
                "SAKIOT_RECORDING_PERMANENT_DELETE_ENABLED",
                false,
            )?,
            server_timing_header: parse("SAKIOT_SERVER_TIMING_HEADER", false)?,
            api_docs: parse("SAKIOT_API_DOCS", false)?,
        })
    }

    /// Whether `origin` is one of this deployment's own frontends: the CORS
    /// origin or an OAuth opener origin, matched exactly. Subdomains are never
    /// trusted: sibling hosts (other environments, preview slots, admin tools)
    /// share the site, so the session cookies reach this API from them.
    pub fn is_frontend_origin(&self, origin: &str) -> bool {
        origin == self.cors_allowed_origin
            || self
                .oauth_allowed_opener_origins
                .iter()
                .any(|allowed| allowed == origin)
    }
}
