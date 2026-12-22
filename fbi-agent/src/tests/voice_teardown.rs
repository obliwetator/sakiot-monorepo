//! Departure-notification regression tests.
//!
//! `RecorderActor::run` calls teardown from inside its own task. If that
//! teardown awaited the actor's termination it would wait for a signal that is
//! only sent after the loop it is running inside returns — a permanent hang
//! that also pins the guild's per-guild operation mutex and poisons
//! `get_or_create` for that guild.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use serenity::async_trait;
use serenity::futures::channel::mpsc::{UnboundedReceiver, unbounded};
use serenity::gateway::{ShardRunnerMessage, VoiceGatewayManager};
use serenity::model::id::{ChannelId, GuildId, UserId};
use serenity::prelude::{RwLock, TypeMap};
use sqlx::postgres::{PgPool, PgPoolOptions};
use tokio::time::Instant;

use crate::events::voice::VoiceDisconnectOutcome;
use crate::events::voice_receiver::{DepartureNotify, Terminable, signal_departure};
use crate::runtime::{BotRole, RuntimeConfig, RuntimeState, RuntimeStateKey};

#[derive(Default)]
struct FakeActor {
    signaled: AtomicBool,
    awaited: AtomicBool,
}

#[async_trait]
impl Terminable for FakeActor {
    fn termination_id(&self) -> Arc<()> {
        Arc::new(())
    }

    fn signal_exit(&self, _at_ms: i64) {
        self.signaled.store(true, Ordering::Release);
    }

    async fn await_termination(&self) {
        self.awaited.store(true, Ordering::Release);
    }
}

#[tokio::test]
async fn caller_mode_signals_without_awaiting_its_own_termination() {
    let actor = FakeActor::default();

    let evict = signal_departure(&actor, 1, DepartureNotify::Caller).await;

    assert!(actor.signaled.load(Ordering::Acquire));
    assert!(
        !actor.awaited.load(Ordering::Acquire),
        "an actor must never await its own termination"
    );
    assert!(
        !evict,
        "an actor must not evict itself; run() removes its own registry entry"
    );
}

#[tokio::test]
async fn registry_mode_awaits_termination_and_reports_eviction() {
    let actor = FakeActor::default();

    let evict = signal_departure(&actor, 1, DepartureNotify::Registry).await;

    assert!(actor.signaled.load(Ordering::Acquire));
    assert!(actor.awaited.load(Ordering::Acquire));
    assert!(evict);
}

/// The manager-missing branch notifies the actor too, so it needs the same
/// caller-mode suppression as the normal departure branch.
///
/// This asserts the branch's shape and that it returns without blocking; the
/// "never await your own termination" invariant itself is guarded by the
/// `signal_departure` tests above, which fail if caller mode ever awaits.
#[tokio::test]
async fn caller_mode_teardown_without_songbird_manager_returns_promptly() {
    let pool = lazy_pool();

    // No SongbirdKey: teardown takes the manager-missing branch.
    let data = Arc::new(RwLock::new(TypeMap::new()));
    let guild_id = GuildId::new(9_000_000_000_000_001);

    let report = tokio::time::timeout(
        Duration::from_secs(5),
        crate::events::voice::try_teardown_voice_session(&data, &pool, guild_id),
    )
    .await
    .expect("caller-mode teardown must not await the actor's own termination")
    .expect("an uncontended teardown must produce a report");

    assert!(report.manager_missing);
    assert!(!report.had_call);
    assert!(!report.connected_after);
}

const GUILD: GuildId = GuildId::new(41);

/// A bot in a call in [`GUILD`], and everything it sends to Discord.
struct ConnectedBot {
    runtime: Arc<RuntimeState>,
    data: Arc<RwLock<TypeMap>>,
    sent: UnboundedReceiver<ShardRunnerMessage>,
}

impl ConnectedBot {
    /// `lease_age` is how long ago the bot's own copy of the lease was renewed.
    async fn new(instance_id: &str, lease_age: Duration) -> Self {
        let runtime = RuntimeState::new(RuntimeConfig {
            pod_name: None,
            release_id: None,
            image_revision: None,
            instance_id: instance_id.to_string(),
            grpc_address: Some("127.0.0.1:50053".to_string()),
            initial_role: BotRole::Active,
            drain_timeout: Duration::from_secs(30),
        });
        runtime.activate_for_test();
        runtime.leases.insert(GUILD, Instant::now() - lease_age);

        let manager = songbird::Songbird::serenity();
        manager.initialise(1, UserId::new(7)).await;
        let (sender, mut sent) = unbounded();
        manager.register_shard(0, sender).await;
        let call = manager.get_or_insert(GUILD);
        let _connecting = call
            .lock()
            .await
            .join_gateway(ChannelId::new(50))
            .await
            .expect("the shard accepts the join");
        assert_eq!(channels_sent(&mut sent), [Some(50)]);

        let data = Arc::new(RwLock::new(TypeMap::new()));
        {
            let mut data = data.write().await;
            data.insert::<songbird::SongbirdKey>(manager);
            data.insert::<RuntimeStateKey>(runtime.clone());
        }
        Self {
            runtime,
            data,
            sent,
        }
    }

    async fn leave(&self, pool: &PgPool) -> VoiceDisconnectOutcome {
        crate::events::voice::disconnect_voice_channel(&self.data, pool, GUILD).await
    }
}

/// The channel of each voice state update sent since the last look. `None`
/// asks Discord to take the bot out of voice.
fn channels_sent(sent: &mut UnboundedReceiver<ShardRunnerMessage>) -> Vec<Option<u64>> {
    std::iter::from_fn(|| sent.try_recv().ok())
        .map(|message| {
            let ShardRunnerMessage::Message(message) = message else {
                panic!("unexpected shard message: {message:?}");
            };
            let update: serde_json::Value =
                serde_json::from_str(message.to_text().expect("text frame")).expect("json");
            assert_eq!(update["op"], 4);
            assert_eq!(update["d"]["guild_id"], GUILD.get());
            update["d"]["channel_id"].as_u64()
        })
        .collect()
}

/// A pool whose every query fails at once, as during a database outage.
async fn unavailable_pool() -> PgPool {
    let pool = lazy_pool();
    pool.close().await;
    pool
}

/// Discord keeps showing the bot in the channel until it is told otherwise,
/// so a failed lease lookup must not turn a real leave into a silent one.
#[tokio::test]
async fn leaving_during_a_database_outage_still_tells_discord() {
    let mut bot = ConnectedBot::new("a", Duration::ZERO).await;
    let outcome = bot.leave(&unavailable_pool().await).await;
    assert!(outcome.success());
    assert_eq!(channels_sent(&mut bot.sent), [None]);
}

/// Another bot may have taken an expired lease. A leave is guild-wide, so
/// without the database to ask, the call is dropped without one.
#[tokio::test]
async fn an_expired_lease_never_sends_a_leave() {
    let mut bot = ConnectedBot::new("a", Duration::from_secs(111)).await;
    let outcome = bot.leave(&unavailable_pool().await).await;
    assert!(outcome.success());
    assert!(channels_sent(&mut bot.sent).is_empty());
}

#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_lease_another_bot_holds_never_sends_a_leave(pool: PgPool) {
    let mut bot = ConnectedBot::new("a", Duration::ZERO).await;
    let successor = ConnectedBot::new("b", Duration::ZERO).await;
    crate::deployment::upsert_instance(&pool, &bot.runtime)
        .await
        .unwrap();
    crate::deployment::upsert_instance(&pool, &successor.runtime)
        .await
        .unwrap();
    let claim = crate::deployment::claim_voice_session(
        &pool,
        &successor.runtime,
        GUILD,
        ChannelId::new(50),
    )
    .await
    .unwrap();
    assert_eq!(claim, crate::deployment::VoiceLeaseClaim::Claimed);

    let outcome = bot.leave(&pool).await;
    assert!(outcome.success());
    assert!(channels_sent(&mut bot.sent).is_empty());
}

/// Reconciliation tears an empty guild down again every minute. Only the
/// leave that ended a call is worth a row.
#[sqlx::test(migrations = "../sakiot-db/migrations")]
async fn a_teardown_without_a_call_records_nothing(pool: PgPool) {
    let bot = ConnectedBot::new("a", Duration::ZERO).await;
    crate::deployment::upsert_instance(&pool, &bot.runtime)
        .await
        .unwrap();
    crate::deployment::claim_voice_session(&pool, &bot.runtime, GUILD, ChannelId::new(50))
        .await
        .unwrap();
    assert_eq!(bot.leave(&pool).await, VoiceDisconnectOutcome::Disconnected);
    assert_eq!(bot.leave(&pool).await, VoiceDisconnectOutcome::NotConnected);

    let outcomes =
        sqlx::query_scalar::<_, String>("SELECT outcome FROM voice_connection_events ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(outcomes, ["disconnected"]);
}

/// `release_disconnected_lease` and the voice-connection gauge both no-op
/// without their `TypeMap` keys, so the manager-missing path never reaches the
/// database. A lazy pool keeps this test hermetic.
fn lazy_pool() -> PgPool {
    PgPoolOptions::new()
        .connect_lazy("postgres://postgres:password@127.0.0.1:54320/sakiot_rouvas")
        .expect("lazy pool construction does not connect")
}
