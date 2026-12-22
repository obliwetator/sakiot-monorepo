use crate::cast::ToI64;
use std::{
    env,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::admission::Admission;
use serenity::{all::GuildId, prelude::TypeMapKey};
use std::sync::{Mutex, MutexGuard};
use tokio::sync::Notify;
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BotRole {
    Active,
    Drain,
}

impl BotRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Drain => "drain",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub pod_name: Option<String>,
    pub release_id: Option<String>,
    pub image_revision: Option<String>,
    pub instance_id: String,
    /// Address this instance serves gRPC on, published to `bot_instances` so the
    /// web server can dial the instance that owns a guild's voice lease.
    pub grpc_address: Option<String>,
    pub initial_role: BotRole,
    pub drain_timeout: Duration,
}

impl RuntimeConfig {
    pub fn from_env() -> Result<Self, &'static str> {
        Self::parse(|name| env::var(name).ok(), &crate::config::grpc_addr())
    }

    fn parse(get: impl Fn(&str) -> Option<String>, bind: &str) -> Result<Self, &'static str> {
        let pod = match get("BOT_RUNTIME").as_deref() {
            Some("k3s") => true,
            None | Some("systemd") => false,
            _ => return Err("BOT_RUNTIME must be systemd or k3s"),
        };
        let required = |key| get(key).filter(|s| !s.trim().is_empty());
        if !pod
            && ["POD_UID", "POD_NAME", "POD_IP"]
                .iter()
                .any(|key| required(key).is_some())
        {
            return Err("pod metadata requires BOT_RUNTIME=k3s");
        }
        let initial_role = match get("BOT_ROLE").as_deref() {
            Some("drain" | "draining") if !pod => BotRole::Drain,
            None | Some("active") => BotRole::Active,
            _ => return Err("invalid BOT_ROLE"),
        };
        let seconds = get("DRAIN_TIMEOUT_SECONDS")
            .map(|v| v.parse::<u64>())
            .transpose()
            .map_err(|_| "invalid DRAIN_TIMEOUT_SECONDS")?
            .unwrap_or(if pod { 84600 } else { 1800 });
        let release_id = required("RELEASE_ID");
        let image_revision = required("IMAGE_REVISION");
        let mut address = bind
            .parse::<std::net::SocketAddr>()
            .map_err(|_| "invalid GRPC_ADDR")?;
        if address.port() == 0 {
            return Err("GRPC_ADDR requires a fixed port");
        }
        let (instance_id, grpc_address, pod_name) = if pod {
            if seconds == 0 || seconds > 84600 {
                return Err("invalid pod drain deadline");
            }
            let uid = required("POD_UID").ok_or("missing POD_UID")?;
            let name = required("POD_NAME").ok_or("missing POD_NAME")?;
            let ip = required("POD_IP")
                .and_then(|s| s.parse::<std::net::IpAddr>().ok())
                .ok_or("invalid POD_IP")?;
            if ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_multicast()
                || address.is_ipv4() != ip.is_ipv4()
                || (!address.ip().is_unspecified() && address.ip() != ip)
            {
                return Err("GRPC_ADDR must serve POD_IP");
            }
            if release_id.is_none()
                || image_revision.is_none()
                || required("FBI_AGENT_REGISTRY_SECRET").is_none()
                || required("SAKIOT_DATA_DIR").is_none()
            {
                return Err(
                    "pod requires RELEASE_ID, IMAGE_REVISION, SAKIOT_DATA_DIR and internal RPC configuration",
                );
            }
            address.set_ip(ip);
            (
                format!("{uid}-{}", uuid::Uuid::new_v4()),
                Some(address.to_string()),
                Some(name),
            )
        } else {
            (
                required("BOT_INSTANCE_ID").unwrap_or_else(|| {
                    format!("{}-{}", crate::config::SERVICE_NAME, std::process::id())
                }),
                crate::config::dial_addr_from_bind(bind),
                None,
            )
        };
        Ok(Self {
            instance_id,
            grpc_address,
            initial_role,
            drain_timeout: Duration::from_secs(seconds),
            pod_name,
            release_id,
            image_revision,
        })
    }
}

/// How long after a renewal this bot trusts its own copy of a voice lease.
/// PostgreSQL lets another bot take the lease after 120 seconds.
const LEASE_FRESH_FOR: Duration = Duration::from_secs(110);

#[derive(Debug)]
pub struct RuntimeState {
    admission: Mutex<Admission>,
    pub(crate) publication: tokio::sync::Mutex<()>,
    pub(crate) reconcile: Notify,
    pub(crate) refresh_shared: Notify,
    pub(crate) joins: dashmap::DashMap<GuildId, Instant>,
    pub(crate) leases: dashmap::DashMap<GuildId, Instant>,
    pub(crate) check_now: Notify,
    config: RuntimeConfig,
    draining: AtomicBool,
    shutdown_when_empty: AtomicBool,
    force_shutdown: AtomicBool,
    drain_started_at: AtomicI64,
    notify: Notify,
}

impl RuntimeState {
    pub fn new(config: RuntimeConfig) -> Arc<Self> {
        let initially_draining = config.initial_role == BotRole::Drain;
        Arc::new(Self {
            admission: Mutex::new(Admission::default()),
            publication: tokio::sync::Mutex::new(()),
            reconcile: Notify::new(),
            refresh_shared: Notify::new(),
            check_now: Notify::new(),
            joins: Default::default(),
            leases: Default::default(),
            draining: AtomicBool::new(initially_draining),
            shutdown_when_empty: AtomicBool::new(initially_draining),
            force_shutdown: AtomicBool::new(false),
            drain_started_at: AtomicI64::new(if initially_draining { now_unix() } else { 0 }),
            config,
            notify: Notify::new(),
        })
    }

    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    pub fn role(&self) -> BotRole {
        if self.is_draining() {
            BotRole::Drain
        } else {
            BotRole::Active
        }
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub(crate) fn admission(&self) -> MutexGuard<'_, Admission> {
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn admits_work(&self) -> bool {
        !self.is_draining() && self.admission().ready(Instant::now())
    }

    pub fn maintains_caches(&self) -> bool {
        let a = self.admission();
        !self.is_draining() && a.ready(Instant::now()) && a.leader
    }

    pub(crate) fn gateway(&self, connected: bool) {
        let mut a = self.admission();
        a.gateway = connected;
        if !connected {
            a.reset();
        }
        self.check_now.notify_one();
    }

    pub(crate) fn begin_join(&self, guild: GuildId) -> Option<Joining<'_>> {
        let a = self.admission();
        if (self.is_draining() || !a.ready(Instant::now())) && !self.lease_fresh(guild) {
            return None;
        }
        let dashmap::mapref::entry::Entry::Vacant(entry) = self.joins.entry(guild) else {
            return None;
        };
        entry.insert(Instant::now());
        Some(Joining(self, guild))
    }

    pub(crate) fn lease_fresh(&self, guild: GuildId) -> bool {
        self.leases
            .get(&guild)
            .is_some_and(|at| at.elapsed() < LEASE_FRESH_FOR)
    }

    /// Guilds whose lease this bot let expire.
    pub(crate) fn expired_leases(&self) -> Vec<GuildId> {
        self.leases
            .iter()
            .filter(|lease| lease.elapsed() >= LEASE_FRESH_FOR)
            .map(|lease| *lease.key())
            .collect()
    }

    /// Forgets the guild's lease unless it was renewed in the meantime.
    pub(crate) fn drop_expired_lease(&self, guild: GuildId) -> bool {
        self.leases
            .remove_if(&guild, |_, at| at.elapsed() >= LEASE_FRESH_FOR)
            .is_some()
    }

    #[cfg(test)]
    pub(crate) fn activate_for_test(&self) {
        let mut a = self.admission();
        a.cache = true;
        a.grpc = true;
        a.gateway = true;
        a.check(Instant::now(), false, true);
        let epoch = a.epoch;
        a.committed(epoch, true, true);
    }

    pub fn shutdown_when_empty(&self) -> bool {
        self.shutdown_when_empty.load(Ordering::SeqCst)
    }

    pub fn force_shutdown_requested(&self) -> bool {
        self.force_shutdown.load(Ordering::SeqCst)
    }

    pub fn drain_age_seconds(&self) -> u64 {
        let started = self.drain_started_at.load(Ordering::SeqCst);
        if started <= 0 {
            return 0;
        }
        now_unix().saturating_sub(started) as u64
    }

    pub fn start_drain(&self, shutdown_when_empty: bool) {
        let mut admission = self.admission();
        admission.reset();
        if !self.draining.swap(true, Ordering::SeqCst) {
            self.drain_started_at.store(now_unix(), Ordering::SeqCst);
        }
        self.check_now.notify_one();
        if shutdown_when_empty {
            self.shutdown_when_empty.store(true, Ordering::SeqCst);
        }
        self.notify.notify_waiters();
    }

    pub fn cancel_drain(&self) -> bool {
        if self.force_shutdown_requested() || self.config.pod_name.is_some() {
            return false;
        }

        self.shutdown_when_empty.store(false, Ordering::SeqCst);
        self.draining.store(false, Ordering::SeqCst);
        self.drain_started_at.store(0, Ordering::SeqCst);
        self.check_now.notify_one();
        self.notify.notify_waiters();
        true
    }

    pub fn force_shutdown(&self) {
        self.start_drain(true);
        self.force_shutdown.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub async fn changed(&self) {
        self.notify.notified().await;
    }
}

pub(crate) struct Joining<'a>(&'a RuntimeState, GuildId);
impl Drop for Joining<'_> {
    fn drop(&mut self) {
        self.0.joins.remove(&self.1);
        self.0.notify.notify_waiters();
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().to_i64())
        .unwrap_or(0)
}

pub struct RuntimeStateKey;
impl TypeMapKey for RuntimeStateKey {
    type Value = Arc<RuntimeState>;
}

pub async fn state_from_ctx(ctx: &serenity::client::Context) -> Option<Arc<RuntimeState>> {
    let data = ctx.data.read().await;
    data.get::<RuntimeStateKey>().cloned()
}

#[cfg(test)]
mod tests {
    use super::{BotRole, RuntimeConfig, RuntimeState};
    use std::time::Duration;

    fn runtime() -> std::sync::Arc<RuntimeState> {
        RuntimeState::new(RuntimeConfig {
            pod_name: None,
            release_id: None,
            image_revision: None,
            instance_id: "test".to_string(),
            grpc_address: Some("127.0.0.1:50053".to_string()),
            initial_role: BotRole::Active,
            drain_timeout: Duration::from_secs(30),
        })
    }

    #[test]
    fn pod_identity_is_per_process_and_configuration_fails_closed() {
        let mut vars = std::collections::HashMap::from([
            ("BOT_RUNTIME", "k3s"),
            ("POD_NAME", "bot-1"),
            ("POD_UID", "uid"),
            ("POD_IP", "10.42.0.8"),
            ("RELEASE_ID", "release"),
            ("IMAGE_REVISION", "revision"),
            ("FBI_AGENT_REGISTRY_SECRET", "fixture"),
            ("SAKIOT_DATA_DIR", "/media"),
        ]);
        let parse = |vars: &std::collections::HashMap<&str, &str>, bind| {
            RuntimeConfig::parse(|k| vars.get(k).map(|s| (*s).to_owned()), bind)
        };
        let bind = "0.0.0.0:50053";
        let first = parse(&vars, bind).unwrap();
        assert_eq!(first.grpc_address.as_deref(), Some("10.42.0.8:50053"));
        assert_eq!(first.drain_timeout, Duration::from_secs(84600));
        assert_ne!(first.instance_id, parse(&vars, bind).unwrap().instance_id);
        for key in vars.keys() {
            let mut partial = vars.clone();
            partial.remove(key);
            assert!(parse(&partial, bind).is_err(), "{key}");
        }
        assert!(parse(&vars, "127.0.0.1:50053").is_err());
        for invalid in ["", "0", "84601"] {
            vars.insert("DRAIN_TIMEOUT_SECONDS", invalid);
            assert!(parse(&vars, bind).is_err());
        }
        let pod = RuntimeState::new(first);
        pod.activate_for_test();
        let guild = serenity::all::GuildId::new(1);
        let joining = pod.begin_join(guild).unwrap();
        pod.start_drain(true);
        assert!(!pod.cancel_drain());
        assert!(!pod.admits_work());
        assert!(pod.begin_join(serenity::all::GuildId::new(2)).is_none());
        assert!(!pod.joins.is_empty());
        drop(joining);
        assert!(pod.joins.is_empty());
        pod.leases.insert(guild, tokio::time::Instant::now());
        assert!(pod.begin_join(guild).is_some());
    }

    #[test]
    fn only_a_non_draining_instance_maintains_caches() {
        let runtime = runtime();
        runtime.activate_for_test();
        assert!(runtime.maintains_caches());

        runtime.start_drain(false);
        assert!(!runtime.maintains_caches());

        assert!(runtime.cancel_drain());
        runtime.activate_for_test();
        assert!(runtime.maintains_caches());

        let started_draining = RuntimeState::new(RuntimeConfig {
            initial_role: BotRole::Drain,
            ..runtime.config().clone()
        });
        assert!(!started_draining.maintains_caches());
    }

    #[test]
    fn cancel_drain_restores_active_role() {
        let runtime = runtime();
        runtime.start_drain(true);

        assert!(runtime.cancel_drain());
        assert_eq!(runtime.role(), BotRole::Active);
        assert!(!runtime.shutdown_when_empty());
        assert_eq!(runtime.drain_age_seconds(), 0);
    }

    #[test]
    fn force_shutdown_cannot_be_cancelled() {
        let runtime = runtime();
        runtime.force_shutdown();

        assert!(!runtime.cancel_drain());
        assert!(runtime.is_draining());
        assert!(runtime.shutdown_when_empty());
    }
}
