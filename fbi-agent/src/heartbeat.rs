pub const STALE_AFTER_SECONDS: i64 = 120;

use crate::{
    Custom,
    cast::ToI64,
    database::{DbResult, runtime},
};
use serenity::all::GuildId;
use std::time::Duration;
use tokio::{sync::watch, time::Instant};
use tracing::warn;

fn startup_expired(runtime: &crate::runtime::RuntimeState, elapsed: Duration) -> bool {
    runtime.config().pod_name.is_some()
        && !runtime.is_draining()
        && !runtime.admission().activated
        && elapsed >= Duration::from_secs(600)
}

pub(crate) fn start(
    custom: Custom,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let runtime = &custom.runtime;
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let start = Instant::now();
        loop {
            tokio::select! {
                _ = interval.tick() => {},
                _ = runtime.check_now.notified() => {},
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() { return; }
                    continue;
                }
            }
            if startup_expired(runtime, start.elapsed()) {
                tracing::error!("bot startup deadline exceeded");
                return; // The supervisor treats unexpected heartbeat exit as fatal.
            }
            match tokio::time::timeout(Duration::from_secs(9), heartbeat(&custom)).await {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => warn!(error=%e,"bot heartbeat failed"),
                Err(_) => warn!("bot heartbeat timed out"),
            }
            runtime.admission().reset();
            // Best effort withdrawal. On a partition the DB expiry still applies.
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                runtime::upsert_instance(&custom.pool, runtime),
            )
            .await;
        }
    })
}

async fn media_writable() -> bool {
    let dir = crate::events::voice_receiver::recording_file_path();
    let path = dir.join(format!(".probe-{}", uuid::Uuid::new_v4()));
    if tokio::fs::File::create_new(&path).await.is_err() {
        return false;
    }
    tokio::fs::remove_file(path).await.is_ok()
}

async fn heartbeat(custom: &Custom) -> DbResult<()> {
    let runtime = &custom.runtime;
    let media = media_writable().await;
    if !media {
        warn!("recording storage is not writable");
    }
    let manager = custom
        .data
        .read()
        .await
        .get::<songbird::SongbirdKey>()
        .cloned();
    let calls: Vec<_> = manager
        .as_ref()
        .map(|m| m.iter().collect())
        .unwrap_or_default();
    let mut confirmed = Vec::new();
    let sampled = Instant::now();
    for (id, call) in &calls {
        let guild = GuildId::new(id.0.get());
        if runtime.joins.contains_key(&guild) || !runtime.lease_fresh(guild) {
            continue;
        }
        if let Ok(call) = call.try_lock()
            && call.current_connection().is_some()
        {
            confirmed.push(guild.to_i64());
        }
    }
    // A join may hold a call lock. Give it a bounded grace period.
    for entry in runtime.joins.iter() {
        if entry.value().elapsed() < Duration::from_secs(45) && runtime.lease_fresh(*entry.key()) {
            confirmed.push(entry.key().to_i64());
        }
    }
    let renewed = runtime::heartbeat(&custom.pool, runtime, media, &confirmed).await?;
    for (id, call) in calls {
        let guild = GuildId::new(id.0.get());
        if renewed.contains(&guild.to_i64()) {
            runtime.leases.entry(guild).and_modify(|at| *at = sampled);
        } else if !runtime.joins.contains_key(&guild)
            && (confirmed.contains(&guild.to_i64()) || !runtime.lease_fresh(guild))
            && runtime
                .leases
                .remove_if(&guild, |_, at| *at <= sampled)
                .is_some()
        {
            warn!(
                guild_id = guild.get(),
                "lost voice lease, detaching local recorder"
            );
            crate::events::voice_receiver::notify_voice_session_ended(
                &custom.data,
                guild,
                chrono::Utc::now().timestamp_millis(),
                crate::events::voice_receiver::DepartureNotify::Caller,
            )
            .await;
            if let Some(manager) = &manager {
                manager.forget_local(id, &call);
            }
            runtime.reconcile.notify_one();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{BotRole, RuntimeConfig, RuntimeState};
    #[tokio::test]
    async fn losing_an_old_call_cannot_detach_a_new_generation() {
        let manager = songbird::Songbird::serenity();
        manager.initialise_client_data(1, serenity::all::UserId::new(7));
        let guild = GuildId::new(1);
        let old = manager.get_or_insert(guild);
        manager.forget_local(guild.into(), &old);
        assert!(manager.get(guild).is_none());
        let new = manager.get_or_insert(guild);
        manager.forget_local(guild.into(), &old);
        assert!(std::sync::Arc::ptr_eq(&new, &manager.get(guild).unwrap()));
    }

    #[test]
    fn only_initial_pod_startup_has_a_deadline() {
        let pod = RuntimeState::new(RuntimeConfig {
            instance_id: "pod".into(),
            grpc_address: None,
            initial_role: BotRole::Active,
            drain_timeout: Duration::from_secs(60),
            pod_name: Some("pod".into()),
            release_id: None,
            image_revision: None,
        });
        let deadline = Duration::from_secs(600);
        assert!(!startup_expired(&pod, Duration::from_secs(599)));
        assert!(startup_expired(&pod, deadline));
        let service = RuntimeState::new(RuntimeConfig {
            pod_name: None,
            ..pod.config().clone()
        });
        assert!(!startup_expired(&service, deadline));
        pod.activate_for_test();
        pod.gateway(false);
        assert!(!startup_expired(&pod, deadline));
    }
}
